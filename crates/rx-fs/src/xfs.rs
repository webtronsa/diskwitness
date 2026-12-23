//! XFS: deleted-file recovery from the journal and from freed inodes.
//!
//! Deleting a file clears its inode's type and size but usually leaves the
//! list of blocks in place. Sizes, dates and names come from older copies of
//! inodes and folders in the journal, which is reused over time, and from
//! folder blocks, where a removed name keeps all but its first four bytes.
//!
//! When the last inode of a group of 64 is freed, XFS gives the whole group
//! back; such files are found only while the journal still mentions them.
//!
//! A volume that was not closed properly has its latest changes only in the
//! journal. They are applied in memory first, or files that exist would look
//! deleted.

use crate::undelete::{percent, Chance, Entry, Extent, Options, Progress};
use anyhow::{bail, Result};
use rx_media::BlockSource;
use std::collections::{HashMap, HashSet};

const DIR: u16 = 0x4000;
const FILE: u16 = 0x8000;
/// Folder data lives below this offset; hash indexes above it.
const DIR_DATA_END: u64 = 32 << 30;
/// Folder blocks looked at per folder, against damaged block lists.
const MAX_DIR_BLOCKS: u64 = 1 << 20;

// Out-of-range reads give 0, which no check below accepts as valid.
fn be16(b: &[u8], o: usize) -> u16 {
    b.get(o..o + 2)
        .map_or(0, |s| u16::from_be_bytes(s.try_into().unwrap()))
}
fn be32(b: &[u8], o: usize) -> u32 {
    b.get(o..o + 4)
        .map_or(0, |s| u32::from_be_bytes(s.try_into().unwrap()))
}
fn be64(b: &[u8], o: usize) -> u64 {
    b.get(o..o + 8)
        .map_or(0, |s| u64::from_be_bytes(s.try_into().unwrap()))
}
fn le16(b: &[u8], o: usize) -> u16 {
    be16(b, o).swap_bytes()
}
fn le32(b: &[u8], o: usize) -> u32 {
    be32(b, o).swap_bytes()
}
fn le64(b: &[u8], o: usize) -> u64 {
    be64(b, o).swap_bytes()
}

struct Vol<'a> {
    src: &'a dyn BlockSource,
    bs: u64,
    agblocks: u64,
    agcount: u64,
    agblklog: u32,
    inopblog: u32,
    inode: usize,
    dir_block: usize,
    v5: bool,
    /// Folder entries record the kind of file.
    ftype: bool,
    root: u64,
    log: (u64, u64),
    label: String,
}

fn open(src: &dyn BlockSource) -> Option<Vol<'_>> {
    let s = src.read_full(0, 512).ok()?;
    if !s.starts_with(b"XFSB") {
        return None;
    }
    let bs = be32(&s, 4) as u64;
    let inode = be16(&s, 104) as usize;
    let (agblklog, inopblog, dirlog) = (s[124] as u32, s[123] as u32, s[192] as u32);
    // Checked before anything is worked out with them.
    if inopblog > 16 || dirlog > 16 {
        return None;
    }
    let version = be16(&s, 100);
    // Few enough groups for positions in bytes to fit in 64 bits.
    let group = (be32(&s, 84) as u64 * bs).max(1);
    let v5 = version & 15 == 5;
    let vol = Vol {
        src,
        bs,
        agblocks: be32(&s, 84) as u64,
        agcount: (be32(&s, 88) as u64).min((1 << 62) / group),
        agblklog,
        inopblog,
        inode,
        dir_block: (bs as usize).checked_shl(dirlog)?,
        v5,
        ftype: if v5 {
            be32(&s, 216) & 1 != 0
        } else {
            version & 0x8000 != 0 && be32(&s, 200) & 0x200 != 0
        },
        root: be64(&s, 56),
        log: (be64(&s, 48), be32(&s, 96) as u64),
        label: String::from_utf8_lossy(&s[108..120])
            .trim_end_matches('\0')
            .trim()
            .to_string(),
    };
    (matches!(version & 15, 4 | 5)
        && (512..=65536).contains(&bs)
        && bs.is_power_of_two()
        && (256..=2048).contains(&inode)
        && inode.is_power_of_two()
        && inode << inopblog == bs as usize
        && vol.agblocks > 0
        && (1..=31).contains(&agblklog)
        && vol.agblocks <= 1 << agblklog
        && vol.agcount > 0
        && (bs as usize..=65536).contains(&vol.dir_block))
    .then_some(vol)
}

pub fn detect(src: &dyn BlockSource) -> bool {
    open(src).is_some()
}

/// A run of file blocks.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Rec {
    off: u64,
    /// Counted from the start of the volume.
    block: u64,
    count: u64,
    /// Reserved but never written: reads as zeros.
    unwritten: bool,
}

#[derive(Clone, Debug)]
struct Core {
    mode: u16,
    size: u64,
    blocks: u64,
    extents: u64,
    modified: Option<i64>,
    created: Option<i64>,
    gen: u32,
    realtime: bool,
}

/// Where a file's block list is kept.
#[derive(Clone, Debug)]
enum Fork {
    List(Vec<u8>),
    /// Header size, level and record count, then keys and pointers.
    Tree {
        raw: Vec<u8>,
        head: usize,
        level: u16,
        count: usize,
    },
    Inline(Vec<u8>),
}

/// An inode as stored on disk (`journal` false) or in the journal, where
/// numbers are in the computer's own byte order.
fn core(b: &[u8], journal: bool) -> Option<Core> {
    let u16_ = |o| if journal { le16(b, o) } else { be16(b, o) };
    let u32_ = |o| if journal { le32(b, o) } else { be32(b, o) };
    let u64_ = |o| if journal { le64(b, o) } else { be64(b, o) };
    if b.len() < 96 || u16_(0) != 0x494E || !(1..=3).contains(&b[4]) {
        return None;
    }
    let v3 = b[4] == 3;
    let flags2 = if v3 { u64_(120) } else { 0 };
    let time = |o: usize| {
        let secs = if flags2 & 8 != 0 {
            (u64_(o) / 1_000_000_000) as i64 - (1 << 31)
        } else {
            u32_(o) as i32 as i64
        };
        (secs != 0).then_some(secs)
    };
    Some(Core {
        mode: u16_(2),
        size: u64_(56),
        blocks: u64_(64),
        extents: if flags2 & 16 != 0 {
            u64_(24)
        } else {
            u32_(76) as u64
        },
        modified: time(40),
        created: if v3 { time(144) } else { None },
        gen: u32_(92),
        realtime: u16_(90) & 1 != 0,
    })
}

