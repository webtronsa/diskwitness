//! FAT12/16/32: list deleted directory entries (with long file names) and
//! recover them.
//!
//! Deleting a FAT file marks its directory entry with 0xE5 and zeroes its
//! cluster chain, but leaves the start cluster and size in the entry. The
//! standard recovery, used here, reads `ceil(size / cluster)` clusters from the
//! start cluster onward; that is exact for unfragmented files, which is most
//! files on memory cards and USB sticks. Whether those clusters are still free
//! in the FAT shows how likely they are to be intact.

use crate::undelete::{
    clusters_to_extents, dos_datetime, percent, utf16, utf16_bytes, Chance, Entry, Options,
    Progress,
};
use crate::{le16, le32};
use anyhow::{bail, Result};
use rx_media::BlockSource;
use std::collections::HashSet;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    F12,
    F16,
    F32,
}

struct Fat<'a> {
    src: &'a dyn BlockSource,
    kind: Kind,
    cluster: u64,
    fat: Vec<u8>,
    data_start: u64,
    root_start: u64,
    root_bytes: u64,
    root_cluster: u32,
    clusters: u32,
}

impl Fat<'_> {
    fn entry(&self, c: u32) -> Option<u32> {
        let c = c as usize;
        match self.kind {
            Kind::F12 => {
                let o = c + c / 2;
                let v = u16::from_le_bytes([*self.fat.get(o)?, *self.fat.get(o + 1)?]);
                Some(if c.is_multiple_of(2) {
                    v & 0x0FFF
                } else {
                    v >> 4
                } as u32)
            }
            Kind::F16 => Some(le16(self.fat.get(c * 2..c * 2 + 2)?, 0) as u32),
            Kind::F32 => Some(le32(self.fat.get(c * 4..c * 4 + 4)?, 0) & 0x0FFF_FFFF),
        }
    }
    fn is_eoc(&self, v: u32) -> bool {
        match self.kind {
            Kind::F12 => v >= 0xFF8,
            Kind::F16 => v >= 0xFFF8,
            Kind::F32 => v >= 0x0FFF_FFF8,
        }
    }
    fn valid(&self, c: u32) -> bool {
        c >= 2 && c < self.clusters + 2
    }
    fn offset(&self, c: u64) -> u64 {
        self.data_start + (c - 2) * self.cluster
    }
    fn chain(&self, start: u32) -> Vec<u64> {
        let mut v = Vec::new();
        let mut seen = HashSet::new();
        let mut c = start;
        while self.valid(c) && seen.insert(c) {
            v.push(c as u64);
            match self.entry(c) {
                Some(n) if !self.is_eoc(n) && n != 0 => c = n,
                _ => break,
            }
        }
        v
    }
    fn read_clusters(&self, list: &[u64]) -> Vec<u8> {
        let mut out = Vec::new();
        for &c in list {
            // A folder is at most 2 MiB; a damaged chain may go on much longer.
            if out.len() >= 32 << 20 {
                break;
            }
            match self.src.read_vec(self.offset(c), self.cluster as usize) {
                Ok(b) => out.extend(b),
                Err(_) => break,
            }
        }
        out
    }
}

enum DirLoc {
    FixedRoot,
    Clusters(Vec<u64>),
}

struct Dir {
    loc: DirLoc,
    path: String,
    deleted: bool,
    depth: usize,
}

/// FAT overwrites the first byte of a deleted entry's short name.
const LOST_FIRST: &str = "FAT erased the first letter of this name; it is shown as _";

fn short_name(e: &[u8]) -> String {
    let mut base: Vec<u8> = e[0..8].to_vec();
    match base[0] {
        0xE5 => base[0] = b'_',
        0x05 => base[0] = 0xE5,
        _ => {}
    }
    let base = String::from_utf8_lossy(&base).trim_end().to_string();
    let ext = String::from_utf8_lossy(&e[8..11]).trim_end().to_string();
    if ext.is_empty() {
        base
    } else {
        format!("{base}.{ext}")
    }
}

fn lfn_checksum(e: &[u8]) -> u8 {
    e[0..11]
        .iter()
        .fold(0u8, |s, &b| s.rotate_right(1).wrapping_add(b))
}

