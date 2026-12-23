//! ext2/3/4: deleted-file recovery from the journal.
//!
//! Deleting a file on ext3/ext4 clears its block list and size in the inode,
//! and current kernels wipe the name too, so the live metadata is no help.
//! The journal (inode 8) keeps earlier copies of the same metadata blocks
//! until it wraps around. This engine indexes every block copy still in the
//! journal and finds inodes that were in use in a copy but are gone, or belong
//! to a different file, on disk now. Names come from journal copies of
//! directory blocks and from slack space in live ones.
//!
//! A file deleted so long ago that the journal has been overwritten cannot be
//! listed here; only a carving scan can find it.

use crate::undelete::{percent, Chance, Entry, Extent, Options, Progress};
use crate::{le16, le32};
use anyhow::{bail, Result};
use rx_media::BlockSource;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};

const JBD_MAGIC: u32 = 0xC03B_3998;
const EXTENTS_FL: u32 = 0x8_0000;
const INLINE_FL: u32 = 0x1000_0000;
const ENCRYPT_FL: u32 = 0x800;
const S_IFDIR: u16 = 0x4000;
const S_IFREG: u16 = 0x8000;

fn be32(b: &[u8], o: usize) -> u32 {
    u32::from_be_bytes(b[o..o + 4].try_into().unwrap())
}

/// Does this volume have an ext2/3/4 superblock?
pub fn detect(src: &dyn BlockSource) -> bool {
    src.read_full(1024, 1024).is_ok_and(|s| {
        le16(&s, 56) == 0xEF53 && le32(&s, 24) <= 6 && le32(&s, 40) != 0 && le32(&s, 32) != 0
    })
}

struct Group {
    bitmap: u64,
    table: u64,
    flags: u16,
    itable_unused: u32,
}

/// One copy of a filesystem block held in the journal.
#[derive(Clone, Copy)]
struct JCopy {
    seq: u32,
    /// Where the copy lives (filesystem block number).
    at: u64,
    /// The first four bytes were the journal magic and were zeroed.
    escaped: bool,
}

struct Ext<'a> {
    src: &'a dyn BlockSource,
    bs: u64,
    blocks: u64,
    first_block: u64,
    bpg: u64,
    ipg: u32,
    inodes: u32,
    inode_size: usize,
    groups: Vec<Group>,
    journal: HashMap<u64, Vec<JCopy>>,
    /// Transactions from this one on were never written back to their place.
    dirty_from: Option<u32>,
    bitmaps: RefCell<HashMap<u64, Option<Vec<u8>>>>,
    /// Block numbers one block list may still use. None has more than there
    /// are blocks, but damaged ones can lead to the same blocks over and over.
    budget: Cell<u64>,
}

#[derive(Clone, Copy, Debug)]
struct Run {
    logical: u64,
    len: u64,
    phys: u64,
    unwritten: bool,
}

#[derive(Clone)]
struct Inode {
    raw: Vec<u8>,
}

impl Inode {
    fn mode(&self) -> u16 {
        le16(&self.raw, 0) & 0xF000
    }
    fn links(&self) -> u16 {
        le16(&self.raw, 26)
    }
    fn dtime(&self) -> u32 {
        le32(&self.raw, 20)
    }
    fn flags(&self) -> u32 {
        le32(&self.raw, 32)
    }
    fn generation(&self) -> u32 {
        le32(&self.raw, 100)
    }
    fn size(&self) -> u64 {
        le32(&self.raw, 4) as u64 | (le32(&self.raw, 108) as u64) << 32
    }
    fn in_use(&self) -> bool {
        self.links() > 0 && self.dtime() == 0 && self.mode() != 0
    }
    fn time(&self, base: usize, extra: usize) -> Option<i64> {
        let has_extra = self.raw.len() >= 132 && 128 + le16(&self.raw, 128) as usize >= extra + 4;
        let t = le32(&self.raw, base) as i32 as i64;
        let epoch = if has_extra && self.raw.len() >= extra + 4 {
            (le32(&self.raw, extra) & 3) as i64
        } else {
            0
        };
        (t != 0).then_some(t + (epoch << 32))
    }
    fn mtime(&self) -> Option<i64> {
        self.time(16, 136)
    }
    fn crtime(&self) -> Option<i64> {
        if self.raw.len() < 152 || (le16(&self.raw, 128) as usize) < 24 {
            return None;
        }
        self.time(144, 148)
    }
}