impl Vol<'_> {
    /// Block number inside the volume, from XFS's group-and-block form.
    fn linear(&self, fsb: u64) -> Option<u64> {
        let (ag, b) = (fsb >> self.agblklog, fsb & ((1 << self.agblklog) - 1));
        (ag < self.agcount && b < self.agblocks).then(|| ag * self.agblocks + b)
    }

    fn read(&self, block: u64, len: usize) -> Option<Vec<u8>> {
        self.src.read_full(block.checked_mul(self.bs)?, len).ok()
    }

    fn inode_at(&self, ino: u64) -> Option<u64> {
        let block = self.linear(ino >> self.inopblog)?;
        Some(block * self.bs + (ino & ((1 << self.inopblog) - 1)) * self.inode as u64)
    }

    fn rec(&self, b: &[u8]) -> Option<Rec> {
        let (a, c) = (be64(b, 0), be64(b, 8));
        let fsb = (a & 0x1FF) << 43 | c >> 21;
        let r = Rec {
            off: a >> 9 & ((1 << 54) - 1),
            block: self.linear(fsb)?,
            count: c & 0x1F_FFFF,
            unwritten: a >> 63 == 1,
        };
        let inside = r.block % self.agblocks + r.count <= self.agblocks;
        (r.count > 0 && fsb > 0 && inside && r.off < (1 << 63) / self.bs).then_some(r)
    }

    /// Records up to the first impossible one.
    fn recs(&self, b: &[u8], max: u64) -> Vec<Rec> {
        let mut out: Vec<Rec> = Vec::new();
        for c in b.as_chunks::<16>().0.iter().take(max as usize) {
            match self.rec(c) {
                Some(r) if out.last().is_none_or(|p| p.off + p.count <= r.off) => out.push(r),
                _ => break,
            }
        }
        out
    }

    fn head(&self, long: bool) -> usize {
        match (long, self.v5) {
            (true, true) => 72,
            (true, false) => 24,
            (false, true) => 56,
            (false, false) => 16,
        }
    }

    fn tree(&self, fsb: u64, level: u16, out: &mut Vec<Rec>, seen: &mut HashSet<u64>) {
        // Damaged trees may lead to the same block over and over.
        if seen.len() >= 1 << 18 || !seen.insert(fsb) {
            return;
        }
        let Some(b) = self
            .linear(fsb)
            .and_then(|n| self.read(n, self.bs as usize))
        else {
            return;
        };
        if !matches!(&b[..4], b"BMAP" | b"BMA3") || be16(&b, 4) != level {
            return;
        }
        let (head, n) = (self.head(true), be16(&b, 6) as usize);
        if level == 0 {
            let end = (head + n * 16).min(b.len());
            out.extend(self.recs(&b[head..end], u64::MAX));
            return;
        }
        let max = (b.len() - head) / 16;
        for i in 0..n.min(max) {
            self.tree(be64(&b, head + max * 8 + i * 8), level - 1, out, seen);
        }
    }

    fn map(&self, f: &Fork, max: u64) -> Vec<Rec> {
        match f {
            Fork::Inline(_) => Vec::new(),
            Fork::List(b) => self.recs(b, max),
            Fork::Tree {
                raw,
                head,
                level,
                count,
            } => {
                let mut out = Vec::new();
                let room = raw.len().saturating_sub(*head) / 16;
                let mut seen = HashSet::new();
                if (1..8).contains(level) && *count <= room {
                    for i in 0..*count {
                        let p = be64(raw, head + room * 8 + i * 8);
                        self.tree(p, level - 1, &mut out, &mut seen);
                    }
                }
                out.sort_by_key(|r| r.off);
                out.dedup_by(|b, a| a.off + a.count > b.off);
                out
            }
        }
    }

    /// The data part of an inode on disk.
    fn disk_fork(&self, b: &[u8]) -> Fork {
        let start = if b[4] == 3 { 176 } else { 100 };
        let end = match b[82] as usize * 8 {
            0 => b.len(),
            n => (start + n).min(b.len()),
        };
        let raw = b[start..end].to_vec();
        match b[5] {
            1 => Fork::Inline(raw),
            3 => Self::small_root(raw),
            _ => Fork::List(raw),
        }
    }

    fn small_root(raw: Vec<u8>) -> Fork {
        Fork::Tree {
            head: 4,
            level: be16(&raw, 0),
            count: be16(&raw, 2) as usize,
            raw,
        }
    }

    /// The block list a freed inode still holds, if it makes sense.
    fn leftover(&self, b: &[u8]) -> Vec<Rec> {
        let raw = b[if b[4] == 3 { 176 } else { 100 }..].to_vec();
        let list = self.recs(&raw, u64::MAX);
        if list.first().is_some_and(|r| r.off == 0) {
            return list;
        }
        let list = self.map(&Self::small_root(raw), u64::MAX);
        if list.first().is_some_and(|r| r.off == 0) {
            list
        } else {
            Vec::new()
        }
    }

    /// Leaf blocks of a per-group index, from left to right.
    fn leaves(
        &self,
        ag: u64,
        root: u32,
        level: u32,
        node: (usize, usize),
        f: &mut dyn FnMut(&[u8]),
    ) {
        let head = self.head(false);
        let read = |n: u32| {
            ((n as u64) < self.agblocks)
                .then(|| self.read(ag * self.agblocks + n as u64, self.bs as usize))
                .flatten()
        };
        let mut n = root;
        for l in (1..level).rev() {
            let Some(b) = read(n).filter(|b| be16(b, 4) as u32 == l) else {
                return;
            };
            // Keys, then pointers of four bytes.
            n = be32(&b, head + (b.len() - head) / (node.0 + 4) * node.0);
        }
        let mut seen = HashSet::new();
        while n != u32::MAX && seen.insert(n) {
            let Some(b) = read(n).filter(|b| be16(b, 4) == 0) else {
                return;
            };
            let end = (head + be16(&b, 6) as usize * node.1).min(b.len());
            f(&b[head..end]);
            n = be32(&b, 12);
        }
    }
}

