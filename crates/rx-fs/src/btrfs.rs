//! Btrfs: deleted-file recovery from old versions of its trees.
//!
//! Btrfs never changes a record in place: it writes a new copy of the tree
//! block and frees the old one. Until that space is used again, the old block
//! still lists the files that were there, with their names, dates and data.
//! Files found only in old blocks are deleted files.

use crate::packed::{self, Packed};
use crate::undelete::{percent, Chance, Entry, Extent, Options, Progress};
use anyhow::{bail, Context, Result};
use rx_media::BlockSource;
use std::collections::{HashMap, HashSet};

const SUPERS: [u64; 3] = [64 << 10, 64 << 20, 256 << 30];
const HEAD: usize = 101;
const TOP: u64 = 5;
const FIRST: u64 = 256;
const LAST: u64 = u64::MAX - 255;

// Out-of-range reads give 0, which no check below accepts as valid.
fn le16(b: &[u8], o: usize) -> u16 {
    b.get(o..o + 2)
        .map_or(0, |s| u16::from_le_bytes(s.try_into().unwrap()))
}
fn le32(b: &[u8], o: usize) -> u32 {
    b.get(o..o + 4)
        .map_or(0, |s| u32::from_le_bytes(s.try_into().unwrap()))
}
fn le64(b: &[u8], o: usize) -> u64 {
    b.get(o..o + 8)
        .map_or(0, |s| u64::from_le_bytes(s.try_into().unwrap()))
}

fn superblock(src: &dyn BlockSource) -> Option<Vec<u8>> {
    SUPERS.iter().find_map(|&at| {
        let s = src.read_full(at, 4096).ok()?;
        let node = le32(&s, 148);
        (s.len() == 4096
            && s[64..72] == *b"_BHRfS_M"
            && le64(&s, 48) == at
            && (4096..=65536).contains(&node)
            && node.is_power_of_two())
        .then_some(s)
    })
}

pub fn detect(src: &dyn BlockSource) -> bool {
    superblock(src).is_some()
}

/// Where a stretch of Btrfs's own address space sits on this disk.
#[derive(Clone, Debug, PartialEq)]
struct Chunk {
    start: u64,
    len: u64,
    disk: u64,
    kind: u64,
}

struct Item<'a> {
    id: u64,
    kind: u8,
    offset: u64,
    data: &'a [u8],
}

fn items(b: &[u8]) -> impl Iterator<Item = Item<'_>> {
    let n = (le32(b, 96) as usize).min(b.len() / 25);
    (0..n).filter_map(move |i| {
        let p = HEAD + i * 25;
        let at = HEAD.checked_add(le32(b, p + 17) as usize)?;
        Some(Item {
            id: le64(b, p),
            kind: *b.get(p + 8)?,
            offset: le64(b, p + 9),
            data: b.get(at..at.checked_add(le32(b, p + 21) as usize)?)?,
        })
    })
}

struct Vol<'a> {
    src: &'a dyn BlockSource,
    node: usize,
    sector: usize,
    fsid: Vec<u8>,
    device: u64,
    crc: bool,
    chunks: Vec<Chunk>,
    /// From old tree blocks: areas that have been given back since.
    old_chunks: Vec<Chunk>,
    striped: bool,
}