/// Does a 32-byte record look like a real short entry? Used inside deleted
/// folders, whose clusters may already hold other data.
fn plausible(e: &[u8], fat: &Fat) -> bool {
    let attr = e[11];
    if attr & 0xC0 != 0 {
        return false;
    }
    let name_ok = e[0..11]
        .iter()
        .enumerate()
        .all(|(i, &b)| (i == 0 && (b == 0xE5 || b == 0x05)) || (0x20..0x7F).contains(&b));
    let first = ((le16(e, 20) as u32) << 16) | le16(e, 26) as u32;
    name_ok
        && (first == 0 || fat.valid(first) || fat.kind != Kind::F32 && fat.valid(first & 0xFFFF))
}

pub fn scan(
    src: &dyn BlockSource,
    opts: &Options,
    progress: Progress,
) -> Result<(String, Vec<Entry>)> {
    let b = src.read_full(0, 512)?;
    let bps = le16(&b, 11) as u64;
    let spc = b[13] as u64;
    let reserved = le16(&b, 14) as u64;
    let nfats = b[16] as u64;
    let root_entries = le16(&b, 17) as u64;
    let total = if le16(&b, 19) != 0 {
        le16(&b, 19) as u64
    } else {
        le32(&b, 32) as u64
    };
    let fat_sz = if le16(&b, 22) != 0 {
        le16(&b, 22) as u64
    } else {
        le32(&b, 36) as u64
    };
    if bps == 0 || spc == 0 || nfats == 0 || fat_sz == 0 {
        bail!("damaged FAT boot sector");
    }
    let root_secs = (root_entries * 32).div_ceil(bps);
    let data_sec = reserved + nfats * fat_sz + root_secs;
    let clusters = (total.saturating_sub(data_sec) / spc) as u32;
    let kind = if clusters < 4085 {
        Kind::F12
    } else if clusters < 65525 {
        Kind::F16
    } else {
        Kind::F32
    };
    let fs_name = match kind {
        Kind::F12 => "FAT12",
        Kind::F16 => "FAT16",
        Kind::F32 => "FAT32",
    };
    let label_off = if kind == Kind::F32 { 71 } else { 43 };
    let label = String::from_utf8_lossy(&b[label_off..label_off + 11])
        .trim()
        .to_string();
    // The boot sector may claim far more clusters than there is room for. One
    // more is kept, so that a file running past the end still shows it.
    let clusters = clusters.min((src.size() / (bps * spc) + 1).min(1 << 28) as u32);
    let fat = Fat {
        src,
        kind,
        cluster: bps * spc,
        fat: src.read_vec(reserved * bps, (fat_sz * bps) as usize)?,
        data_start: data_sec * bps,
        root_start: (reserved + nfats * fat_sz) * bps,
        root_bytes: root_entries * 32,
        root_cluster: if kind == Kind::F32 { le32(&b, 44) } else { 0 },
        clusters,
    };

    let mut out = Vec::new();
    let mut seen_dirs: HashSet<u64> = HashSet::new();
    let mut work = vec![Dir {
        loc: if kind == Kind::F32 {
            DirLoc::Clusters(fat.chain(fat.root_cluster))
        } else {
            DirLoc::FixedRoot
        },
        path: String::new(),
        deleted: false,
        depth: 0,
    }];
    let mut dirs_done = 0u64;
    while let Some(dir) = work.pop() {
        if opts.cancelled() {
            break;
        }
        dirs_done += 1;
        progress("fat", dirs_done, dirs_done + work.len() as u64);
        let data = match &dir.loc {
            DirLoc::FixedRoot => src
                .read_vec(fat.root_start, fat.root_bytes as usize)
                .unwrap_or_default(),
            DirLoc::Clusters(list) => fat.read_clusters(list),
        };
        let mut lfn: Vec<Vec<u16>> = Vec::new();
        let mut lfn_sum: Option<u8> = None;
        for e in data.as_chunks::<32>().0 {
            if e[0] == 0x00 {
                break;
            }
            let attr = e[11];
            if attr == 0x0F {
                if e[0] != 0xE5 && e[0] & 0x40 != 0 {
                    lfn.clear();
                }
                let mut u = utf16_bytes(&e[1..11]);
                u.extend(utf16_bytes(&e[14..26]));
                u.extend(utf16_bytes(&e[28..32]));
                lfn.push(u);
                lfn_sum = Some(e[13]);
                continue;
            }
            if dir.deleted && !plausible(e, &fat) {
                break;
            }
            let deleted = e[0] == 0xE5;
            let long: Vec<u16> = lfn.iter().rev().flatten().copied().collect();
            let long_ok = !long.is_empty() && (deleted || lfn_sum == Some(lfn_checksum(e)));
            lfn.clear();
            lfn_sum = None;
            if attr & 0x08 != 0 || e[0..2] == *b". " || e[0..3] == *b".. " {
                continue;
            }
            let name = if long_ok { utf16(&long) } else { short_name(e) };
            let lost_first = deleted && !long_ok;
            let is_dir = attr & 0x10 != 0;
            let hi = if kind == Kind::F32 {
                le16(e, 20) as u32
            } else {
                0
            };
            let first = (hi << 16) | le16(e, 26) as u32;
            let size = le32(e, 28) as u64;
            let path = format!("{}/{}", dir.path, name);
            let gone = deleted || dir.deleted;

            if is_dir {
                if fat.valid(first) && seen_dirs.insert(first as u64) && dir.depth < 64 {
                    let loc = if gone {
                        // A deleted folder's chain is gone; read a few
                        // contiguous clusters and stop at the first
                        // implausible entry.
                        DirLoc::Clusters(
                            (first as u64..(first as u64 + 8).min(clusters as u64 + 2)).collect(),
                        )
                    } else {
                        DirLoc::Clusters(fat.chain(first))
                    };
                    work.push(Dir {
                        loc,
                        path: path.clone(),
                        deleted: gone,
                        depth: dir.depth + 1,
                    });
                }
                if gone || opts.include_live {
                    let mut x = Entry::new(fs_name, path, name);
                    x.is_dir = true;
                    x.deleted = gone;
                    x.modified = dos_datetime(le16(e, 24), le16(e, 22));
                    x.created = dos_datetime(le16(e, 16), le16(e, 14));
                    x.intact_percent = 100;
                    x.chance = Chance::Excellent;
                    if lost_first {
                        x.note = Some(LOST_FIRST.into());
                    }
                    out.push(x);
                }
                continue;
            }
            if !gone && !opts.include_live {
                continue;
            }
            let mut x = Entry::new(fs_name, path, name);
            x.deleted = gone;
            x.size = size;
            x.modified = dos_datetime(le16(e, 24), le16(e, 22));
            x.created = dos_datetime(le16(e, 16), le16(e, 14));
            let need = size.div_ceil(fat.cluster);
            if size == 0 {
                x.intact_percent = 100;
                x.chance = Chance::Excellent;
            } else if !fat.valid(first) {
                x.chance = Chance::Unknown;
                x.note = Some("start cluster was cleared; use a carving scan for this file".into());
            } else {
                let list: Vec<u64> = if gone {
                    (first as u64..(first as u64 + need).min(clusters as u64 + 2)).collect()
                } else {
                    fat.chain(first)
                };
                let free = if gone {
                    list.iter()
                        .filter(|&&c| fat.entry(c as u32) == Some(0))
                        .count() as u64
                } else {
                    need
                };
                x.extents = clusters_to_extents(&list, fat.cluster, |c| fat.offset(c));
                x.intact_percent = percent(free, need);
                x.chance = Chance::from_percent(x.intact_percent);
                if gone && (list.len() as u64) < need {
                    x.note = Some("file runs past the end of the volume".into());
                    x.at_most_partial();
                } else if gone && x.intact_percent < 100 {
                    x.note = Some(
                        "some clusters are in use by other files; the file may be fragmented or partly overwritten"
                            .into(),
                    );
                }
            }
            if lost_first && x.note.is_none() {
                x.note = Some(LOST_FIRST.into());
            }
            out.push(x);
        }
    }
    Ok((label, out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::undelete::{recover, scan_source};
    use rx_media::MemSource;

    /// Build a tiny FAT16 volume: 512-byte sectors, 1 sector per cluster.
    fn build() -> (Vec<u8>, Vec<u8>) {
        let bps = 512usize;
        let total_secs = 8192usize; // 4 MiB → FAT16 (≈8100 clusters)
        let reserved = 1usize;
        let fat_secs = 32usize;
        let root_entries = 512usize;
        let root_secs = root_entries * 32 / bps;
        let mut img = vec![0u8; total_secs * bps];
        let b = &mut img[0..512];
        b[0..3].copy_from_slice(&[0xEB, 0x3C, 0x90]);
        b[3..11].copy_from_slice(b"MSDOS5.0");
        b[11..13].copy_from_slice(&(bps as u16).to_le_bytes());
        b[13] = 1;
        b[14..16].copy_from_slice(&(reserved as u16).to_le_bytes());
        b[16] = 1;
        b[17..19].copy_from_slice(&(root_entries as u16).to_le_bytes());
        b[19..21].copy_from_slice(&(total_secs as u16).to_le_bytes());
        b[21] = 0xF8;
        b[22..24].copy_from_slice(&(fat_secs as u16).to_le_bytes());
        b[43..54].copy_from_slice(b"TESTCARD   ");
        b[510] = 0x55;
        b[511] = 0xAA;
        let fat_off = reserved * bps;
        let root_off = fat_off + fat_secs * bps;
        let data_off = root_off + root_secs * bps;
        img[fat_off..fat_off + 4].copy_from_slice(&[0xF8, 0xFF, 0xFF, 0xFF]);
        // File content: 1300 bytes in clusters 2,3,4 (deleted: FAT entries 0).
        let content: Vec<u8> = (0..1300u32).map(|i| (i * 7 % 251) as u8).collect();
        img[data_off..data_off + content.len()].copy_from_slice(&content);
        // Deleted LFN entry for "Holiday photo.jpg" + deleted short entry.
        let mut short = [0u8; 32];
        short[0..11].copy_from_slice(b"\xE5OLIDA~1JPG");
        short[11] = 0x20;
        short[22..24].copy_from_slice(&((10u16 << 11) | (30 << 5)).to_le_bytes());
        short[24..26].copy_from_slice(&(((2023u16 - 1980) << 9) | (6 << 5) | 15).to_le_bytes());
        short[26..28].copy_from_slice(&2u16.to_le_bytes());
        short[28..32].copy_from_slice(&1300u32.to_le_bytes());
        let name: Vec<u16> = "Holiday photo.jpg".encode_utf16().collect();
        let mut lfn = [[0u8; 32]; 2];
        for (part, l) in lfn.iter_mut().enumerate() {
            l[0] = 0xE5;
            l[11] = 0x0F;
            let mut chars = [0xFFFFu16; 13];
            for (i, c) in chars.iter_mut().enumerate() {
                let k = part * 13 + i;
                *c = match k.cmp(&name.len()) {
                    std::cmp::Ordering::Less => name[k],
                    std::cmp::Ordering::Equal => 0,
                    _ => 0xFFFF,
                };
            }
            let bytes: Vec<u8> = chars.iter().flat_map(|c| c.to_le_bytes()).collect();
            l[1..11].copy_from_slice(&bytes[0..10]);
            l[14..26].copy_from_slice(&bytes[10..22]);
            l[28..32].copy_from_slice(&bytes[22..26]);
        }
        // On disk the last LFN part comes first.
        img[root_off..root_off + 32].copy_from_slice(&lfn[1]);
        img[root_off + 32..root_off + 64].copy_from_slice(&lfn[0]);
        img[root_off + 64..root_off + 96].copy_from_slice(&short);
        (img, content)
    }

    #[test]
    fn recovers_deleted_file_with_long_name() {
        let (img, content) = build();
        let src = MemSource {
            name: "fat16".into(),
            data: img,
        };
        let r = scan_source(&src, &Options::default(), &mut |_, _, _| {});
        assert_eq!(r.volumes.len(), 1);
        assert_eq!(r.volumes[0].fs, "FAT16");
        assert_eq!(r.volumes[0].label, "TESTCARD");
        let e = r
            .entries
            .iter()
            .find(|e| e.name == "Holiday photo.jpg")
            .expect("deleted file listed");
        assert!(e.deleted);
        assert_eq!(e.path, "/Holiday photo.jpg");
        assert_eq!(e.size, 1300);
        assert_eq!(e.chance, Chance::Excellent);
        let mut out = Vec::new();
        recover(&src, e, &mut out).unwrap();
        assert_eq!(out, content);
    }
}