impl Ext<'_> {
    fn disk(&self, n: u64) -> Option<Vec<u8>> {
        if n == 0 || n >= self.blocks {
            return None;
        }
        self.src.read_full(n * self.bs, self.bs as usize).ok()
    }

    fn copy(&self, c: &JCopy) -> Option<Vec<u8>> {
        let mut b = self.disk(c.at)?;
        if c.escaped {
            b[0..4].copy_from_slice(&JBD_MAGIC.to_be_bytes());
        }
        Some(b)
    }

    fn copies(&self, n: u64) -> &[JCopy] {
        self.journal.get(&n).map_or(&[], |v| v.as_slice())
    }

    /// The block as the filesystem sees it now: after an unclean unmount the
    /// newest version may still be only in the journal.
    fn current(&self, n: u64) -> Option<Vec<u8>> {
        if let Some(from) = self.dirty_from {
            if let Some(c) = self.copies(n).last().filter(|c| c.seq >= from) {
                return self.copy(c);
            }
        }
        self.disk(n)
    }

    /// Every version of a metadata block, newest first.
    fn versions(&self, n: u64) -> Vec<Vec<u8>> {
        let mut v: Vec<Vec<u8>> = self.disk(n).into_iter().collect();
        v.extend(self.copies(n).iter().rev().filter_map(|c| self.copy(c)));
        v
    }

    fn is_free(&self, block: u64) -> bool {
        if block < self.first_block || block >= self.blocks {
            return false;
        }
        let g = (block - self.first_block) / self.bpg;
        let bit = ((block - self.first_block) % self.bpg) as usize;
        let mut cache = self.bitmaps.borrow_mut();
        let map = cache.entry(g).or_insert_with(|| {
            let gd = self.groups.get(g as usize)?;
            if gd.flags & 2 != 0 {
                return Some(vec![0; self.bs as usize]); // BLOCK_UNINIT: all free
            }
            self.current(gd.bitmap)
        });
        map.as_ref()
            .and_then(|m| m.get(bit / 8))
            .is_some_and(|x| x & (1 << (bit % 8)) == 0)
    }

    /// Data runs of an inode, or `None` when the block list is gone.
    fn runs(&self, ino: &Inode) -> Option<Vec<Run>> {
        let ib = &ino.raw[40..100];
        self.budget.set(self.blocks.saturating_add(1024));
        let mut out = Vec::new();
        if ino.flags() & EXTENTS_FL != 0 {
            if le16(ib, 0) != 0xF30A {
                return None;
            }
            self.walk_extents(ib, le16(ib, 6), &mut out)?;
        } else {
            let mut logical = 0u64;
            for i in 0..12 {
                push_ptr(&mut out, logical, le32(ib, i * 4) as u64);
                logical += 1;
            }
            let need = ino.size().div_ceil(self.bs);
            for level in 1..=3u32 {
                if logical >= need {
                    break;
                }
                let p = le32(ib, (11 + level as usize) * 4) as u64;
                self.walk_indirect(p, level, &mut logical, need, &mut out)?;
            }
        }
        out.sort_by_key(|r| r.logical);
        Some(out)
    }

    fn spend(&self) -> Option<()> {
        self.budget.set(self.budget.get().checked_sub(1)?);
        Some(())
    }

    fn walk_extents(&self, node: &[u8], depth: u16, out: &mut Vec<Run>) -> Option<()> {
        if depth > 5 {
            return None;
        }
        let n = le16(node, 2) as usize;
        if 12 + n * 12 > node.len() {
            return None;
        }
        for i in 0..n {
            let e = &node[12 + i * 12..24 + i * 12];
            let logical = le32(e, 0) as u64;
            if depth == 0 {
                let l = le16(e, 4) as u64;
                let phys = (le16(e, 6) as u64) << 32 | le32(e, 8) as u64;
                let (len, unwritten) = if l > 32768 {
                    (l - 32768, true)
                } else {
                    (l, false)
                };
                if len == 0 || phys < self.first_block || phys + len > self.blocks {
                    return None;
                }
                out.push(Run {
                    logical,
                    len,
                    phys,
                    unwritten,
                });
                continue;
            }
            let child = (le16(e, 8) as u64) << 32 | le32(e, 4) as u64;
            // Deleting empties tree nodes in place, so take the fullest
            // version that still starts where the parent says it does.
            let mut best: Option<(u64, Vec<Run>)> = None;
            for b in self.versions(child) {
                if le16(&b, 0) != 0xF30A
                    || le16(&b, 6) != depth - 1
                    || le16(&b, 2) == 0
                    || le32(&b, 12) as u64 != logical
                {
                    continue;
                }
                self.spend()?;
                let mut sub = Vec::new();
                if self.walk_extents(&b, depth - 1, &mut sub).is_none() {
                    continue;
                }
                let covered = sub.iter().map(|r| r.len).sum::<u64>();
                if best.as_ref().is_none_or(|(c, _)| covered > *c) {
                    best = Some((covered, sub));
                }
            }
            out.extend(best?.1);
        }
        Some(())
    }

    fn walk_indirect(
        &self,
        block: u64,
        level: u32,
        logical: &mut u64,
        need: u64,
        out: &mut Vec<Run>,
    ) -> Option<()> {
        let per = self.bs / 4;
        if block == 0 {
            *logical += per.pow(level); // a hole
            return Some(());
        }
        let b = self
            .versions(block)
            .into_iter()
            .find(|b| b.iter().any(|&x| x != 0))?;
        for i in 0..per as usize {
            if *logical >= need {
                break;
            }
            let p = le32(&b, i * 4) as u64;
            if p >= self.blocks {
                return None;
            }
            if p != 0 {
                self.spend()?;
            }
            if level == 1 {
                push_ptr(out, *logical, p);
                *logical += 1;
            } else {
                self.walk_indirect(p, level - 1, logical, need, out)?;
            }
        }
        Some(())
    }

    fn inode_home(&self, ino: u32) -> Option<(u64, usize)> {
        let i = ino.checked_sub(1)?;
        let g = self.groups.get((i / self.ipg) as usize)?;
        let byte = (i % self.ipg) as u64 * self.inode_size as u64;
        Some((
            g.table.saturating_add(byte / self.bs),
            (byte % self.bs) as usize,
        ))
    }

    fn inode_now(&self, ino: u32) -> Option<Inode> {
        let (b, o) = self.inode_home(ino)?;
        let raw = self.current(b)?[o..o + self.inode_size].to_vec();
        Some(Inode { raw })
    }
}