impl Vol<'_> {
    fn disk(&self, at: u64, len: u64) -> Option<u64> {
        let find = |l: &[Chunk]| {
            l.iter()
                .find(|c| at >= c.start && len <= c.len && at - c.start <= c.len - len)
                .map(|c| c.disk + (at - c.start))
        };
        find(&self.chunks).or_else(|| find(&self.old_chunks))
    }

    fn valid(&self, b: &[u8]) -> bool {
        b.len() == self.node
            && b[32..48] == self.fsid[..]
            && b[100] < 8
            && (!self.crc || le32(b, 0) == rx_media::vdisk::crc32c(&b[32..], 0..0))
    }

    fn block(&self, at: u64) -> Option<Vec<u8>> {
        let b = self
            .src
            .read_full(self.disk(at, self.node as u64)?, self.node)
            .ok()?;
        (self.valid(&b) && le64(&b, 48) == at).then_some(b)
    }

    /// Every leaf of a tree. Returns whether all of it could be read.
    fn walk(&self, root: u64, f: &mut dyn FnMut(&[u8])) -> bool {
        let mut todo = vec![root];
        let mut seen = HashSet::new();
        let mut whole = true;
        while let Some(at) = todo.pop() {
            if !seen.insert(at) {
                continue;
            }
            let Some(b) = self.block(at) else {
                whole = false;
                continue;
            };
            if b[100] == 0 {
                f(&b);
                continue;
            }
            let n = (le32(&b, 96) as usize).min((b.len() - HEAD) / 33);
            todo.extend((0..n).rev().map(|i| le64(&b, HEAD + i * 33 + 17)));
        }
        whole
    }

    fn chunk(&mut self, start: u64, d: &[u8], old: bool) {
        let kind = le64(d, 24);
        let n = le16(d, 44) as usize;
        // RAID 0, 10, 5 and 6 cut data into stripes.
        if kind & (8 | 64 | 128 | 256) != 0 && n > 1 {
            self.striped = true;
            return;
        }
        let Some(s) = (0..n).find(|s| le64(d, 48 + s * 32) == self.device) else {
            return;
        };
        let c = Chunk {
            start,
            len: le64(d, 0),
            disk: le64(d, 48 + s * 32 + 8),
            kind,
        };
        let fits = c
            .disk
            .checked_add(c.len)
            .is_some_and(|e| e <= self.src.size());
        let list = if old {
            &mut self.old_chunks
        } else {
            &mut self.chunks
        };
        if c.len > 0 && fits && !list.contains(&c) {
            list.push(c);
        }
    }
}

#[derive(Clone, Debug)]
struct Inode {
    seen: u64,
    size: u64,
    mode: u32,
    links: u32,
    modified: i64,
    created: i64,
}

#[derive(Clone, Debug, PartialEq)]
struct Piece {
    /// Position in the file.
    off: u64,
    len: u64,
    /// 0 for a hole.
    at: u64,
    at_len: u64,
    /// Where this piece starts inside the (unpacked) extent.
    skip: u64,
    full: u64,
    method: u8,
    unwritten: bool,
    made: u64,
}

#[derive(Default)]
struct File {
    inode: Option<Inode>,
    /// (seen in, parent, name)
    name: Option<(u64, u64, String)>,
    pieces: Vec<(u64, Piece)>,
    inline: Option<(u64, u8, u64, Vec<u8>)>,
}

type Files = HashMap<(u64, u64), File>;

fn name_of(b: &[u8]) -> Option<String> {
    (!b.is_empty() && !b.iter().any(|c| *c == 0 || *c == b'/'))
        .then(|| String::from_utf8_lossy(b).into_owned())
}

/// Note what one leaf says about files that `want` accepts.
fn collect(b: &[u8], root: u64, files: &mut Files, want: &dyn Fn(u64) -> bool) {
    let seen = le64(b, 80);
    for i in items(b) {
        if !(FIRST..=LAST).contains(&i.id) || !matches!(i.kind, 1 | 12 | 13 | 108) || !want(i.id) {
            continue;
        }
        let d = i.data;
        let f = files.entry((root, i.id)).or_default();
        match i.kind {
            1 if d.len() >= 160 => {
                let n = Inode {
                    seen,
                    size: le64(d, 16),
                    links: le32(d, 40),
                    mode: le32(d, 52),
                    modified: le64(d, 136) as i64,
                    created: le64(d, 148) as i64,
                };
                // A file being deleted may be seen with nothing left in it.
                let rank = |n: &Inode| (n.links > 0 && n.size > 0, n.seen);
                if f.inode.as_ref().is_none_or(|o| rank(o) < rank(&n)) {
                    f.inode = Some(n);
                }
            }
            12 | 13 => {
                let (parent, len, at) = if i.kind == 12 {
                    (i.offset, le16(d, 8) as usize, 10)
                } else {
                    (le64(d, 0), le16(d, 16) as usize, 18)
                };
                if let Some(s) = d.get(at..at + len).and_then(name_of) {
                    if f.name.as_ref().is_none_or(|o| o.0 <= seen) {
                        f.name = Some((seen, parent, s));
                    }
                }
            }
            108 if d.len() > 21 => {
                let (made, full, method) = (le64(d, 0), le64(d, 8), d[16]);
                // Encoded in some other way.
                if d[17] != 0 || le16(d, 18) != 0 {
                    continue;
                }
                if d[20] == 0 {
                    if i.offset == 0 && f.inline.as_ref().is_none_or(|o| o.0 <= seen) {
                        f.inline = Some((seen, method, full, d[21..].to_vec()));
                    }
                } else if d.len() >= 53 {
                    let p = Piece {
                        off: i.offset,
                        len: le64(d, 45),
                        at: le64(d, 21),
                        at_len: le64(d, 29),
                        skip: le64(d, 37),
                        full,
                        method,
                        unwritten: d[20] == 2,
                        made,
                    };
                    match f.pieces.iter_mut().find(|o| o.1 == p) {
                        Some(o) => o.0 = o.0.max(seen),
                        None => f.pieces.push((seen, p)),
                    }
                }
            }
            _ => {}
        }
    }
}