/// Free blocks as sorted (start, length) pairs.
struct Free(Vec<(u64, u64)>);

impl Free {
    fn count(&self, start: u64, len: u64) -> u64 {
        let i = self.0.partition_point(|f| f.0 + f.1 <= start);
        self.0[i..]
            .iter()
            .take_while(|f| f.0 < start + len)
            .map(|f| (f.0 + f.1).min(start + len) - f.0.max(start))
            .sum()
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Name {
    parent: u64,
    name: String,
    /// The journal checkpoint it was seen in; 0 if found elsewhere.
    at: u64,
}

#[derive(Default)]
struct Names {
    live: HashMap<u64, Name>,
    old: HashMap<u64, Vec<Name>>,
}

impl Names {
    fn old(&mut self, child: u64, parent: u64, name: String, at: u64) {
        let v = self.old.entry(child).or_default();
        let n = Name { parent, name, at };
        if v.last() != Some(&n) && v.len() < 64 {
            v.push(n);
        }
    }

    /// The name an inode had at checkpoint `at`: numbers are used again.
    fn best(&self, ino: u64, at: u64) -> Option<&Name> {
        let v = self.old.get(&ino)?;
        v.iter()
            .filter(|n| n.at <= at)
            .max_by_key(|n| n.at)
            .or_else(|| v.iter().min_by_key(|n| n.at))
    }
}

fn valid_name(b: &[u8]) -> Option<String> {
    if b.is_empty() || b == b"." || b == b".." || b.iter().any(|c| *c == 0 || *c == b'/') {
        return None;
    }
    Some(String::from_utf8_lossy(b).into_owned())
}

impl Vol<'_> {
    /// A small folder stored inside its inode: (child, name) pairs.
    fn small_dir(&self, b: &[u8]) -> Vec<(u64, String)> {
        let mut out = Vec::new();
        if b.len() < 6 {
            return out;
        }
        let wide = if b[1] > 0 { 8 } else { 4 };
        let mut o = 2 + wide;
        for _ in 0..b[0].max(b[1]) {
            let n = b.get(o).copied().unwrap_or(0) as usize;
            let i = o + 3 + n + self.ftype as usize;
            if n == 0 || i + wide > b.len() {
                break;
            }
            let ino = if wide == 8 {
                be64(b, i)
            } else {
                be32(b, i) as u64
            };
            match valid_name(&b[o + 3..o + 3 + n]) {
                Some(s) if self.inode_at(ino).is_some() => out.push((ino, s)),
                _ => break,
            }
            o = i + wide;
        }
        out
    }

    /// A folder block: calls `f(child, name, removed)`; returns the folder.
    fn dir_block(
        &self,
        b: &[u8],
        dir: Option<u64>,
        f: &mut dyn FnMut(u64, u64, String, bool),
    ) -> Option<()> {
        let (head, single) = match &b[..4] {
            b"XDB3" => (64, true),
            b"XDD3" => (64, false),
            b"XD2B" => (16, true),
            b"XD2D" => (16, false),
            _ => return None,
        };
        let dir = match dir {
            _ if head == 64 => be64(b, 40),
            Some(d) => d,
            // The first entry is the folder itself.
            None if single && b[24] == 1 && b[25] == b'.' => be64(b, 16),
            None => return None,
        };
        let end = if single {
            let n = be32(b, b.len() - 8) as usize;
            b.len().checked_sub(8 + n.checked_mul(8)?)?
        } else {
            b.len()
        };
        let size = |n: usize| (11 + n + self.ftype as usize).next_multiple_of(8);
        let entry = |o: usize, end: usize, start: usize| -> Option<(u64, Option<String>, usize)> {
            let n = *b.get(o + 8)? as usize;
            let next = o + size(n);
            // Every entry ends with its own position; a removed stretch
            // ends with the position where the stretch starts.
            let tag = be16(b, next - 2) as usize;
            if n == 0 || next > end || (tag != o && !(next == end && tag == start)) {
                return None;
            }
            Some((be64(b, o), valid_name(&b[o + 9..o + 9 + n]), next))
        };
        let mut o = head;
        while o + 16 <= end {
            if be16(b, o) == 0xFFFF {
                let stop = o + be16(b, o + 2) as usize;
                if stop <= o || stop > end {
                    break;
                }
                let mut p = o;
                while p + 16 <= stop {
                    let Some((ino, name, next)) = entry(p, stop, o) else {
                        break;
                    };
                    // The first four bytes were overwritten by the removal.
                    let ino = if ino >> 48 == 0xFFFF {
                        ino & 0xFFFF_FFFF
                    } else {
                        ino
                    };
                    if let Some(s) = name.filter(|_| self.inode_at(ino).is_some()) {
                        f(ino, dir, s, true);
                    }
                    p = next;
                }
                o = stop;
            } else {
                let Some((ino, name, next)) = entry(o, end, o) else {
                    break;
                };
                if let Some(s) = name.filter(|_| self.inode_at(ino).is_some()) {
                    f(ino, dir, s, false);
                }
                o = next;
            }
        }
        Some(())
    }

    /// Every name in a folder's blocks.
    fn dir_blocks(&self, ino: u64, recs: &[Rec], f: &mut dyn FnMut(u64, u64, String, bool)) {
        let per = self.dir_block as u64 / self.bs;
        let mut left = MAX_DIR_BLOCKS;
        for r in recs {
            if r.off * self.bs >= DIR_DATA_END {
                break;
            }
            // Folder blocks larger than a disk block are nearly always whole.
            for i in (0..r.count).step_by(per as usize) {
                if left == 0 {
                    return;
                }
                left -= 1;
                if let Some(b) = self.read(r.block + i, self.dir_block) {
                    if !self.v5 || be64(&b, 40) == ino {
                        self.dir_block(&b, Some(ino), f);
                    }
                }
            }
        }
    }
}

/// What is known about one use of an inode number.
#[derive(Default, Debug)]
struct State {
    core: Option<Core>,
    fork: Option<Fork>,
    leftover: Vec<Rec>,
    at: u64,
    /// Removed, but its space was not given back yet.
    held: bool,
}

/// Everything read back from the journal.
#[derive(Default)]
struct Journal {
    states: HashMap<(u64, u32), State>,
    names: Names,
    /// Finished checkpoints that may not have reached the volume itself.
    pending: Vec<Vec<Vec<u8>>>,
}

/// The volume with the pending part of its journal applied, in memory.
struct Replayed<'a> {
    src: &'a dyn BlockSource,
    sectors: HashMap<u64, [u8; 512]>,
}

