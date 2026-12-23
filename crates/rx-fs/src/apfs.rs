//! APFS: deleted-file recovery from superseded metadata.
//!
//! APFS is copy-on-write: changing the filesystem tree writes new nodes and
//! frees the old ones, which stay on disk until their space is reused. This
//! engine reads the current tree to learn what exists, then searches the
//! container for older tree nodes (each carries a type and a checksum, so
//! they are recognised reliably) and lists files found only in those.
//!
//! FileVault-encrypted volumes can't be read. On SSDs, TRIM may already have
//! erased the freed blocks, in which case nothing is left to find.

use crate::undelete::{percent, Chance, Entry, Extent, Options, Progress};
use crate::{le16, le32, le64};
use anyhow::{bail, Result};
use rx_media::BlockSource;
use std::collections::{BTreeMap, HashMap, HashSet};

const OBJ_BTREE: u32 = 2;
const OBJ_BTREE_NODE: u32 = 3;
const OBJ_FSTREE: u32 = 0xE;
const OBJ_CHECKPOINT_MAP: u32 = 0xC;
const ID_MASK: u64 = 0x0FFF_FFFF_FFFF_FFFF;
const LEN_MASK: u64 = 0x00FF_FFFF_FFFF_FFFF;
const ROOT_DIR: u64 = 2;
const PRIVATE_DIR: u64 = 3;
const UF_COMPRESSED: u32 = 0x20;
/// Group for old nodes that no current volume claims.
const UNCLAIMED: usize = usize::MAX;

pub fn detect(src: &dyn BlockSource) -> bool {
    src.read_full(0, 4096)
        .is_ok_and(|b| b[32..36] == *b"NXSB" && matches!(le32(&b, 36), 4096..=65536))
}

/// Fletcher-64 as used by APFS object headers.
pub fn checksum_ok(b: &[u8]) -> bool {
    const M: u64 = 0xFFFF_FFFF;
    let (mut s1, mut s2) = (0u64, 0u64);
    for w in b[8..].as_chunks::<4>().0 {
        s1 = (s1 + u32::from_le_bytes(*w) as u64) % M;
        s2 = (s2 + s1) % M;
    }
    let c1 = M - (s1 + s2) % M;
    let c2 = M - (s1 + c1) % M;
    le64(b, 0) == c2 << 32 | c1
}

fn oid(b: &[u8]) -> u64 {
    le64(b, 8)
}
fn xid(b: &[u8]) -> u64 {
    le64(b, 16)
}
fn otype(b: &[u8]) -> u32 {
    le32(b, 24) & 0xFFFF
}
fn is_fs_node(b: &[u8]) -> bool {
    matches!(otype(b), OBJ_BTREE | OBJ_BTREE_NODE) && le32(b, 28) == OBJ_FSTREE
}

struct Container<'a> {
    src: &'a dyn BlockSource,
    bs: u64,
    blocks: u64,
}

impl Container<'_> {
    fn raw(&self, n: u64) -> Option<Vec<u8>> {
        if n >= self.blocks {
            return None;
        }
        self.src.read_full(n * self.bs, self.bs as usize).ok()
    }
    fn block(&self, n: u64) -> Option<Vec<u8>> {
        self.raw(n).filter(|b| checksum_ok(b))
    }
}

/// Key and value slices of every record in a B-tree node. Damaged or
/// out-of-range records are skipped.
fn records(b: &[u8]) -> Vec<(&[u8], &[u8])> {
    let flags = le16(b, 32);
    let level = le16(b, 34);
    let n = le32(b, 36) as usize;
    let toc = 56 + le16(b, 40) as usize;
    let keys = toc + le16(b, 42) as usize;
    let vals = b.len() - if flags & 1 != 0 { 40 } else { 0 };
    let fixed = flags & 4 != 0;
    let step = if fixed { 4 } else { 8 };
    let mut v = Vec::new();
    for i in 0..n {
        let t = toc + i * step;
        if t + step > b.len() {
            break;
        }
        let (ko, kl, vo, vl) = if fixed {
            // Fixed-size trees read here are object maps: 16-byte keys.
            let vl = if level > 0 { 8 } else { 16 };
            (le16(b, t) as usize, 16, le16(b, t + 2) as usize, vl)
        } else {
            (
                le16(b, t) as usize,
                le16(b, t + 2) as usize,
                le16(b, t + 4) as usize,
                le16(b, t + 6) as usize,
            )
        };
        let k = b.get(keys + ko..keys + ko + kl);
        let d = vals
            .checked_sub(vo)
            .and_then(|s| b.get(s..(s + vl).min(b.len())));
        if let (Some(k), Some(d)) = (k, d) {
            if k.len() >= 8 && d.len() == vl {
                v.push((k, d));
            }
        }
    }
    v
}