/// The newest version of every part of a file, in order, up to `size`.
fn assemble(pieces: &[(u64, Piece)], size: u64) -> Vec<Piece> {
    let mut all: Vec<&(u64, Piece)> = pieces.iter().collect();
    all.sort_by_key(|p| (std::cmp::Reverse(p.0), p.1.off));
    let mut out: Vec<Piece> = Vec::new();
    for (_, p) in all {
        let end = p.off.saturating_add(p.len).min(size);
        let mut at = p.off;
        while at < end {
            // Skip what a newer version already covers.
            let i = out.partition_point(|o| o.off + o.len <= at);
            let stop = match out.get(i) {
                Some(o) if o.off <= at => {
                    at = o.off + o.len;
                    continue;
                }
                Some(o) => o.off.min(end),
                None => end,
            };
            let mut q = p.clone();
            q.skip = q.skip.saturating_add(at - p.off);
            q.off = at;
            q.len = stop - at;
            out.insert(i, q);
            at = stop;
        }
    }
    out
}

/// Space in use: (start, length, generation), sorted.
struct Used(Vec<(u64, u64, u64)>);

impl Used {
    /// How much of a piece's stored data still belongs to it or to nobody.
    fn intact(&self, p: &Piece) -> u64 {
        let end = p.at.saturating_add(p.at_len);
        let i = self.0.partition_point(|u| u.0.saturating_add(u.1) <= p.at);
        let mut lost = 0;
        for u in self.0[i..].iter().take_while(|u| u.0 < end) {
            // Still in use by a copy of the same data, such as a snapshot.
            if *u == (p.at, p.at_len, p.made) {
                return p.at_len;
            }
            let here = u.0.saturating_add(u.1).min(end) - u.0.max(p.at);
            lost = here.saturating_add(lost);
        }
        p.at_len.saturating_sub(lost)
    }
}