fn push_ptr(out: &mut Vec<Run>, logical: u64, phys: u64) {
    if phys == 0 {
        return;
    }
    if let Some(l) = out.last_mut() {
        if l.logical + l.len == logical && l.phys + l.len == phys {
            l.len += 1;
            return;
        }
    }
    out.push(Run {
        logical,
        len: 1,
        phys,
        unwritten: false,
    });
}

/// Turn block runs into byte extents covering `size`, holes included.
fn to_extents(runs: &[Run], bs: u64, size: u64) -> Vec<Extent> {
    let mut v = Vec::new();
    let mut pos = 0u64;
    for r in runs {
        let start = r.logical * bs;
        if start >= size {
            break;
        }
        if start > pos {
            v.push(Extent {
                offset: 0,
                len: start - pos,
                sparse: true,
            });
        }
        v.push(Extent {
            offset: r.phys * bs,
            len: r.len * bs,
            sparse: r.unwritten,
        });
        pos = start + r.len * bs;
    }
    if pos < size {
        v.push(Extent {
            offset: 0,
            len: size - pos,
            sparse: true,
        });
    }
    v
}

// ------------------------------------------------------------------ journal

/// A descriptor tag: (target block, escaped).
type Tag = (u64, bool);

fn parse_descriptor(b: &[u8], incompat: u32) -> Vec<Tag> {
    let (is64, v2, v3) = (incompat & 2 != 0, incompat & 8 != 0, incompat & 16 != 0);
    let size = if v3 {
        16
    } else {
        8 + if v2 { 2 } else { 0 } + if is64 { 4 } else { 0 }
    };
    let end = b.len() - if v2 || v3 { 4 } else { 0 };
    let mut v = Vec::new();
    let mut o = 12;
    while o + size <= end {
        let lo = be32(b, o) as u64;
        let (flags, hi) = if v3 {
            (be32(b, o + 4), be32(b, o + 8))
        } else {
            let f = u16::from_be_bytes([b[o + 6], b[o + 7]]) as u32;
            (f, if is64 { be32(b, o + 8) } else { 0 })
        };
        let hi = if is64 { hi } else { 0 };
        v.push((lo | (hi as u64) << 32, flags & 1 != 0));
        o += size + if flags & 2 == 0 { 16 } else { 0 };
        if flags & 8 != 0 {
            break;
        }
    }
    v
}