fn is_leaf(b: &[u8]) -> bool {
    le16(b, 32) & 2 != 0 && le16(b, 34) == 0
}

/// Load an object map: virtual object → physical block, newest version.
fn load_omap(c: &Container, omap: u64) -> Option<HashMap<u64, u64>> {
    let o = c.block(omap)?;
    let mut best: HashMap<u64, (u64, u64)> = HashMap::new();
    let mut seen = HashSet::new();
    let mut work = vec![le64(&o, 48)];
    while let Some(p) = work.pop() {
        if !seen.insert(p) {
            continue;
        }
        let Some(b) = c.block(p) else { continue };
        for (k, v) in records(&b) {
            if is_leaf(&b) {
                let (id, x) = (le64(k, 0), le64(k, 8));
                if le32(v, 0) & 1 != 0 {
                    continue; // deleted mapping
                }
                let e = best.entry(id).or_insert((x, le64(v, 8)));
                if x >= e.0 {
                    *e = (x, le64(v, 8));
                }
            } else if v.len() >= 8 {
                work.push(le64(v, 0));
            }
        }
    }
    Some(best.into_iter().map(|(k, v)| (k, v.1)).collect())
}

#[derive(Clone, Debug)]
struct Inode {
    id: u64,
    parent: u64,
    private_id: u64,
    created: u64,
    modified: u64,
    links: i32,
    mode: u16,
    bsd_flags: u32,
    name: String,
    size: u64,
}

fn parse_inode(k: &[u8], v: &[u8]) -> Option<Inode> {
    if v.len() < 92 {
        return None;
    }
    let mut n = Inode {
        id: le64(k, 0) & ID_MASK,
        parent: le64(v, 0),
        private_id: le64(v, 8),
        created: le64(v, 16),
        modified: le64(v, 24),
        links: le32(v, 56) as i32,
        mode: le16(v, 80) & 0xF000,
        bsd_flags: le32(v, 68),
        name: String::new(),
        size: 0,
    };
    if v.len() >= 96 {
        let count = le16(v, 92) as usize;
        let mut data = 96 + count * 4;
        for i in 0..count {
            let f = v.get(96 + i * 4..100 + i * 4)?;
            let len = le16(f, 2) as usize;
            let d = v.get(data..data + len)?;
            match f[0] {
                4 => {
                    let end = d.iter().position(|&c| c == 0).unwrap_or(d.len());
                    n.name = String::from_utf8_lossy(&d[..end]).replace('/', ":");
                }
                8 if len >= 8 => n.size = le64(d, 0),
                _ => {}
            }
            data += len.next_multiple_of(8);
        }
    }
    Some(n)
}

/// One version of a piece of a file.
#[derive(Clone, Copy, Debug)]
struct Piece {
    xid: u64,
    logical: u64,
    len: u64,
    phys: u64,
}

#[derive(Default)]
struct Records {
    /// (group, inode) → versions
    inodes: HashMap<(usize, u64), Vec<(u64, Inode)>>,
    /// (group, data stream) → pieces
    pieces: HashMap<(usize, u64), Vec<Piece>>,
}