pub fn scan(
    src: &dyn BlockSource,
    opts: &Options,
    progress: Progress,
) -> Result<(String, Vec<Entry>)> {
    let s = superblock(src).context("damaged Btrfs header")?;
    let own_id = le64(&s, 188) & 0x400 != 0;
    let mut vol = Vol {
        src,
        node: le32(&s, 148) as usize,
        sector: le32(&s, 144).clamp(512, 65536) as usize,
        fsid: s[if own_id { 571..587 } else { 32..48 }].to_vec(),
        device: le64(&s, 201),
        crc: le16(&s, 196) == 0,
        chunks: Vec::new(),
        old_chunks: Vec::new(),
        striped: false,
    };
    let label = String::from_utf8_lossy(&s[299..555])
        .split('\0')
        .next()
        .unwrap_or_default()
        .to_string();

    // ---- the address map: a first part in the header, the rest in a tree
    let end = 811 + (le32(&s, 160) as usize).min(2048);
    let mut p = 811;
    while p + 17 + 48 <= end {
        let d = &s[p + 17..end];
        vol.chunk(le64(&s, p + 9), d, false);
        p += 17 + 48 + le16(d, 44) as usize * 32;
    }
    let mut found = Vec::new();
    vol.walk(le64(&s, 88), &mut |b| {
        found.extend(
            items(b)
                .filter(|i| i.kind == 228)
                .map(|i| (i.offset, i.data.to_vec())),
        );
    });
    for (start, d) in found {
        vol.chunk(start, &d, false);
    }
    if vol.chunks.is_empty() {
        if vol.striped {
            bail!("this Btrfs volume is spread over several disks, which is not supported yet");
        }
        bail!("the address map of this Btrfs volume is damaged; use a carving scan");
    }

    // ---- the trees it has now
    let mut roots: HashMap<u64, u64> = HashMap::new();
    let mut places: HashMap<u64, (u64, u64, String)> = HashMap::new();
    vol.walk(le64(&s, 80), &mut |b| {
        for i in items(b) {
            match i.kind {
                132 if i.data.len() >= 239 && le32(i.data, 216) > 0 => {
                    roots.insert(i.id, le64(i.data, 176));
                }
                144 => {
                    let n = le16(i.data, 16) as usize;
                    if let Some(s) = i.data.get(18..18 + n).and_then(name_of) {
                        places.insert(i.id, (i.offset, le64(i.data, 0), s));
                    }
                }
                _ => {}
            }
        }
    });
    let is_files = |id: u64| id == TOP || (FIRST..=LAST).contains(&id);
    if !roots.keys().any(|&id| is_files(id)) {
        bail!("the list of folders on this Btrfs volume is damaged; use a carving scan");
    }
    let mut used = Vec::new();
    if let Some(&r) = roots.get(&2) {
        vol.walk(r, &mut |b| {
            for i in items(b).filter(|i| matches!(i.kind, 168 | 169)) {
                let len = if i.kind == 168 {
                    i.offset
                } else {
                    vol.node as u64
                };
                used.push((i.id, len, le64(i.data, 8)));
            }
        });
    }
    used.sort_unstable();
    let used = Used(used);

    let mut live: HashSet<(u64, u64)> = HashSet::new();
    let mut live_dirs: HashMap<(u64, u64), (u64, String)> = HashMap::new();
    let mut live_files = Files::new();
    let mut whole = true;
    let count = roots.len() as u64;
    for (n, (&id, &at)) in roots.iter().filter(|r| is_files(*r.0)).enumerate() {
        if opts.cancelled() {
            break;
        }
        progress("btrfs folders", n as u64, count);
        let mut dir = 0;
        whole &= vol.walk(at, &mut |b| {
            for i in items(b) {
                if i.kind == 1 && i.data.len() >= 160 {
                    live.insert((id, i.id));
                    dir = if le32(i.data, 52) & 0xF000 == 0x4000 {
                        i.id
                    } else {
                        0
                    };
                } else if i.kind == 12 && i.id == dir {
                    let n = le16(i.data, 8) as usize;
                    if let Some(s) = i.data.get(10..10 + n).and_then(name_of) {
                        live_dirs.insert((id, i.id), (i.offset, s));
                    }
                }
            }
            if opts.include_live {
                collect(b, id, &mut live_files, &|_| true);
            }
        });
    }

    // ---- old tree blocks
    let mut old = Files::new();
    let mut areas: Vec<Chunk> = vol
        .chunks
        .iter()
        .filter(|c| c.kind & (2 | 4) != 0)
        .cloned()
        .collect();
    // Damaged maps may overlap: read every part of the disk only once.
    areas.sort_by_key(|c| c.disk);
    let mut read_to = 0;
    for c in &mut areas {
        let end = c.disk + c.len;
        c.disk = c.disk.max(read_to).min(end);
        c.len = end - c.disk;
        read_to = end.max(read_to);
    }
    let total: u64 = areas.iter().map(|c| c.len).sum();
    let (mut done, mut old_maps) = (0, Vec::new());
    for c in &areas {
        const STEP: u64 = 4 << 20;
        for at in (0..c.len).step_by(STEP as usize) {
            if opts.cancelled() {
                break;
            }
            progress("btrfs old records", done, total);
            let len = STEP.min(c.len - at);
            done += len;
            let Ok(b) = src.read_vec(c.disk + at, len as usize) else {
                continue;
            };
            for b in b.chunks_exact(vol.node) {
                // Leaves only; test the cheap things first.
                if b[100] != 0 || le32(b, 96) == 0 || b[32..48] != vol.fsid[..] || !vol.valid(b) {
                    continue;
                }
                let owner = le64(b, 88);
                if is_files(owner) {
                    collect(b, owner, &mut old, &|ino| !live.contains(&(owner, ino)));
                } else if owner == 3 {
                    old_maps.extend(
                        items(b)
                            .filter(|i| i.kind == 228)
                            .map(|i| (i.offset, i.data.to_vec())),
                    );
                }
            }
        }
    }
    for (start, d) in old_maps {
        vol.chunk(start, &d, true);
    }

    // ---- listing
    let dir_name = |root: u64, ino: u64| -> Option<(u64, String)> {
        live_dirs.get(&(root, ino)).cloned().or_else(|| {
            let n = old.get(&(root, ino))?.name.as_ref()?;
            Some((n.1, n.2.clone()))
        })
    };
    let path = |mut root: u64, first: (u64, String)| -> String {
        let mut parts = vec![first.1];
        let mut p = first.0;
        let mut seen = HashSet::new();
        loop {
            if !seen.insert((root, p)) || seen.len() > 1000 {
                parts.push("$Orphan".into());
                break;
            }
            if p == FIRST {
                if root == TOP {
                    break;
                }
                // The top of a subvolume: go on in the one it sits in.
                let Some((up, dir, name)) = places.get(&root) else {
                    parts.push(format!("subvolume-{root}"));
                    break;
                };
                parts.push(name.clone());
                (root, p) = (*up, *dir);
                continue;
            }
            match dir_name(root, p) {
                Some((up, name)) => {
                    parts.push(name);
                    p = up;
                }
                None => {
                    parts.push("$Orphan".into());
                    break;
                }
            }
        }
        parts.iter().rev().map(|s| format!("/{s}")).collect()
    };

    let mut out = Vec::new();
    for (files, deleted) in [(&old, true), (&live_files, false)] {
        let mut keys: Vec<_> = files.keys().copied().collect();
        keys.sort_unstable();
        for key @ (root, ino) in keys {
            let f = &files[&key];
            let Some(n) = &f.inode else { continue };
            let kind = n.mode & 0xF000;
            if !matches!(kind, 0x4000 | 0x8000) || ino == FIRST {
                continue;
            }
            let (_, parent, name) = f.name.clone().unwrap_or((0, 0, format!("inode-{ino}")));
            let mut x = Entry::new("Btrfs", path(root, (parent, name.clone())), name);
            x.deleted = deleted;
            x.is_dir = kind == 0x4000;
            x.modified = (n.modified != 0).then_some(n.modified);
            x.created = (n.created != 0).then_some(n.created);
            if x.is_dir || n.size == 0 {
                x.intact_percent = 100;
                x.chance = Chance::Excellent;
            } else {
                x.size = n.size;
                fill(&vol, &used, f, &mut x);
                if !deleted && x.note.is_none() {
                    x.intact_percent = 100;
                    x.chance = Chance::Excellent;
                }
            }
            if deleted && !whole && x.note.is_none() {
                x.note = Some("the volume is damaged, so this file may not be deleted".into());
            }
            out.push(x);
        }
    }
    Ok((label, out))
}