impl Replayed<'_> {
    fn put(&mut self, mut at: u64, mut data: &[u8]) {
        while !data.is_empty() {
            let (n, o) = (at / 512, (at % 512) as usize);
            let len = data.len().min(512 - o);
            if !self.sectors.contains_key(&n) {
                let Some(old) = self
                    .src
                    .read_vec(n * 512, 512)
                    .ok()
                    .and_then(|v| <[u8; 512]>::try_from(v).ok())
                else {
                    return;
                };
                self.sectors.insert(n, old);
            }
            if let Some(s) = self.sectors.get_mut(&n) {
                s[o..o + len].copy_from_slice(&data[..len]);
            }
            at += len as u64;
            data = &data[len..];
        }
    }
}

impl BlockSource for Replayed<'_> {
    fn size(&self) -> u64 {
        self.src.size()
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> rx_media::Result<()> {
        self.src.read_at(offset, buf)?;
        if self.sectors.is_empty() {
            return Ok(());
        }
        let end = offset + buf.len() as u64;
        for n in offset / 512..end.div_ceil(512) {
            if let Some(s) = self.sectors.get(&n) {
                let (a, b) = ((n * 512).max(offset), (n * 512 + 512).min(end));
                buf[(a - offset) as usize..(b - offset) as usize]
                    .copy_from_slice(&s[(a - n * 512) as usize..(b - n * 512) as usize]);
            }
        }
        Ok(())
    }
    fn describe(&self) -> String {
        self.src.describe()
    }
}

/// An inode's fixed part, from the journal's byte order to the volume's.
fn to_disk(b: &[u8]) -> Vec<u8> {
    let mut v = b.to_vec();
    let mut swap = |list: &[usize], n: usize| {
        for &o in list {
            if let Some(s) = v.get_mut(o..o + n) {
                s.reverse();
            }
        }
    };
    let v3 = b[4] == 3;
    swap(&[0, 2, 6, 20, 22, 80, 88, 90], 2);
    swap(&[8, 12, 16, 72, 76, 84, 92, 96], 4);
    swap(&[24, 56, 64], 8);
    if v3 {
        swap(&[128], 4);
        swap(&[104, 112, 120, 152], 8);
    }
    if v3 && le64(b, 120) & 8 != 0 {
        swap(&[32, 40, 48, 144], 8);
    } else {
        swap(&[32, 36, 40, 44, 48, 52], 4);
        if v3 {
            swap(&[144, 148], 4);
        }
    }
    v
}