impl Records {
    fn add(&mut self, b: &[u8], group: usize, want: impl Fn(&Inode) -> bool) {
        let x = xid(b);
        for (k, v) in records(b) {
            let h = le64(k, 0);
            match h >> 60 {
                3 => {
                    if let Some(i) = parse_inode(k, v).filter(&want) {
                        self.inodes.entry((group, i.id)).or_default().push((x, i));
                    }
                }
                8 if k.len() >= 16 && v.len() >= 16 => {
                    let p = Piece {
                        xid: x,
                        logical: le64(k, 8),
                        len: le64(v, 0) & LEN_MASK,
                        phys: le64(v, 8),
                    };
                    let list = self.pieces.entry((group, h & ID_MASK)).or_default();
                    // Copies of an unchanged extent differ only in version.
                    match list
                        .iter_mut()
                        .find(|q| (q.logical, q.len, q.phys) == (p.logical, p.len, p.phys))
                    {
                        Some(q) => q.xid = q.xid.max(x),
                        None => list.push(p),
                    }
                }
                _ => {}
            }
        }
    }
}

/// Assemble a file from extent versions, newest first; older versions only
/// fill gaps. Returns sorted pieces and the bytes covered.
fn assemble(pieces: &[Piece], size: u64) -> (Vec<Piece>, u64) {
    let mut v: Vec<Piece> = pieces
        .iter()
        .filter(|p| p.logical.checked_add(p.len).is_some())
        .copied()
        .collect();
    v.sort_by_key(|p| (std::cmp::Reverse(p.xid), p.logical));
    let mut out: Vec<Piece> = Vec::new();
    for p in v {
        let overlaps = out
            .iter()
            .any(|q| p.logical < q.logical + q.len && q.logical < p.logical + p.len);
        if p.len > 0 && p.logical < size && !overlaps {
            out.push(p);
        }
    }
    out.sort_by_key(|p| p.logical);
    let covered = out
        .iter()
        .map(|p| (p.logical + p.len).min(size) - p.logical)
        .sum();
    (out, covered)
}

struct Volume {
    name: String,
    encrypted: bool,
    snapshots: u64,
    root_oid: u64,
    omap: HashMap<u64, u64>,
}

/// Ranges in a space manager free queue: a B-tree of ephemeral nodes keyed by
/// (transaction, block) whose value is a length, left out when it is 1.
fn free_queue(c: &Container, eph: &HashMap<u64, (u64, usize)>, root: u64) -> BTreeMap<u64, u64> {
    let mut out = BTreeMap::new();
    let mut seen = HashSet::new();
    let mut work = vec![root];
    while let Some(o) = work.pop() {
        let Some(&(at, _)) = eph.get(&o).filter(|_| seen.insert(o)) else {
            continue;
        };
        let Some(b) = c.block(at) else { continue };
        let toc = 56 + le16(&b, 40) as usize;
        let keys = toc + le16(&b, 42) as usize;
        let vals = b.len() - if le16(&b, 32) & 1 != 0 { 40 } else { 0 };
        for i in 0..le32(&b, 36) as usize {
            let Some(t) = b.get(toc + i * 4..toc + i * 4 + 4) else {
                break;
            };
            let (ko, vo) = (le16(t, 0) as usize, le16(t, 2) as usize);
            let Some(k) = b.get(keys + ko..keys + ko + 16) else {
                continue;
            };
            let v = vals
                .checked_sub(vo)
                .and_then(|s| b.get(s..s + 8))
                .map(|v| le64(v, 0));
            if !is_leaf(&b) {
                work.extend(v);
            } else if vo == 0xFFFF {
                out.insert(le64(k, 8), 1);
            } else if let Some(n) = v {
                out.insert(le64(k, 8), n);
            }
        }
    }
    out
}

/// The space manager's allocation bitmaps, read on demand.
struct Space {
    per_chunk: u64,
    /// Bitmap block of each chunk; 0 means the whole chunk is free.
    chunks: Vec<u64>,
    cache: HashMap<u64, Option<Vec<u8>>>,
    /// Freed ranges (start → length) still queued, so not yet in the bitmaps.
    queued: BTreeMap<u64, u64>,
}