fn load_journal(fs: &mut Ext, inum: u32, progress: &mut dyn FnMut(&str, u64, u64)) {
    let Some(ino) = fs.inode_now(inum) else {
        return;
    };
    let Some(runs) = fs.runs(&ino) else { return };
    let phys: Vec<u64> = runs
        .iter()
        .flat_map(|r| r.phys..r.phys + r.len)
        .take(fs.blocks as usize)
        .collect();
    let Some(sb) = phys.first().and_then(|&p| fs.disk(p)) else {
        return;
    };
    if be32(&sb, 0) != JBD_MAGIC || be32(&sb, 12) as u64 != fs.bs {
        return;
    }
    let maxlen = (be32(&sb, 16) as usize).min(phys.len());
    let first = be32(&sb, 20) as usize;
    let incompat = if be32(&sb, 4) == 4 { be32(&sb, 40) } else { 0 };
    if be32(&sb, 28) != 0 {
        fs.dirty_from = Some(be32(&sb, 24));
    }
    if first == 0 || first >= maxlen {
        return;
    }
    // One pass to find every journal header, whether or not its transaction
    // was already written back: old transactions are the interesting ones.
    let mut headers: HashSet<usize> = HashSet::new();
    let mut descriptors: Vec<(usize, u32, Vec<Tag>)> = Vec::new();
    for (i, &at) in phys.iter().enumerate().take(maxlen).skip(first) {
        if i.is_multiple_of(1024) {
            progress("ext4 journal", i as u64, maxlen as u64);
        }
        let Some(b) = fs.disk(at) else { continue };
        if be32(&b, 0) != JBD_MAGIC {
            continue;
        }
        headers.insert(i);
        if be32(&b, 4) == 1 {
            descriptors.push((i, be32(&b, 8), parse_descriptor(&b, incompat)));
        }
    }
    for (at, seq, tags) in descriptors {
        let mut p = at;
        for (target, escaped) in tags {
            p += 1;
            if p >= maxlen {
                p = first;
            }
            if headers.contains(&p) {
                break; // overwritten by a newer transaction
            }
            if target < fs.blocks {
                fs.journal.entry(target).or_default().push(JCopy {
                    seq,
                    at: phys[p],
                    escaped,
                });
            }
        }
    }
    for v in fs.journal.values_mut() {
        v.sort_by_key(|c| c.seq);
    }
}

// -------------------------------------------------------------- directories

#[derive(Clone, Debug, PartialEq)]
struct Name {
    seq: u32,
    parent: u32,
    name: String,
}

fn dirent(b: &[u8], o: usize, end: usize, max_ino: u32) -> Option<(u32, usize, String)> {
    if o + 8 > end {
        return None;
    }
    let ino = le32(b, o);
    let rec = le16(b, o + 4) as usize;
    let nl = b[o + 6] as usize;
    if ino == 0 || ino > max_ino || nl == 0 || b[o + 7] > 7 {
        return None;
    }
    if rec < 8 + nl || !rec.is_multiple_of(4) || o + rec > b.len() || o + 8 + nl > end {
        return None;
    }
    let raw = &b[o + 8..o + 8 + nl];
    if raw.iter().any(|&c| c == 0 || c == b'/') {
        return None;
    }
    Some((ino, rec, String::from_utf8_lossy(raw).into_owned()))
}