impl Vol<'_> {
    /// Records in the order they were written: (sequence, position).
    fn log_records(
        &self,
        opts: &Options,
        progress: &mut dyn FnMut(&str, u64, u64),
    ) -> Vec<(u64, u64)> {
        let mut out = Vec::new();
        let Some(start) = self.linear(self.log.0).filter(|_| self.log.0 != 0) else {
            return out;
        };
        // The header may be damaged and claim a journal longer than the volume.
        let size = (self.log.1 * self.bs).min(self.src.size().saturating_sub(start * self.bs));
        const CHUNK: u64 = 1 << 20;
        for at in (0..size).step_by(CHUNK as usize) {
            if opts.cancelled() {
                break;
            }
            progress("xfs journal", at, size);
            let len = CHUNK.min(size - at) as usize;
            let Ok(b) = self.src.read_vec(start * self.bs + at, len) else {
                continue;
            };
            for (i, s) in b.as_chunks::<512>().0.iter().enumerate() {
                if be32(s, 0) == 0xFEED_BABE {
                    out.push((be64(s, 16), at + i as u64 * 512));
                }
            }
        }
        out.sort_unstable();
        out
    }

    /// The contents of one journal record.
    fn log_record(&self, at: u64) -> Option<Vec<u8>> {
        let start = self.linear(self.log.0)? * self.bs;
        let size = self.log.1 * self.bs;
        // The journal is a ring.
        let read = |mut at: u64, mut len: usize| {
            let mut v = Vec::with_capacity(len);
            while len > 0 {
                at %= size;
                let n = (len as u64).min(size - at) as usize;
                v.extend(self.src.read_full(start + at, n).ok()?);
                at += n as u64;
                len -= n;
            }
            Some(v)
        };
        let h = read(at, 512)?;
        let (cycle, version, len) = (be32(&h, 4), be32(&h, 8), be32(&h, 12) as usize);
        let room = be32(&h, 320) as usize;
        if len == 0 || len > 1 << 20 || len as u64 > size || room > 1 << 20 {
            return None;
        }
        let heads = if version & 2 != 0 && room > 32768 {
            room.div_ceil(32768)
        } else {
            1
        };
        let h = read(at, heads * 512)?;
        let mut d = read(at + heads as u64 * 512, len.next_multiple_of(512))?;
        // The first word of every sector was swapped for the cycle number.
        for i in 0..d.len() / 512 {
            let found = be32(&d, i * 512);
            if found != cycle && found != cycle.wrapping_add(1) {
                // Overwritten from here on.
                d.truncate(i * 512);
                break;
            }
            let w = if i < 64 {
                44 + i * 4
            } else {
                i / 64 * 512 + 4 + i % 64 * 4
            };
            let word: [u8; 4] = h.get(w..w + 4)?.try_into().ok()?;
            d[i * 512..i * 512 + 4].copy_from_slice(&word);
        }
        d.truncate(len);
        Some(d)
    }

    fn journal(&self, opts: &Options, progress: Progress) -> Journal {
        let mut j = Journal::default();
        let mut open: HashMap<u32, Vec<Vec<u8>>> = HashMap::new();
        let mut at = 0;
        let records = self.log_records(opts, progress);
        // The newest record tells how far back changes may be missing from
        // the volume itself. After a proper close that is nothing.
        let tail = records
            .last()
            .and_then(|r| {
                let start = self.linear(self.log.0)? * self.bs;
                self.src.read_full(start + r.1, 512).ok()
            })
            .map_or(u64::MAX, |h| be64(&h, 24));
        let mut begun: HashMap<u32, u64> = HashMap::new();
        for (lsn, pos) in records {
            if opts.cancelled() {
                break;
            }
            let Some(d) = self.log_record(pos) else {
                continue;
            };
            let mut o = 0;
            while o + 12 <= d.len() {
                let (tid, len, flags) = (be32(&d, o), be32(&d, o + 4) as usize, d[o + 9]);
                let Some(body) = d.get(o + 12..o + 12 + len) else {
                    break;
                };
                o += 12 + len;
                if flags & 1 != 0 {
                    open.insert(tid, Vec::new());
                    begun.insert(tid, lsn);
                }
                let parts = open.entry(tid).or_default();
                match parts.last_mut() {
                    // The rest of a part that did not fit.
                    Some(p) if flags & 8 != 0 => p.extend(body),
                    _ if len > 0 || flags & 4 != 0 => parts.push(body.to_vec()),
                    _ => {}
                }
                if flags & 2 != 0 {
                    at += 1;
                    let parts = open.remove(&tid).unwrap_or_default();
                    self.checkpoint(&parts, at, &mut j);
                    if begun.remove(&tid).is_some_and(|b| b >= tail) {
                        j.pending.push(parts);
                    }
                }
            }
        }
        for parts in open.values() {
            at += 1;
            self.checkpoint(parts, at, &mut j);
        }
        j
    }

    fn checkpoint(&self, parts: &[Vec<u8>], at: u64, j: &mut Journal) {
        for (kind, p, rest) in items(parts) {
            match kind {
                0x123B if !rest.is_empty() => self.log_inode(p, rest, at, j),
                0x123C if !rest.is_empty() => self.log_buffer(p, rest, at, j),
                _ => {}
            }
        }
    }

    /// Apply what the volume itself may be missing.
    fn replay(&self, pending: &[Vec<Vec<u8>>]) -> Replayed<'_> {
        let mut out = Replayed {
            src: self.src,
            sectors: HashMap::new(),
        };
        // Blocks given up later may hold something else by now.
        let mut dropped: HashMap<u64, usize> = HashMap::new();
        for (n, parts) in pending.iter().enumerate() {
            for (kind, p, _) in items(parts) {
                if kind == 0x123C && le16(p, 4) & 2 != 0 {
                    dropped.insert(le64(p, 8), n);
                }
            }
        }
        for (n, parts) in pending.iter().enumerate() {
            let gone = |sector: u64| dropped.get(&sector).is_some_and(|&d| d >= n);
            for (kind, p, rest) in items(parts) {
                match kind {
                    // Of blocks of inodes (1) only a field not used here.
                    0x123C if le16(p, 4) & 3 == 0 && !gone(le64(p, 8)) => {
                        let Some(pos) = le64(p, 8).checked_mul(512) else {
                            continue;
                        };
                        let data = rest.concat();
                        let mut chunks = data.as_chunks::<128>().0.iter();
                        for bit in 0..le32(p, 16).min(64) as u64 * 32 {
                            let word = le32(p, 20 + bit as usize / 32 * 4);
                            if word >> (bit % 32) & 1 == 0 {
                                continue;
                            }
                            let Some(c) = chunks.next() else { break };
                            out.put(pos.saturating_add(bit * 128), c);
                        }
                    }
                    // New, still unused inodes.
                    0x123F => {
                        let (ag, block) = (be32(p, 4) as u64, be32(p, 8) as u64);
                        let (count, size) = (be32(p, 12) as u64, be32(p, 16) as usize);
                        let Some(first) = self.linear(ag << self.agblklog | block) else {
                            continue;
                        };
                        if size != self.inode || count > 4096 || gone(first * self.bs / 512) {
                            continue;
                        }
                        let mut b = vec![0; size];
                        b[..5].copy_from_slice(&[0x49, 0x4E, 0, 0, 3]);
                        b[92..96].copy_from_slice(&be32(p, 24).to_be_bytes());
                        for i in 0..count {
                            out.put(first * self.bs + i * size as u64, &b);
                        }
                    }
                    _ => {}
                }
            }
            for (kind, p, rest) in items(parts) {
                if kind == 0x123B && !rest.is_empty() && !gone(le64(p, 40)) {
                    self.replay_inode(p, rest, &mut out);
                }
            }
        }
        out
    }

    fn replay_inode(&self, p: &[u8], rest: &[Vec<u8>], out: &mut Replayed) {
        let fields = le32(p, 4);
        let (Some(c), Some(pos)) = (core(&rest[0], true), self.inode_at(le64(p, 16))) else {
            return;
        };
        let start = if rest[0][4] == 3 { 176 } else { 100 };
        let mut head = to_disk(&rest[0]);
        head.truncate(start);
        out.put(pos, &head);
        let room = match rest[0][82] as usize * 8 {
            0 => self.inode - start,
            n => n.min(self.inode - start),
        };
        let Some(r) = rest.get(1) else { return };
        if fields & 2 != 0 || fields & 4 != 0 && c.extents > 0 {
            out.put(pos + start as u64, &r[..r.len().min(room)]);
        } else if fields & 8 != 0 {
            // The same tree root, with a shorter header and other spacing.
            let (from, count) = (self.head(true), be16(r, 6) as usize);
            let (there, here) = (
                r.len().saturating_sub(from) / 16,
                room.saturating_sub(4) / 16,
            );
            if r.len() < from || room < 4 || count > there || count > here {
                return;
            }
            let mut b = vec![0; room];
            b[..4].copy_from_slice(&r[4..8]);
            b[4..4 + count * 8].copy_from_slice(&r[from..from + count * 8]);
            b[4 + here * 8..][..count * 8].copy_from_slice(&r[from + there * 8..][..count * 8]);
            out.put(pos + start as u64, &b);
        }
    }

    fn log_inode(&self, p: &[u8], rest: &[Vec<u8>], at: u64, j: &mut Journal) {
        let (fields, ino) = (le32(p, 4), le64(p, 16));
        let Some(c) = core(&rest[0], true).filter(|c| c.mode != 0) else {
            return;
        };
        if self.inode_at(ino).is_none() {
            return;
        }
        let fork = rest.get(1).and_then(|r| {
            if fields & 2 != 0 {
                Some(Fork::Inline(r.clone()))
            } else if fields & 4 != 0 && c.extents > 0 {
                Some(Fork::List(
                    r[..r.len().min(c.extents as usize * 16)].to_vec(),
                ))
            } else if fields & 8 != 0 {
                // Kept here with a full block header.
                Some(Fork::Tree {
                    head: self.head(true),
                    level: be16(r, 4),
                    count: be16(r, 6) as usize,
                    raw: r.clone(),
                })
            } else {
                None
            }
        });
        if c.mode & 0xF000 == DIR {
            match &fork {
                Some(Fork::Inline(b)) => {
                    for (child, name) in self.small_dir(b) {
                        j.names.old(child, ino, name, at);
                    }
                }
                Some(f) => {
                    let recs = self.map(f, c.extents);
                    self.dir_blocks(ino, &recs, &mut |child, dir, name, _| {
                        j.names.old(child, dir, name, at)
                    });
                }
                None => {}
            }
        }
        let s = j.states.entry((ino, c.gen)).or_default();
        s.at = at;
        // Deleting first cuts a file to nothing; keep what was there before.
        if c.size > 0 || s.core.is_none() {
            if fork.is_some() {
                s.fork = fork;
            }
            s.core = Some(c);
        }
    }

    /// Changed parts of a folder block, laid over what is there now.
    fn log_buffer(&self, p: &[u8], rest: &[Vec<u8>], at: u64, j: &mut Journal) {
        // Kinds 10 and 11 are folder blocks.
        if !matches!(le16(p, 4) >> 11, 10 | 11) {
            return;
        }
        let len = le16(p, 6) as usize * 512;
        let words = le32(p, 16).min(64) as usize;
        if len < 512 || len > self.dir_block {
            return;
        }
        let Some(pos) = le64(p, 8).checked_mul(512) else {
            return;
        };
        let Ok(mut b) = self.src.read_vec(pos, len) else {
            return;
        };
        let data = rest.concat();
        let mut chunks = data.as_chunks::<128>().0.iter();
        for bit in 0..words * 32 {
            if le32(p, 20 + bit / 32 * 4) >> (bit % 32) & 1 == 0 {
                continue;
            }
            let (Some(c), Some(dst)) = (chunks.next(), b.get_mut(bit * 128..bit * 128 + 128))
            else {
                break;
            };
            dst.copy_from_slice(c);
        }
        if b.len() == self.dir_block {
            self.dir_block(&b, None, &mut |child, dir, name, _| {
                j.names.old(child, dir, name, at)
            });
        }
    }
}