fn fill(vol: &Vol, used: &Used, f: &File, x: &mut Entry) {
    let newest = f.pieces.iter().map(|p| p.0).max();
    if let Some((seen, method, full, data)) = &f.inline {
        if newest.is_none_or(|n| n <= *seen) {
            let full = (*full).min(1 << 20) as usize;
            match packed::unpack(*method, data, full, vol.sector) {
                Ok(mut d) => {
                    d.resize((x.size as usize).min(1 << 20), 0);
                    x.resident = Some(d);
                    x.intact_percent = 100;
                    x.chance = Chance::Excellent;
                }
                Err(e) => x.note = Some(format!("{e:#}")),
            }
            return;
        }
    }
    let list = assemble(&f.pieces, x.size);
    if list.is_empty() {
        x.note = Some("the list of its blocks is gone".into());
        return;
    }
    let (mut pos, mut ok, mut all, mut away) = (0, 0, 0, false);
    let zeros = |len| Extent {
        offset: 0,
        len,
        sparse: true,
    };
    for p in &list {
        if p.off > pos {
            x.extents.push(zeros(p.off - pos));
        }
        pos = p.off + p.len;
        if p.at == 0 || p.unwritten {
            x.extents.push(zeros(p.len));
            continue;
        }
        all = p.at_len.saturating_add(all);
        let Some(disk) = vol.disk(p.at, p.at_len) else {
            away = true;
            x.extents.push(zeros(p.len));
            continue;
        };
        ok = used.intact(p).saturating_add(ok);
        if p.method == 0 {
            x.extents.push(Extent {
                offset: disk.saturating_add(p.skip),
                len: p.len,
                sparse: false,
            });
        } else {
            x.packed.push(Packed {
                extent: x.extents.len(),
                offset: disk,
                len: p.at_len,
                full: p.full,
                skip: p.skip,
                method: p.method,
                sector: vol.sector,
            });
            x.extents.push(zeros(p.len));
        }
    }
    if pos < x.size {
        x.extents.push(zeros(x.size - pos));
    }
    x.intact_percent = if all == 0 { 100 } else { percent(ok, all) };
    x.chance = Chance::from_percent(x.intact_percent);
    if away && vol.striped {
        x.note = Some("part of it is on the other disks of this volume".into());
    } else if away {
        x.note = Some("the area that held part of it was given back".into());
    } else if x.intact_percent < 100 {
        x.note = Some("some of its space is now used by other files".into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rx_media::MemSource;

    fn piece(off: u64, len: u64, at: u64) -> Piece {
        Piece {
            off,
            len,
            at,
            at_len: len,
            skip: 0,
            full: len,
            method: 0,
            unwritten: false,
            made: 7,
        }
    }

    #[test]
    fn data_outside_its_area() {
        let src = MemSource {
            name: "m".into(),
            data: vec![],
        };
        let vol = Vol {
            src: &src,
            node: 4096,
            sector: 4096,
            fsid: vec![],
            device: 1,
            crc: false,
            chunks: vec![Chunk {
                start: 0,
                len: u64::MAX,
                disk: 100,
                kind: 1,
            }],
            old_chunks: vec![],
            striped: false,
        };
        assert_eq!(vol.disk(50, 10), Some(150));
        assert_eq!(vol.disk(u64::MAX - 10, 100), None);
    }

    #[test]
    fn newest_version_wins() {
        let v = [
            (1, piece(0, 100, 1000)),
            (3, piece(20, 10, 5000)),
            (2, piece(90, 50, 7000)),
        ];
        let got: Vec<_> = assemble(&v, 120)
            .iter()
            .map(|p| (p.off, p.len, p.at + p.skip))
            .collect();
        assert_eq!(
            got,
            [
                (0, 20, 1000),
                (20, 10, 5000),
                (30, 60, 1030),
                (90, 30, 7000)
            ]
        );
    }

    #[test]
    fn reused_space() {
        let u = Used(vec![(900, 150, 9), (2000, 100, 7), (3000, 100, 9)]);
        assert_eq!(u.intact(&piece(0, 100, 1000)), 50);
        // The same data, still held by a snapshot.
        assert_eq!(u.intact(&piece(0, 100, 2000)), 100);
        assert_eq!(u.intact(&piece(0, 100, 3000)), 0);
        assert_eq!(u.intact(&piece(0, 100, 4000)), 100);
    }

    #[test]
    fn noise_does_not_panic() {
        let mut seed = 3u32;
        for round in 0..200 {
            let mut d: Vec<u8> = (0..200_000)
                .map(|_| {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (seed >> 24) as u8 & (seed >> 16) as u8
                })
                .collect();
            let s = &mut d[65536..];
            s[48..56].copy_from_slice(&65536u64.to_le_bytes());
            s[64..72].copy_from_slice(b"_BHRfS_M");
            s[148..152].copy_from_slice(&4096u32.to_le_bytes());
            s[196] = 1;
            if round % 2 == 0 {
                // One area that maps everything to itself.
                s[160..164].copy_from_slice(&97u32.to_le_bytes());
                s[201..209].copy_from_slice(&1u64.to_le_bytes());
                let c = &mut s[811..908];
                c.fill(0);
                c[17..25].copy_from_slice(&200_000u64.to_le_bytes());
                c[41] = 2;
                c[61] = 1;
                c[65] = 1;
            }
            let fsid = s[32..48].to_vec();
            let root = le64(s, 80) % 40 * 4096;
            s[80..88].copy_from_slice(&root.to_le_bytes());
            for b in d.as_chunks_mut::<4096>().0.iter_mut() {
                if b[64..72] != *b"_BHRfS_M" {
                    b[32..48].copy_from_slice(&fsid);
                    b[88..96].copy_from_slice(&5u64.to_le_bytes());
                    b[100] %= 2;
                }
            }
            let src = MemSource {
                name: "v".into(),
                data: d,
            };
            let _ = scan(&src, &Options::default(), &mut |_, _, _| {});
        }
    }
}