impl Space {
    fn load(c: &Container, nx: &[u8]) -> Option<Space> {
        let base = le64(nx, 112);
        let count = (le32(nx, 104) & 0x7FFF_FFFF).min(65536) as u64;
        let (want, now) = (le64(nx, 152), xid(nx));
        // Ephemeral objects: id → (block, size), from this checkpoint's map.
        let mut eph: HashMap<u64, (u64, usize)> = HashMap::new();
        for b in (base..base.saturating_add(count)).filter_map(|n| c.block(n)) {
            if otype(&b) != OBJ_CHECKPOINT_MAP || xid(&b) != now {
                continue;
            }
            for m in b[40..]
                .as_chunks::<40>()
                .0
                .iter()
                .take(le32(&b, 36) as usize)
            {
                eph.insert(le64(m, 24), (le64(m, 32), le32(m, 8) as usize));
            }
        }
        let &(paddr, size) = eph.get(&want)?;
        if size > 64 << 20 || paddr >= c.blocks {
            return None;
        }
        let sm = c
            .src
            .read_full(paddr * c.bs, size.max(c.bs as usize))
            .ok()?;
        let per_chunk = le32(&sm, 36) as u64;
        let (cibs, cabs) = (le32(&sm, 64) as usize, le32(&sm, 68) as usize);
        if per_chunk == 0 {
            return None;
        }
        // Damaged lists may repeat; there is no use for more than this.
        let most = (c.blocks / per_chunk) as usize + 1;
        let list = le32(&sm, 80) as usize;
        let n = if cabs > 0 { cabs } else { cibs };
        let addrs = sm.get(list..list + n * 8)?;
        let mut cib_list: Vec<u64> = addrs
            .as_chunks::<8>()
            .0
            .iter()
            .map(|a| le64(a, 0))
            .collect();
        if cabs > 0 {
            cib_list = cib_list
                .iter()
                .take(most)
                .filter_map(|&a| c.block(a))
                .flat_map(|b| {
                    let n = le32(&b, 36) as usize;
                    b[40..]
                        .as_chunks::<8>()
                        .0
                        .iter()
                        .take(n)
                        .map(|a| le64(a, 0))
                        .collect::<Vec<_>>()
                })
                .take(most)
                .collect();
        }
        let mut chunks = Vec::new();
        for a in cib_list {
            if chunks.len() >= most {
                break;
            }
            let b = c.block(a)?;
            for i in b[40..]
                .as_chunks::<32>()
                .0
                .iter()
                .take(le32(&b, 36) as usize)
            {
                chunks.push(le64(i, 24));
            }
        }
        Some(Space {
            per_chunk,
            chunks,
            cache: HashMap::new(),
            // Queue 1 of 3 holds the main device's freed blocks.
            queued: free_queue(c, &eph, le64(&sm, 248)),
        })
    }

    fn is_free(&mut self, c: &Container, block: u64) -> bool {
        if let Some((s, n)) = self.queued.range(..=block).next_back() {
            if block - s < *n {
                return true;
            }
        }
        let chunk = block / self.per_chunk;
        let bit = (block % self.per_chunk) as usize;
        match self.chunks.get(chunk as usize) {
            None => false,
            Some(0) => true,
            Some(&at) => self
                .cache
                .entry(at)
                .or_insert_with(|| c.raw(at)) // bitmaps carry no header
                .as_ref()
                .and_then(|m| m.get(bit / 8))
                .is_some_and(|x| x & (1 << (bit % 8)) == 0),
        }
    }
}