/// Entries of a directory block: (inode, name, still linked). Unlinked ones
/// come from the slack left when an entry is merged into the one before it.
fn parse_dir_block(b: &[u8], max_ino: u32) -> Vec<(u32, String, bool)> {
    let mut v = Vec::new();
    let mut o = 0;
    while o + 8 <= b.len() {
        let rec = le16(b, o + 4) as usize;
        if rec < 8 || !rec.is_multiple_of(4) || o + rec > b.len() {
            return v;
        }
        let used = match dirent(b, o, o + rec, max_ino) {
            Some((ino, _, name)) => {
                let used = (8 + name.len()).div_ceil(4) * 4;
                v.push((ino, name, true));
                used
            }
            None => 0,
        };
        let mut s = o + used;
        while s + 12 <= o + rec {
            match dirent(b, s, o + rec, max_ino) {
                Some((ino, _, name)) if b[s + 7] != 0 => {
                    s += (8 + name.len()).div_ceil(4) * 4;
                    v.push((ino, name, false));
                }
                _ => s += 4,
            }
        }
        o += rec;
    }
    v
}

type Names = HashMap<u32, Vec<Name>>;

/// The name an inode had closest to journal transaction `seq`.
fn name_at(names: &Names, ino: u32, seq: u32) -> Option<&Name> {
    names
        .get(&ino)?
        .iter()
        .min_by_key(|n| (n.seq.abs_diff(seq), u32::MAX - n.seq))
}

fn folder_path(names: &Names, mut dir: u32, seq: u32) -> String {
    let mut parts = Vec::new();
    let mut seen = HashSet::new();
    while dir != 2 {
        match name_at(names, dir, seq).filter(|_| seen.insert(dir)) {
            Some(n) => {
                parts.push(n.name.clone());
                dir = n.parent;
            }
            None => {
                parts.push("$Orphan".into());
                break;
            }
        }
    }
    parts.iter().rev().map(|p| format!("/{p}")).collect()
}

// --------------------------------------------------------------------- scan

fn open(src: &dyn BlockSource) -> Result<(Ext<'_>, Vec<u8>)> {
    let sb = src.read_full(1024, 1024)?;
    if le16(&sb, 56) != 0xEF53 {
        bail!("not an ext2/3/4 superblock");
    }
    let bs = 1024u64
        .checked_shl(le32(&sb, 24))
        .filter(|b| *b <= 65536)
        .ok_or_else(|| anyhow::anyhow!("damaged ext superblock"))?;
    let incompat = le32(&sb, 96);
    let is64 = incompat & 0x80 != 0;
    let blocks = le32(&sb, 4) as u64
        | if is64 {
            (le32(&sb, 336) as u64) << 32
        } else {
            0
        };
    let blocks = blocks.min(src.size() / bs);
    let first_block = le32(&sb, 20) as u64;
    let bpg = le32(&sb, 32) as u64;
    let ipg = le32(&sb, 40);
    let inode_size = if le32(&sb, 76) == 0 {
        128
    } else {
        le16(&sb, 88) as usize
    };
    if bpg == 0 || ipg == 0 || !(128..=bs as usize).contains(&inode_size) {
        bail!("damaged ext superblock");
    }
    // One block maps the inodes of a group, and inode numbers have 32 bits.
    let n = blocks.saturating_sub(first_block).div_ceil(bpg);
    if ipg as u64 > bs * 8 || n.saturating_mul(ipg as u64) > u32::MAX as u64 - 1024 {
        bail!("damaged ext superblock");
    }
    let desc = if is64 {
        // Always 64 in practice; anything impossible is damage.
        match le16(&sb, 254) as usize {
            n @ (32 | 64 | 128 | 256 | 512 | 1024) => n,
            _ => 64,
        }
    } else {
        32
    };
    let per = bs / desc as u64;
    let first_meta = le32(&sb, 260) as u64;
    let sparse = le32(&sb, 100) & 1 != 0;
    let mut groups = Vec::with_capacity(n as usize);
    let mut cached: (u64, Vec<u8>) = (u64::MAX, vec![]);
    for g in 0..n {
        let k = g / per;
        // With META_BG the descriptors live in the group they describe.
        let at = if incompat & 0x10 != 0 && k >= first_meta {
            let g0 = k * per;
            let has_super = !sparse || is_sparse_group(g0);
            first_block + g0 * bpg + has_super as u64
        } else {
            first_block + 1 + k
        };
        if cached.0 != at {
            cached = (at, src.read_full(at * bs, bs as usize)?);
        }
        let d = &cached.1[(g % per) as usize * desc..][..desc];
        let hi = |o: usize| {
            if desc >= 64 {
                (le32(d, o) as u64) << 32
            } else {
                0
            }
        };
        groups.push(Group {
            bitmap: le32(d, 0) as u64 | hi(32),
            table: le32(d, 8) as u64 | hi(40),
            flags: le16(d, 18),
            itable_unused: le16(d, 28) as u32
                | if desc >= 64 {
                    (le16(d, 50) as u32) << 16
                } else {
                    0
                },
        });
    }
    Ok((
        Ext {
            src,
            bs,
            blocks,
            first_block,
            bpg,
            ipg,
            inodes: le32(&sb, 0),
            inode_size,
            groups,
            journal: HashMap::new(),
            dirty_from: None,
            bitmaps: RefCell::new(HashMap::new()),
            budget: Cell::new(0),
        },
        sb,
    ))
}