/// The items of a checkpoint: kind, description, and what goes with it.
fn items(parts: &[Vec<u8>]) -> impl Iterator<Item = (u16, &[u8], &[Vec<u8>])> {
    let mut i = 0;
    std::iter::from_fn(move || {
        while let Some(p) = parts.get(i) {
            let (kind, n) = (le16(p, 0), le16(p, 2) as usize);
            if (0x1236..=0x1260).contains(&kind) && n > 0 && i + n <= parts.len() {
                let rest = &parts[i + 1..i + n];
                i += n;
                return Some((kind, &p[..], rest));
            }
            i += 1;
        }
        None
    })
}

pub fn scan(
    src: &dyn BlockSource,
    opts: &Options,
    progress: Progress,
) -> Result<(String, Vec<Entry>)> {
    let Some(vol) = open(src) else {
        bail!("damaged XFS header");
    };
    let mut j = vol.journal(opts, progress);
    let now = vol.replay(&std::mem::take(&mut j.pending));
    let src: &dyn BlockSource = &now;
    let vol = Vol {
        src,
        label: vol.label.clone(),
        ..vol
    };

    // ---- inodes and free space of every group
    let mut free = Vec::new();
    let mut live: HashMap<u64, (u32, bool)> = HashMap::new();
    let mut live_files: Vec<(u64, Core, Fork)> = Vec::new();
    let sector = be16(&src.read_full(0, 512)?, 102).max(512) as u64;
    let mut read_any = false;
    // The header may be damaged and claim far more groups than there is room for.
    let groups = vol.agcount.min(src.size() / (vol.agblocks * vol.bs) + 1);
    for ag in 0..groups {
        if opts.cancelled() {
            break;
        }
        progress("xfs inodes", ag, groups);
        let base = ag * vol.agblocks;
        let at = |n: u64| src.read_full(base * vol.bs + n * sector, 512).ok();
        if let Some(f) = at(1).filter(|f| f.starts_with(b"XAGF")) {
            vol.leaves(ag, be32(&f, 16), be32(&f, 28), (8, 8), &mut |b| {
                for r in b.as_chunks::<8>().0 {
                    free.push((base + be32(r, 0) as u64, be32(r, 4) as u64));
                }
            });
        }
        let Some(i) = at(2).filter(|i| i.starts_with(b"XAGI")) else {
            continue;
        };
        read_any = true;
        let mut chunks = Vec::new();
        vol.leaves(ag, be32(&i, 20), be32(&i, 24), (4, 16), &mut |b| {
            for r in b.as_chunks::<16>().0 {
                // Groups may be only partly there, in steps of four inodes.
                let holes = if vol.v5 { be16(r, 4) } else { 0 };
                chunks.push((be32(r, 0) as u64, holes, be64(r, 8)));
            }
        });
        for (first, holes, unused) in chunks {
            if opts.cancelled() {
                break;
            }
            let first = ag << (vol.agblklog + vol.inopblog) | first;
            let whole = vol
                .inode_at(first)
                .filter(|_| holes == 0)
                .and_then(|p| src.read_full(p, 64 * vol.inode).ok());
            for k in 0..64u64 {
                if holes >> (k / 4) & 1 != 0 {
                    continue;
                }
                let ino = first + k;
                let b = match &whole {
                    Some(w) => w[k as usize * vol.inode..][..vol.inode].to_vec(),
                    None => match vol.inode_at(ino).map(|p| src.read_full(p, vol.inode)) {
                        Some(Ok(b)) => b,
                        _ => continue,
                    },
                };
                let Some(c) = core(&b, false) else { continue };
                if unused >> k & 1 == 0 {
                    let is_dir = c.mode & 0xF000 == DIR;
                    let fork = vol.disk_fork(&b);
                    // No name points to it any more: removed just before the
                    // volume was cut off.
                    if b[4] > 1 && be32(&b, 16) == 0 {
                        if is_dir {
                            let names = &mut j.names;
                            vol.dir_blocks(ino, &vol.map(&fork, c.extents), &mut |c, d, n, _| {
                                names.old(c, d, n, 0)
                            });
                        } else if c.mode & 0xF000 == FILE && c.size > 0 {
                            let s = j.states.entry((ino, c.gen)).or_default();
                            (s.core, s.fork, s.held) = (Some(c), Some(fork), true);
                        }
                        continue;
                    }
                    live.insert(ino, (c.gen, is_dir));
                    if is_dir {
                        let names = &mut j.names;
                        let mut put = |child, parent, name, removed| {
                            if removed {
                                names.old(child, parent, name, 0);
                            } else {
                                let n = Name {
                                    parent,
                                    name,
                                    at: 0,
                                };
                                names.live.insert(child, n);
                            }
                        };
                        if let Fork::Inline(b) = &fork {
                            for (child, name) in vol.small_dir(b) {
                                put(child, ino, name, false);
                            }
                        } else {
                            vol.dir_blocks(ino, &vol.map(&fork, c.extents), &mut put);
                        }
                    }
                    if opts.include_live && matches!(c.mode & 0xF000, DIR | FILE) {
                        live_files.push((ino, c, fork));
                    }
                } else if c.mode == 0 {
                    let list = vol.leftover(&b);
                    let Some(r) = list.first() else { continue };
                    let was = c.gen.wrapping_sub(1);
                    // A removed folder: only its names are of use.
                    let head = vol.read(r.block, 4).unwrap_or_default();
                    if matches!(&head[..], b"XDB3" | b"XDD3" | b"XD2B" | b"XD2D") {
                        let names = &mut j.names;
                        vol.dir_blocks(ino, &list, &mut |child, dir, name, _| {
                            names.old(child, dir, name, 0)
                        });
                        continue;
                    }
                    j.states.entry((ino, was)).or_default().leftover = list;
                }
            }
        }
    }
    if !read_any {
        bail!("the lists of files on this XFS volume are damaged; use a carving scan");
    }
    free.sort_unstable();
    let free = Free(free);

    // ---- listing
    let names = &j.names;
    let path = |ino: u64, at: u64, is_live: bool| -> (String, String) {
        let first = if is_live {
            names.live.get(&ino)
        } else {
            names.best(ino, at)
        };
        let Some(first) = first else {
            let n = format!("inode-{ino}");
            return (format!("/$Orphan/{n}"), n);
        };
        let mut parts = vec![first.name.clone()];
        let mut p = first.parent;
        let mut seen = HashSet::new();
        while p != vol.root {
            let next = match live.get(&p) {
                Some((_, true)) => names.live.get(&p),
                _ => names.best(p, at),
            };
            match next {
                Some(n) if seen.insert(p) => {
                    parts.push(n.name.clone());
                    p = n.parent;
                }
                _ => {
                    parts.push("$Orphan".into());
                    break;
                }
            }
        }
        let path = parts.iter().rev().map(|s| format!("/{s}")).collect();
        (path, first.name.clone())
    };

    let mut out = Vec::new();
    let mut dead: Vec<(&(u64, u32), &State)> = j
        .states
        .iter()
        .filter(|((ino, gen), _)| live.get(ino).is_none_or(|l| l.0 != *gen))
        .collect();
    dead.sort_by_key(|d| *d.0);
    for (&(ino, gen), s) in dead {
        // Groups given back whole keep their inodes as they were.
        let disk = (!live.contains_key(&ino))
            .then(|| vol.inode_at(ino))
            .flatten()
            .and_then(|p| src.read_full(p, vol.inode).ok())
            .and_then(|b| Some((core(&b, false)?, vol.disk_fork(&b))))
            .filter(|(c, _)| c.gen == gen && c.mode & 0xF000 == FILE && c.size > 0);
        let known = s.core.clone().or(disk.as_ref().map(|d| d.0.clone()));
        let (p, name) = path(ino, s.at, false);
        let mut x = Entry::new("XFS", p, name);
        let Some(c) = known else {
            // Only the block list is left.
            let end = s.leftover.last().map_or(0, |r| r.off + r.count);
            x.size = end * vol.bs;
            fill(&vol, &free, &mut x, &s.leftover);
            x.note =
                Some("its exact length is gone, so there may be extra bytes at the end".into());
            out.push(x);
            continue;
        };
        if !matches!(c.mode & 0xF000, DIR | FILE) {
            continue;
        }
        let mut recs = s
            .fork
            .as_ref()
            .map(|f| vol.map(f, c.extents))
            .unwrap_or_default();
        if recs.is_empty() {
            recs = s.leftover.clone();
        }
        if recs.is_empty() {
            recs = disk
                .map(|(c, f)| vol.map(&f, c.extents))
                .unwrap_or_default();
        }
        describe(&vol, &free, &mut x, &c, &recs);
        if s.held {
            untouched(&mut x);
        }
        out.push(x);
    }
    for (ino, c, fork) in &live_files {
        if *ino == vol.root {
            continue;
        }
        let (p, name) = path(*ino, 0, true);
        // Without a name it is one of the volume's own lists.
        if !names.live.contains_key(ino) {
            continue;
        }
        let mut x = Entry::new("XFS", p, name);
        x.deleted = false;
        describe(&vol, &free, &mut x, c, &vol.map(fork, c.extents));
        untouched(&mut x);
        out.push(x);
    }
    Ok((vol.label.clone(), out))
}

