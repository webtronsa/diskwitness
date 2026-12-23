//! exFAT: list deleted directory entry sets and recover them.
//!
//! Deleting an exFAT file clears the "in use" bit of its entry set (0x85 →
//! 0x05, 0xC0 → 0x40, 0xC1 → 0x41) and frees its clusters in the allocation
//! bitmap. The name, size, first cluster and the NoFatChain flag survive, so
//! contiguous files (the common case on cameras and phones) come back whole.

use crate::undelete::{
    clusters_to_extents, dos_datetime, percent, utf16, utf16_bytes, Chance, Entry, Options,
    Progress,
};
use crate::{le16, le32, le64};
use anyhow::{bail, Result};
use rx_media::BlockSource;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

const FAT_PAGE: u64 = 64 * 1024;

struct ExFat<'a> {
    src: &'a dyn BlockSource,
    cluster: u64,
    fat_off: u64,
    heap: u64,
    clusters: u32,
    bitmap: Option<Vec<u8>>,
    fat_pages: RefCell<HashMap<u64, Vec<u8>>>,
}

impl ExFat<'_> {
    fn valid(&self, c: u64) -> bool {
        c >= 2 && c < self.clusters as u64 + 2
    }
    fn offset(&self, c: u64) -> u64 {
        self.heap + (c - 2) * self.cluster
    }
    fn fat(&self, c: u64) -> Option<u32> {
        let byte = c * 4;
        let page = byte / FAT_PAGE;
        let mut pages = self.fat_pages.borrow_mut();
        if let std::collections::hash_map::Entry::Vacant(slot) = pages.entry(page) {
            let b = self
                .src
                .read_full(self.fat_off + page * FAT_PAGE, FAT_PAGE as usize)
                .ok()?;
            slot.insert(b);
        }
        let b = &pages[&page];
        let o = (byte % FAT_PAGE) as usize;
        Some(le32(b, o))
    }
    fn chain(&self, start: u64, max: u64) -> Vec<u64> {
        let mut v = Vec::new();
        let mut seen = HashSet::new();
        let mut c = start;
        while self.valid(c) && seen.insert(c) && (v.len() as u64) < max {
            v.push(c);
            match self.fat(c) {
                Some(n) if (2..0xFFFF_FFF7).contains(&n) => c = n as u64,
                _ => break,
            }
        }
        v
    }
    fn contiguous(&self, start: u64, n: u64) -> Vec<u64> {
        // `n` comes from the disk and may be damaged: stop at the last cluster.
        let end = start.saturating_add(n).min(self.clusters as u64 + 2);
        (start..end).filter(|&c| self.valid(c)).collect()
    }
    fn is_free(&self, c: u64) -> Option<bool> {
        let b = self.bitmap.as_ref()?;
        let i = c - 2;
        b.get((i / 8) as usize).map(|x| x & (1 << (i % 8)) == 0)
    }
    fn read(&self, list: &[u64], limit: u64) -> Vec<u8> {
        let mut out = Vec::new();
        for &c in list {
            if out.len() as u64 >= limit {
                break;
            }
            match self.src.read_vec(self.offset(c), self.cluster as usize) {
                Ok(b) => out.extend(b),
                Err(_) => break,
            }
        }
        out.truncate(limit as usize);
        out
    }
}

fn ts(t: u32) -> Option<i64> {
    dos_datetime((t >> 16) as u16, t as u16)
}

/// The largest folder exFAT allows.
const FOLDER: u64 = 256 << 20;

struct Dir {
    clusters: Vec<u64>,
    bytes: u64,
    path: String,
    deleted: bool,
    depth: usize,
}