fn is_sparse_group(g: u64) -> bool {
    let pow = |b: u64| {
        let mut x = b;
        while x < g {
            x *= b;
        }
        x == g
    };
    g <= 1 || pow(3) || pow(5) || pow(7)
}

struct Found {
    ino: u32,
    seq: u32,
    node: Inode,
    deleted: bool,
}

pub fn scan(
    src: &dyn BlockSource,
    opts: &Options,
    progress: Progress,
) -> Result<(String, Vec<Entry>)> {
    let (mut fs, sb) = open(src)?;
    let label = String::from_utf8_lossy(&sb[120..136])
        .trim_end_matches('\0')
        .to_string();
    let fs_name = if le32(&sb, 96) & 0x40 != 0 {
        "EXT4"
    } else if le32(&sb, 92) & 4 != 0 {
        "EXT3"
    } else {
        "EXT2"
    };
    let first_ino = if le32(&sb, 76) == 0 {
        11
    } else {
        le32(&sb, 84).max(11)
    };
    let jnum = le32(&sb, 224);
    if le32(&sb, 92) & 4 != 0 && jnum != 0 {
        load_journal(&mut fs, jnum, &mut *progress);
    }
    let fs = fs;
    let now_seq = fs
        .journal
        .values()
        .filter_map(|v| v.last())
        .map(|c| c.seq)
        .max()
        .unwrap_or(0)
        .saturating_add(1);

    // Pass 1: inodes in use now. Directories are needed for paths.
    let mut found: Vec<Found> = Vec::new();
    let mut dirs: Vec<(u32, Inode)> = Vec::new();
    let per_block = (fs.bs as usize / fs.inode_size) as u32;
    let total = fs.groups.len() as u64;
    for g in 0..fs.groups.len() {
        if opts.cancelled() {
            break;
        }
        progress("ext4 inodes", g as u64, total);
        let gd = &fs.groups[g];
        if gd.flags & 1 != 0 && fs.dirty_from.is_none() {
            continue; // INODE_UNINIT
        }
        let used = fs.ipg.saturating_sub(gd.itable_unused);
        let used = if fs.dirty_from.is_some() || used == 0 {
            fs.ipg
        } else {
            used
        };
        for b in 0..used.div_ceil(per_block) {
            let Some(block) = fs.current(gd.table.saturating_add(b as u64)) else {
                continue;
            };
            for s in 0..per_block {
                let ino = g as u32 * fs.ipg + b * per_block + s + 1;
                let o = s as usize * fs.inode_size;
                let raw = &block[o..o + fs.inode_size];
                if le16(raw, 26) == 0 || ino > fs.inodes || (ino < first_ino && ino != 2) {
                    continue;
                }
                let node = Inode { raw: raw.to_vec() };
                if !node.in_use() {
                    continue;
                }
                if node.mode() == S_IFDIR {
                    dirs.push((ino, node.clone()));
                }
                if opts.include_live && ino != 2 && matches!(node.mode(), S_IFDIR | S_IFREG) {
                    found.push(Found {
                        ino,
                        seq: now_seq,
                        node,
                        deleted: false,
                    });
                }
            }
        }
    }

    // Pass 2: inodes in use in a journal copy whose file no longer exists.
    let mut seen: HashSet<(u32, u32)> = HashSet::new();
    for (g, gd) in fs.groups.iter().enumerate() {
        if opts.cancelled() {
            break;
        }
        for b in 0..fs.ipg.div_ceil(per_block) {
            let home = gd.table.saturating_add(b as u64);
            let copies = fs.copies(home);
            if copies.is_empty() {
                continue;
            }
            let Some(now) = fs.current(home) else {
                continue;
            };
            for c in copies.iter().rev() {
                let Some(old) = fs.copy(c) else { continue };
                for s in 0..per_block {
                    let ino = g as u32 * fs.ipg + b * per_block + s + 1;
                    let o = s as usize * fs.inode_size;
                    let at = |blk: &[u8]| Inode {
                        raw: blk[o..o + fs.inode_size].to_vec(),
                    };
                    let node = at(&old);
                    if ino < first_ino
                        || !node.in_use()
                        || !matches!(node.mode(), S_IFDIR | S_IFREG)
                    {
                        continue;
                    }
                    let cur = at(&now);
                    if cur.in_use() && cur.generation() == node.generation() {
                        continue; // still there
                    }
                    if !seen.insert((ino, node.generation())) {
                        continue; // a newer copy was already used
                    }
                    if node.mode() == S_IFDIR {
                        dirs.push((ino, node.clone()));
                    }
                    found.push(Found {
                        ino,
                        seq: c.seq,
                        node,
                        deleted: true,
                    });
                }
            }
        }
    }

    // Pass 3: names, from every version of every directory block.
    let mut names: Names = HashMap::new();
    let mut seen_blocks = HashSet::new();
    let dir_total = dirs.len() as u64;
    for (i, (dir, node)) in dirs.iter().enumerate() {
        if opts.cancelled() {
            break;
        }
        progress("ext4 folders", i as u64, dir_total);
        let Some(runs) = fs.runs(node) else { continue };
        for blk in runs.iter().flat_map(|r| r.phys..r.phys + r.len) {
            if !seen_blocks.insert((*dir, blk)) {
                continue;
            }
            let mut versions: Vec<(u32, Vec<u8>)> = fs
                .copies(blk)
                .iter()
                .filter_map(|c| Some((c.seq, fs.copy(c)?)))
                .collect();
            versions.extend(fs.current(blk).map(|b| (now_seq, b)));
            for (seq, b) in versions {
                let ents = parse_dir_block(&b, fs.inodes);
                // A first block names its own directory: reject reused blocks.
                if let Some((own, _, _)) = ents.first().filter(|e| e.1 == ".") {
                    if own != dir {
                        continue;
                    }
                }
                for (ino, name, linked) in ents {
                    if name == "." || name == ".." {
                        continue;
                    }
                    let n = Name {
                        // Slack is older than the copy that holds it.
                        seq: if linked { seq } else { seq.saturating_sub(1) },
                        parent: *dir,
                        name,
                    };
                    let list = names.entry(ino).or_default();
                    if !list.contains(&n) {
                        list.push(n);
                    }
                }
            }
        }
    }

    // Build the listing.
    let mut out = Vec::new();
    for f in found {
        let (name, path) = match name_at(&names, f.ino, f.seq) {
            Some(n) => (
                n.name.clone(),
                format!("{}/{}", folder_path(&names, n.parent, f.seq), n.name),
            ),
            None => {
                let n = format!("inode-{}", f.ino);
                (n.clone(), format!("/$Orphan/{n}"))
            }
        };
        let mut x = Entry::new(fs_name, path, name);
        x.deleted = f.deleted;
        x.modified = f.node.mtime();
        x.created = f.node.crtime();
        if f.node.mode() == S_IFDIR {
            x.is_dir = true;
            x.intact_percent = 100;
            x.chance = Chance::Excellent;
            out.push(x);
            continue;
        }
        x.size = f.node.size();
        if f.node.flags() & INLINE_FL != 0 {
            if x.size <= 60 {
                x.resident = Some(f.node.raw[40..100].to_vec());
                x.intact_percent = 100;
                x.chance = Chance::Excellent;
            } else {
                x.note = Some("stored inside the inode in a form that is not supported yet".into());
            }
        } else if x.size == 0 {
            x.intact_percent = 100;
            x.chance = Chance::Excellent;
        } else if let Some(runs) = fs.runs(&f.node) {
            let (mut total, mut free) = (0u64, 0u64);
            for r in runs.iter().filter(|r| !r.unwritten) {
                total += r.len;
                free += if f.deleted {
                    (r.phys..r.phys + r.len).filter(|&b| fs.is_free(b)).count() as u64
                } else {
                    r.len
                };
            }
            x.extents = to_extents(&runs, fs.bs, x.size);
            x.intact_percent = percent(free, total);
            x.chance = Chance::from_percent(x.intact_percent);
            if x.intact_percent < 100 {
                x.note = Some("some of its blocks are now used by other files".into());
            }
        } else {
            x.note = Some("its block list was erased; use a carving scan for this file".into());
        }
        if f.node.flags() & ENCRYPT_FL != 0 {
            x.note = Some("encrypted by the filesystem; the recovered data stays encrypted".into());
        }
        out.push(x);
    }
    Ok((label, out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rx_media::MemSource;

    #[test]
    fn damaged_inode_count_does_not_hang() {
        let mut d = vec![0u8; 65536];
        let sb = &mut d[1024..2048];
        sb[4..8].copy_from_slice(&64u32.to_le_bytes()); // blocks
        sb[20..24].copy_from_slice(&1u32.to_le_bytes()); // first block
        sb[32..36].copy_from_slice(&8192u32.to_le_bytes()); // blocks per group
        sb[40..44].copy_from_slice(&0xEA00_0400u32.to_le_bytes()); // inodes per group
        sb[56..58].copy_from_slice(&0xEF53u16.to_le_bytes());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let src = MemSource {
                name: "ext".into(),
                data: d,
            };
            let _ = tx.send(scan(&src, &Options::default(), &mut |_, _, _| {}).is_err());
        });
        assert_eq!(
            rx.recv_timeout(std::time::Duration::from_secs(10)),
            Ok(true)
        );
    }

    fn put(b: &mut [u8], o: usize, ino: u32, rec: u16, name: &str, ft: u8) {
        b[o..o + 4].copy_from_slice(&ino.to_le_bytes());
        b[o + 4..o + 6].copy_from_slice(&rec.to_le_bytes());
        b[o + 6] = name.len() as u8;
        b[o + 7] = ft;
        b[o + 8..o + 8 + name.len()].copy_from_slice(name.as_bytes());
    }

    #[test]
    fn deleted_names_found_in_slack() {
        let mut b = vec![0u8; 1024];
        put(&mut b, 0, 2, 12, ".", 2);
        put(&mut b, 12, 2, 12, "..", 2);
        put(&mut b, 24, 12, 1000, "kept.txt", 1); // swallowed the next entry
        put(&mut b, 40, 13, 984, "gone.txt", 1);
        let v = parse_dir_block(&b, 100);
        assert!(v.contains(&(12, "kept.txt".into(), true)));
        assert!(v.contains(&(13, "gone.txt".into(), false)));
        assert_eq!(v.len(), 4);
    }

    #[test]
    fn descriptor_tags_v3() {
        let mut b = vec![0u8; 1024];
        b[12..16].copy_from_slice(&77u32.to_be_bytes());
        b[16..20].copy_from_slice(&1u32.to_be_bytes()); // escaped, UUID follows
        let o = 12 + 16 + 16;
        b[o..o + 4].copy_from_slice(&88u32.to_be_bytes());
        b[o + 4..o + 8].copy_from_slice(&(2u32 | 8).to_be_bytes()); // same UUID, last
        assert_eq!(parse_descriptor(&b, 2 | 16), vec![(77, true), (88, false)]);
    }

    #[test]
    fn holes_and_tail_are_sparse() {
        let r = [Run {
            logical: 1,
            len: 2,
            phys: 50,
            unwritten: false,
        }];
        let e = to_extents(&r, 1024, 5000);
        assert_eq!(e.len(), 3);
        assert!(e[0].sparse && e[0].len == 1024);
        assert!(!e[1].sparse && e[1].offset == 50 * 1024);
        assert!(e[2].sparse && e[2].len == 5000 - 3072);
    }
}