/// Its space still belongs to it, so nothing can have been overwritten.
fn untouched(x: &mut Entry) {
    if !x.is_dir && !x.extents.is_empty() {
        x.intact_percent = 100;
        x.chance = Chance::Excellent;
        x.note = None;
    }
}

fn describe(vol: &Vol, free: &Free, x: &mut Entry, c: &Core, recs: &[Rec]) {
    x.modified = c.modified;
    x.created = c.created;
    x.is_dir = c.mode & 0xF000 == DIR;
    if x.is_dir || c.size == 0 {
        x.intact_percent = 100;
        x.chance = Chance::Excellent;
        return;
    }
    x.size = c.size;
    if c.realtime {
        x.note = Some("kept on a separate real-time device, which is not supported".into());
    } else if recs.is_empty() && c.blocks > 0 {
        x.note = Some("the list of its blocks is gone".into());
    } else {
        fill(vol, free, x, recs);
    }
}

/// Turn a block list into readable pieces, with holes as zeros.
fn fill(vol: &Vol, free: &Free, x: &mut Entry, recs: &[Rec]) {
    let mut pos = 0;
    let (mut ok, mut all) = (0, 0);
    let hole = |len| Extent {
        offset: 0,
        len,
        sparse: true,
    };
    for r in recs {
        let start = r.off * vol.bs;
        if start >= x.size {
            break;
        }
        if start > pos {
            x.extents.push(hole(start - pos));
        }
        let len = (r.count * vol.bs).min(x.size - start);
        x.extents.push(Extent {
            offset: r.block * vol.bs,
            len,
            sparse: r.unwritten,
        });
        if !r.unwritten {
            let n = len.div_ceil(vol.bs);
            all += n;
            ok += free.count(r.block, n);
        }
        pos = start + len;
    }
    if pos < x.size {
        x.extents.push(hole(x.size - pos));
    }
    x.intact_percent = percent(ok, all.max(1));
    if all == 0 {
        x.intact_percent = 100;
    }
    x.chance = Chance::from_percent(x.intact_percent);
    if x.intact_percent < 100 {
        x.note = Some("some of its blocks are now used by other files".into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rx_media::MemSource;

    fn volume(data: Vec<u8>) -> MemSource {
        let mut d = vec![0u8; 512];
        d[..4].copy_from_slice(b"XFSB");
        d[4..8].copy_from_slice(&4096u32.to_be_bytes());
        d[56..64].copy_from_slice(&128u64.to_be_bytes());
        d[84..88].copy_from_slice(&1000u32.to_be_bytes());
        d[88..92].copy_from_slice(&4u32.to_be_bytes());
        d[100..102].copy_from_slice(&0xB4A5u16.to_be_bytes());
        d[104..106].copy_from_slice(&512u16.to_be_bytes());
        d[108..111].copy_from_slice(b"vol");
        d[123] = 3;
        d[124] = 10;
        d[219] = 1;
        d.extend(data);
        MemSource {
            name: "v".into(),
            data: d,
        }
    }

    #[test]
    fn block_records() {
        let src = volume(vec![]);
        let v = open(&src).unwrap();
        assert_eq!((v.label.as_str(), v.v5, v.ftype), ("vol", true, true));
        // File block 5, group 2 block 7, 9 blocks.
        let fsb = 2u64 << 10 | 7;
        let mut b = (5u64 << 9 | fsb >> 43).to_be_bytes().to_vec();
        b.extend((fsb << 21 | 9).to_be_bytes());
        let r = v.rec(&b).unwrap();
        assert_eq!((r.off, r.block, r.count, r.unwritten), (5, 2007, 9, false));
        // Past the end of its group.
        let mut b = vec![0; 8];
        b.extend((995u64 << 21 | 9).to_be_bytes());
        assert!(v.rec(&b).is_none());
    }

    #[test]
    fn removed_names_in_a_folder_block() {
        let src = volume(vec![]);
        let v = open(&src).unwrap();
        let mut b = vec![0u8; 4096];
        b[..4].copy_from_slice(b"XDD3");
        b[40..48].copy_from_slice(&128u64.to_be_bytes());
        let mut o = 64;
        for (ino, name) in [(131u64, "keep.txt"), (132, "gone.txt"), (133, "also gone")] {
            let next = o + (12 + name.len()).next_multiple_of(8);
            b[o..o + 8].copy_from_slice(&ino.to_be_bytes());
            b[o + 8] = name.len() as u8;
            b[o + 9..o + 9 + name.len()].copy_from_slice(name.as_bytes());
            b[next - 2..next].copy_from_slice(&(o as u16).to_be_bytes());
            o = next;
        }
        // Remove the last two, as one stretch to the end of the block.
        let start = 64 + 24;
        b[start..start + 2].fill(0xFF);
        b[start + 2..start + 4].copy_from_slice(&((4096 - start) as u16).to_be_bytes());
        b[4094..].copy_from_slice(&(start as u16).to_be_bytes());
        let mut got = Vec::new();
        v.dir_block(&b, None, &mut |i, d, n, gone| got.push((i, d, n, gone)));
        assert_eq!(
            got,
            [
                (131, 128, "keep.txt".to_string(), false),
                (132, 128, "gone.txt".to_string(), true),
                (133, 128, "also gone".to_string(), true),
            ]
        );
    }

    #[test]
    fn free_space() {
        let f = Free(vec![(10, 5), (20, 10)]);
        assert_eq!(f.count(12, 10), 5);
        assert_eq!(f.count(0, 5), 0);
        assert_eq!(f.count(22, 3), 3);
    }

    #[test]
    fn noise_does_not_panic() {
        let mut seed = 7u32;
        for _ in 0..200 {
            let data: Vec<u8> = (0..40_000)
                .map(|_| {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (seed >> 24) as u8 & (seed >> 16) as u8
                })
                .collect();
            let src = volume(data.clone());
            let v = open(&src).unwrap();
            v.small_dir(&data);
            v.leftover(&{
                let mut b = data[..512].to_vec();
                b[4] = 3;
                b
            });
            let mut b = data[..4096].to_vec();
            for m in [b"XDB3", b"XDD3", b"XD2B", b"XD2D"] {
                b[..4].copy_from_slice(m);
                v.dir_block(&b, Some(1), &mut |_, _, _, _| {});
            }
            let _ = scan(&src, &Options::default(), &mut |_, _, _| {});
        }
    }
}