pub fn scan(
    src: &dyn BlockSource,
    opts: &Options,
    progress: Progress,
) -> Result<(String, Vec<Entry>)> {
    let b = src.read_full(0, 512)?;
    if b[3..11] != *b"EXFAT   " {
        bail!("not an exFAT boot sector");
    }
    let bps = 1u64 << b[108].min(12);
    let spc = 1u64 << b[109].min(25);
    let cluster = bps * spc;
    // No more clusters than the source can hold, plus one so that a file
    // running past the end is still seen to do so.
    let most = (src.size() / cluster + 1).min(u32::MAX as u64) as u32;
    let mut fs = ExFat {
        src,
        cluster,
        fat_off: le32(&b, 80) as u64 * bps,
        heap: le32(&b, 88) as u64 * bps,
        clusters: le32(&b, 92).min(most),
        bitmap: None,
        fat_pages: RefCell::new(HashMap::new()),
    };
    let root = le32(&b, 96) as u64;
    let root_chain = fs.chain(root, u64::MAX);
    let root_bytes = (root_chain.len() as u64 * fs.cluster).min(FOLDER);

    // First pass over the root: allocation bitmap and volume label.
    let mut label = String::new();
    for e in fs.read(&root_chain, root_bytes).as_chunks::<32>().0 {
        match e[0] {
            0x81 => {
                let first = le32(e, 20) as u64;
                let len = le64(e, 24);
                let n = len.div_ceil(fs.cluster);
                let mut list = fs.chain(first, n);
                if (list.len() as u64) < n {
                    list = fs.contiguous(first, n);
                }
                fs.bitmap = Some(fs.read(&list, len.min(fs.clusters as u64 / 8 + 1)));
            }
            0x83 => {
                let n = (e[1] as usize).min(11);
                label = utf16(&utf16_bytes(&e[2..2 + n * 2]));
            }
            0x00 => break,
            _ => {}
        }
    }

    let mut out = Vec::new();
    let mut seen: HashSet<u64> = HashSet::new();
    let mut work = vec![Dir {
        clusters: root_chain,
        bytes: root_bytes,
        path: String::new(),
        deleted: false,
        depth: 0,
    }];
    let mut done = 0u64;
    while let Some(dir) = work.pop() {
        if opts.cancelled() {
            break;
        }
        done += 1;
        progress("exfat", done, done + work.len() as u64);
        let data = fs.read(&dir.clusters, dir.bytes);
        let ents: Vec<&[u8]> = data
            .as_chunks::<32>()
            .0
            .iter()
            .map(|x| x.as_slice())
            .collect();
        let mut i = 0usize;
        while i < ents.len() {
            let e = ents[i];
            let t = e[0];
            if t == 0x00 {
                break;
            }
            if t & 0x7F != 0x05 {
                i += 1;
                continue;
            }
            // File directory entry (0x85 in use, 0x05 deleted).
            let secondary = e[1] as usize;
            if secondary < 2 || i + secondary >= ents.len() {
                i += 1;
                continue;
            }
            let stream = ents[i + 1];
            if stream[0] & 0x7F != 0x40 {
                i += 1;
                continue;
            }
            let deleted = t & 0x80 == 0 || dir.deleted;
            let attrs = le16(e, 4);
            let is_dir = attrs & 0x10 != 0;
            let no_chain = stream[1] & 0x02 != 0;
            let name_len = stream[3] as usize;
            let first = le32(stream, 20) as u64;
            let size = le64(stream, 24);
            let mut units: Vec<u16> = Vec::new();
            for n in &ents[i + 2..=i + secondary] {
                if n[0] & 0x7F == 0x41 {
                    units.extend(utf16_bytes(&n[2..32]));
                }
            }
            units.truncate(name_len);
            let name = String::from_utf16_lossy(&units);
            i += 1 + secondary;
            if name.is_empty() {
                continue;
            }
            let path = format!("{}/{}", dir.path, name);
            let n = size.div_ceil(fs.cluster);
            let clusters: Vec<u64> = if !fs.valid(first) || n == 0 {
                vec![]
            } else if no_chain {
                fs.contiguous(first, n)
            } else {
                let c = fs.chain(first, n);
                if (c.len() as u64) == n {
                    c
                } else {
                    fs.contiguous(first, n)
                }
            };
            if is_dir {
                if !clusters.is_empty() && seen.insert(first) && dir.depth < 64 {
                    work.push(Dir {
                        clusters: clusters.clone(),
                        bytes: size.min(FOLDER),
                        path: path.clone(),
                        deleted,
                        depth: dir.depth + 1,
                    });
                }
                if deleted || opts.include_live {
                    let mut x = Entry::new("EXFAT", path, name);
                    x.is_dir = true;
                    x.deleted = deleted;
                    x.created = ts(le32(e, 8));
                    x.modified = ts(le32(e, 12));
                    x.intact_percent = 100;
                    x.chance = Chance::Excellent;
                    out.push(x);
                }
                continue;
            }
            if !deleted && !opts.include_live {
                continue;
            }
            let mut x = Entry::new("EXFAT", path, name);
            x.deleted = deleted;
            x.size = size;
            x.created = ts(le32(e, 8));
            x.modified = ts(le32(e, 12));
            if size == 0 {
                x.intact_percent = 100;
                x.chance = Chance::Excellent;
            } else if clusters.is_empty() {
                x.note = Some("first cluster is invalid; use a carving scan for this file".into());
            } else {
                let free = if deleted {
                    clusters
                        .iter()
                        .filter(|&&c| fs.is_free(c).unwrap_or(true))
                        .count() as u64
                } else {
                    n
                };
                x.extents = clusters_to_extents(&clusters, fs.cluster, |c| fs.offset(c));
                x.intact_percent = percent(free, n);
                x.chance = if fs.bitmap.is_none() && deleted {
                    Chance::Unknown
                } else {
                    Chance::from_percent(x.intact_percent)
                };
                if deleted && !no_chain && x.intact_percent < 100 {
                    x.note = Some("file was fragmented; parts may be missing".into());
                }
            }
            out.push(x);
        }
    }
    Ok((label, out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rx_media::MemSource;

    /// 512-byte clusters: FAT at 512, clusters from 1024, root in cluster 2.
    fn volume(clusters: u32, size: u64) -> MemSource {
        let mut d = vec![0u8; 8192];
        d[3..11].copy_from_slice(b"EXFAT   ");
        d[80..84].copy_from_slice(&1u32.to_le_bytes());
        d[88..92].copy_from_slice(&2u32.to_le_bytes());
        d[92..96].copy_from_slice(&clusters.to_le_bytes());
        d[96..100].copy_from_slice(&2u32.to_le_bytes());
        d[108] = 9;
        d[512 + 8..512 + 12].fill(0xFF);
        // A deleted file "a" that starts in cluster 3 and has no FAT chain.
        let e = &mut d[1024..1024 + 96];
        (e[0], e[1]) = (0x05, 2);
        (e[32], e[33], e[35]) = (0x40, 3, 1);
        e[52..56].copy_from_slice(&3u32.to_le_bytes());
        e[56..64].copy_from_slice(&size.to_le_bytes());
        (e[64], e[66]) = (0x41, b'a');
        MemSource {
            name: "exfat".into(),
            data: d,
        }
    }

    #[test]
    fn damaged_sizes_do_not_hang() {
        // The second one also claims far more clusters than there are.
        for (clusters, size) in [(14, 9 << 48 | 8), (u32::MAX, u64::MAX)] {
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let r = scan(
                    &volume(clusters, size),
                    &Options::default(),
                    &mut |_, _, _| {},
                );
                let _ = tx.send(r.unwrap().1);
            });
            let found = rx
                .recv_timeout(std::time::Duration::from_secs(10))
                .expect("the scan hangs");
            assert_eq!(found.len(), 1);
            assert_eq!(found[0].name, "a");
            assert!(found[0].extents.iter().map(|x| x.len).sum::<u64>() <= 8192);
        }
    }
}