pub fn scan(
    src: &dyn BlockSource,
    opts: &Options,
    progress: Progress,
) -> Result<(String, Vec<Entry>)> {
    let first = src.read_full(0, 4096)?;
    let bs = le32(&first, 36) as u64;
    if first[32..36] != *b"NXSB" || !(4096..=65536).contains(&bs) || !bs.is_power_of_two() {
        bail!("not an APFS container");
    }
    let c = Container {
        src,
        bs,
        blocks: le64(&first, 40).min(src.size() / bs),
    };
    // Block 0 can lag behind: take the newest checkpoint.
    let mut nx = src.read_full(0, bs as usize)?;
    let desc = (le32(&nx, 104) & 0x7FFF_FFFF).min(65536) as u64;
    let base = le64(&nx, 112);
    for b in (base..base.saturating_add(desc)).filter_map(|n| c.block(n)) {
        if b[32..36] == *b"NXSB" && xid(&b) > xid(&nx) {
            nx = b;
        }
    }
    let Some(omap) = load_omap(&c, le64(&nx, 160)) else {
        bail!("the APFS container's object map is damaged; use a carving scan");
    };
    let mut vols: Vec<Volume> = Vec::new();
    for i in 0..(le32(&nx, 180) as usize).min(100) {
        let id = le64(&nx, 184 + i * 8);
        let Some(b) = omap.get(&id).and_then(|&p| c.block(p)) else {
            continue;
        };
        if b[32..36] != *b"APSB" {
            continue;
        }
        let name = &b[704..960];
        let end = name.iter().position(|&x| x == 0).unwrap_or(256);
        vols.push(Volume {
            name: String::from_utf8_lossy(&name[..end]).into_owned(),
            encrypted: le64(&b, 264) & 1 == 0,
            snapshots: le64(&b, 216),
            root_oid: le64(&b, 136),
            omap: load_omap(&c, le64(&b, 128)).unwrap_or_default(),
        });
    }
    if vols.is_empty() {
        bail!("no readable APFS volume in this container");
    }
    if vols.iter().all(|v| v.encrypted) {
        bail!("this APFS volume is encrypted (FileVault), so its file list can't be read");
    }
    let label = vols
        .iter()
        .map(|v| v.name.as_str())
        .collect::<Vec<_>>()
        .join(", ");

    // ---- what exists now
    let mut live = Records::default();
    let mut live_nodes: HashSet<u64> = HashSet::new();
    for (g, v) in vols.iter().enumerate().filter(|(_, v)| !v.encrypted) {
        let mut work = vec![v.root_oid];
        let mut seen = HashSet::new();
        while let Some(o) = work.pop() {
            if opts.cancelled() {
                break;
            }
            let Some(&p) = v.omap.get(&o).filter(|_| seen.insert(o)) else {
                continue;
            };
            let Some(b) = c.block(p) else { continue };
            live_nodes.insert(p);
            if live_nodes.len().is_multiple_of(256) {
                progress("apfs files", live_nodes.len() as u64, v.omap.len() as u64);
            }
            if is_leaf(&b) {
                live.add(&b, g, |_| true);
            } else {
                work.extend(
                    records(&b)
                        .iter()
                        .filter(|r| r.1.len() >= 8)
                        .map(|r| le64(r.1, 0)),
                );
            }
        }
    }
    if live.inodes.is_empty() {
        bail!("the APFS file tree can't be read; use a carving scan");
    }
    // (inode, creation time) identifies a file even across volumes.
    let live_ids: HashSet<(u64, u64)> = live
        .inodes
        .values()
        .flatten()
        .map(|(_, i)| (i.id, i.created))
        .collect();

    // ---- superseded nodes anywhere in the container
    let mut old = Records::default();
    let per = ((4u64 << 20) / bs).max(1);
    let mut n = 0;
    while n < c.blocks && !opts.cancelled() {
        progress("apfs old records", n, c.blocks);
        let count = per.min(c.blocks - n);
        // A bad sector costs one block, not the whole chunk.
        let chunk = src.read_full(n * bs, (count * bs) as usize).ok();
        for i in 0..count {
            let single;
            let b: &[u8] = match &chunk {
                Some(d) => &d[(i * bs) as usize..((i + 1) * bs) as usize],
                None => match c.raw(n + i) {
                    Some(r) => {
                        single = r;
                        &single
                    }
                    None => continue,
                },
            };
            if !is_fs_node(b) || !is_leaf(b) || live_nodes.contains(&(n + i)) || !checksum_ok(b) {
                continue;
            }
            let group = if vols.len() == 1 {
                0
            } else {
                vols.iter()
                    .position(|v| v.omap.contains_key(&oid(b)))
                    .unwrap_or(UNCLAIMED)
            };
            old.add(b, group, |i| !live_ids.contains(&(i.id, i.created)));
        }
        n += count;
    }

    // ---- listing
    let mut space = Space::load(&c, &nx);
    let mut found: Vec<(usize, Inode, bool)> = Vec::new();
    for ((g, _), versions) in &old.inodes {
        let mut by_file: HashMap<u64, (u64, &Inode)> = HashMap::new();
        for (x, i) in versions {
            // Unlinked files are parked in a private folder while their space
            // is released; use the version from before that.
            if i.parent == PRIVATE_DIR || i.links <= 0 && i.mode != 0x4000 || i.name.is_empty() {
                continue;
            }
            let e = by_file.entry(i.created).or_insert((*x, i));
            if *x > e.0 {
                *e = (*x, i);
            }
        }
        found.extend(by_file.into_values().map(|(_, i)| (*g, i.clone(), true)));
    }
    if opts.include_live {
        for ((g, _), v) in &live.inodes {
            found.extend(v.last().map(|(_, i)| (*g, i.clone(), false)));
        }
    }
    found.retain(|(_, i, _)| {
        i.id > 15 && i.parent != PRIVATE_DIR && matches!(i.mode, 0x4000 | 0x8000)
    });
    found.sort_by_key(|(g, i, _)| (*g, i.id, i.created));

    let folder = |g: usize, id: u64| -> Option<&Inode> {
        let newest = |r: &'_ [(u64, Inode)]| {
            r.iter()
                .rposition(|(_, i)| i.mode == 0x4000 && i.parent != PRIVATE_DIR)
        };
        [&live, &old]
            .into_iter()
            .flat_map(|r| [r.inodes.get(&(g, id)), r.inodes.get(&(UNCLAIMED, id))])
            .flatten()
            .find_map(|v| newest(v).map(|p| &v[p].1))
    };
    let mut out = Vec::new();
    for (g, i, deleted) in found {
        let mut parts = vec![i.name.clone()];
        let (mut p, mut seen) = (i.parent, HashSet::new());
        while p != ROOT_DIR {
            match folder(g, p).filter(|_| seen.insert(p)) {
                Some(d) => {
                    parts.push(d.name.clone());
                    p = d.parent;
                }
                None => {
                    parts.push("$Orphan".into());
                    break;
                }
            }
        }
        if let Some(v) = vols.get(g).filter(|_| vols.len() > 1) {
            parts.push(v.name.clone());
        }
        let path: String = parts.iter().rev().map(|s| format!("/{s}")).collect();
        let mut x = Entry::new("APFS", path, i.name.clone());
        let time = |ns: u64| (ns != 0).then_some((ns / 1_000_000_000) as i64);
        x.deleted = deleted;
        x.is_dir = i.mode == 0x4000;
        x.created = time(i.created);
        x.modified = time(i.modified);
        x.size = i.size;
        let compressed = i.bsd_flags & UF_COMPRESSED != 0;
        if x.is_dir || (x.size == 0 && !compressed) {
            x.intact_percent = 100;
            x.chance = Chance::Excellent;
            out.push(x);
            continue;
        }
        if compressed {
            x.note = Some("stored with macOS file compression, which is not supported yet".into());
            out.push(x);
            continue;
        }
        let mut pieces: Vec<Piece> = Vec::new();
        for r in [&old, &live] {
            for grp in [g, UNCLAIMED] {
                pieces.extend(r.pieces.get(&(grp, i.private_id)).into_iter().flatten());
            }
        }
        pieces.retain(|p| p.phys < c.blocks && p.phys + p.len.div_ceil(bs) <= c.blocks);
        let (list, covered) = assemble(&pieces, x.size);
        if list.is_empty() {
            x.note = Some("its block list is gone; use a carving scan for this file".into());
            out.push(x);
            continue;
        }
        let (mut total, mut free, mut pos) = (0u64, 0u64, 0u64);
        for p in &list {
            if p.logical > pos {
                x.extents.push(Extent {
                    offset: 0,
                    len: p.logical - pos,
                    sparse: true,
                });
            }
            x.extents.push(Extent {
                offset: p.phys * bs,
                len: p.len,
                sparse: p.phys == 0,
            });
            pos = p.logical + p.len;
            if p.phys != 0 {
                let blocks = p.len.div_ceil(bs);
                total += blocks;
                free += match &mut space {
                    Some(s) if deleted => (p.phys..p.phys + blocks)
                        .filter(|&b| s.is_free(&c, b))
                        .count() as u64,
                    _ => blocks,
                };
            }
        }
        if pos < x.size {
            x.extents.push(Extent {
                offset: 0,
                len: x.size - pos,
                sparse: true,
            });
        }
        x.intact_percent = percent(free, total);
        x.chance = if deleted && space.is_none() {
            Chance::Unknown
        } else {
            Chance::from_percent(x.intact_percent)
        };
        if covered < x.size {
            x.note = Some("part of its block list is missing; gaps are filled with zeros".into());
            x.chance = Chance::Partial;
        } else if x.intact_percent < 100 {
            let snap = vols.iter().any(|v| v.snapshots > 0);
            x.note = Some(if snap {
                "some of its blocks are in use, by other files or by a snapshot that still holds it"
                    .into()
            } else {
                "some of its blocks are now used by other files".into()
            });
        }
        out.push(x);
    }
    Ok((label, out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn impossible_places_are_skipped() {
        let p = Piece {
            xid: 1,
            logical: u64::MAX - 10,
            len: 4096,
            phys: 1,
        };
        assert_eq!(assemble(&[p], 8000).1, 0);
        // A list of checkpoints that would run past the last number.
        let src = rx_media::MemSource {
            name: "m".into(),
            data: vec![0; 8192],
        };
        let c = Container {
            src: &src,
            bs: 4096,
            blocks: 2,
        };
        let mut nx = vec![0u8; 4096];
        nx[104..108].copy_from_slice(&5u32.to_le_bytes());
        nx[112..120].fill(0xFF);
        assert!(Space::load(&c, &nx).is_none());
    }

    #[test]
    fn fletcher_accepts_sealed_block_only() {
        const M: u64 = 0xFFFF_FFFF;
        let mut b: Vec<u8> = (0..4096u32).map(|i| (i * 31 % 251) as u8).collect();
        let (mut s1, mut s2) = (0u64, 0u64);
        for w in b[8..].as_chunks::<4>().0 {
            s1 = (s1 + u32::from_le_bytes(*w) as u64) % M;
            s2 = (s2 + s1) % M;
        }
        let c1 = M - (s1 + s2) % M;
        let c2 = M - (s1 + c1) % M;
        b[0..8].copy_from_slice(&(c2 << 32 | c1).to_le_bytes());
        assert!(checksum_ok(&b));
        b[100] ^= 1;
        assert!(!checksum_ok(&b));
    }

    #[test]
    fn newest_extent_wins_and_old_ones_fill_gaps() {
        let p = |xid, logical, phys| Piece {
            xid,
            logical,
            len: 4096,
            phys,
        };
        let (v, covered) = assemble(&[p(1, 0, 10), p(1, 4096, 11), p(2, 0, 20)], 8000);
        assert_eq!(v.iter().map(|p| p.phys).collect::<Vec<_>>(), vec![20, 11]);
        assert_eq!(covered, 8000);
    }

    #[test]
    fn inode_name_and_size_from_xfields() {
        let mut v = vec![0u8; 96];
        v[0..8].copy_from_slice(&2u64.to_le_bytes());
        v[56] = 1;
        v[80..82].copy_from_slice(&0x81A4u16.to_le_bytes());
        v[92] = 2;
        v.extend([4, 2, 6, 0, 8, 0, 40, 0]);
        v.extend(b"a.txt\0\0\0");
        let mut d = vec![0u8; 40];
        d[0..8].copy_from_slice(&12345u64.to_le_bytes());
        v.extend(d);
        let i = parse_inode(&(20u64 | 3 << 60).to_le_bytes(), &v).unwrap();
        assert_eq!(
            (i.id, i.name.as_str(), i.size, i.mode),
            (20, "a.txt", 12345, 0x8000)
        );
    }
}
