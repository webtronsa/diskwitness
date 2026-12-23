//! HFS+ / HFSX: deleted-file recovery from old copies of the catalog.
//!
//! The catalog B-tree holds one record per file with its name, parent folder,
//! dates and the location of its data. Deleting a file removes the record, but
//! earlier copies of catalog nodes stay in the journal, in freed nodes and in
//! the slack of live nodes until something overwrites them. Records found
//! there whose file ID is no longer in the live catalog are deleted files.

use crate::decmpfs::{Stored, ATTRIBUTE};
use crate::undelete::{percent, Chance, Entry, Extent, Options, Progress};
use anyhow::{bail, Result};
use rx_media::BlockSource;
use std::collections::{BTreeMap, HashMap, HashSet};

const MAC_EPOCH: i64 = 2_082_844_800;
const ROOT: u32 = 2;
const MAX_NODE: usize = 65536;

fn be16(b: &[u8], o: usize) -> u16 {
    u16::from_be_bytes([b[o], b[o + 1]])
}
fn be32(b: &[u8], o: usize) -> u32 {
    u32::from_be_bytes(b[o..o + 4].try_into().unwrap())
}
fn be64(b: &[u8], o: usize) -> u64 {
    u64::from_be_bytes(b[o..o + 8].try_into().unwrap())
}

pub fn detect(src: &dyn BlockSource) -> bool {
    src.read_full(1024, 512).is_ok_and(|h| {
        (h[0..4] == *b"H+\0\x04" || h[0..4] == *b"HX\0\x05")
            && (512..=1 << 20).contains(&be32(&h, 40))
            && be32(&h, 40).is_power_of_two()
    })
}

/// (start block, block count)
type Run = (u32, u32);

#[derive(Clone, Debug, Default)]
struct Fork {
    size: u64,
    blocks: u32,
    runs: Vec<Run>,
}

fn runs8(b: &[u8]) -> Vec<Run> {
    (0..8)
        .map(|i| (be32(b, i * 8), be32(b, i * 8 + 4)))
        .take_while(|r| r.1 != 0)
        .collect()
}

fn fork(b: &[u8]) -> Fork {
    Fork {
        size: be64(b, 0),
        blocks: be32(b, 12),
        runs: runs8(&b[16..80]),
    }
}

#[derive(Clone, Debug)]
struct Item {
    id: u32,
    parent: u32,
    name: String,
    is_dir: bool,
    created: u32,
    modified: u32,
    compressed: bool,
    data: Fork,
    /// The resource fork, which holds the data of compressed files.
    resource: Fork,
}

impl Item {
    fn has_blocks(&self) -> bool {
        self.data.blocks > 0 || self.compressed && self.resource.blocks > 0
    }
}

struct Vol<'a> {
    src: &'a dyn BlockSource,
    bs: u64,
    total: u32,
}

impl Vol<'_> {
    fn fork_ok(&self, f: &Fork) -> bool {
        let sum: u64 = f.runs.iter().map(|r| r.1 as u64).sum();
        f.runs
            .iter()
            .all(|r| r.0 as u64 + r.1 as u64 <= self.total as u64)
            && sum <= f.blocks as u64
            && f.blocks <= self.total
            && f.size <= f.blocks as u64 * self.bs
            && (f.size == 0 || !f.runs.is_empty())
    }

    /// Read part of a special file through its runs.
    fn read_fork(&self, runs: &[Run], off: u64, len: usize) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        let mut base = 0u64;
        for &(s, n) in runs {
            let rl = n as u64 * self.bs;
            while out.len() < len && off + (out.len() as u64) < base + rl {
                let pos = off + out.len() as u64;
                if pos < base {
                    return None;
                }
                let take = (base + rl - pos).min((len - out.len()) as u64) as usize;
                out.extend(
                    self.src
                        .read_full(s as u64 * self.bs + (pos - base), take)
                        .ok()?,
                );
            }
            base += rl;
        }
        (out.len() == len).then_some(out)
    }

    /// Parse a catalog leaf record at `o`. Strict, because it is also used to
    /// search slack space. Returns the item and the record's length.
    fn record(&self, b: &[u8], o: usize) -> Option<(Item, usize)> {
        if o + 8 > b.len() {
            return None;
        }
        let klen = be16(b, o) as usize;
        let nlen = be16(b, o + 6) as usize;
        if nlen == 0 || nlen > 255 || klen != 6 + nlen * 2 {
            return None;
        }
        let d = o + 2 + klen;
        if d + 88 > b.len() {
            return None;
        }
        let parent = be32(b, o + 2);
        let kind = be16(b, d);
        let len = match kind {
            1 => 88,
            2 => 248,
            _ => return None,
        };
        if d + len > b.len() {
            return None;
        }
        let id = be32(b, d + 8);
        if id < 16 && id != ROOT || parent == 0 || parent == id {
            return None;
        }
        let units: Vec<u16> = (0..nlen).map(|i| be16(b, o + 8 + i * 2)).collect();
        // Finder's "/" is stored as ":"; private folders start with NULs.
        let name: String = String::from_utf16_lossy(&units)
            .chars()
            .filter(|c| *c != '\0')
            .map(|c| if c == '/' { ':' } else { c })
            .collect();
        let (data, mut resource) = if kind == 2 {
            (fork(&b[d + 88..d + 168]), fork(&b[d + 168..d + 248]))
        } else {
            Default::default()
        };
        if !self.fork_ok(&resource) {
            resource = Fork::default();
        }
        if name.is_empty() || (kind == 2 && !self.fork_ok(&data)) {
            return None;
        }
        Some((
            Item {
                id,
                parent,
                name,
                is_dir: kind == 1,
                created: be32(b, d + 12),
                modified: be32(b, d + 16),
                compressed: b[d + 41] & 0x20 != 0,
                data,
                resource,
            },
            2 + klen + len,
        ))
    }
}

/// Record offsets of a B-tree leaf node, or `None` if `b` isn't one.
fn leaf_offsets(b: &[u8]) -> Option<Vec<usize>> {
    if b[8] != 0xFF || b[9] != 1 || be16(b, 12) != 0 {
        return None;
    }
    let n = be16(b, 10) as usize;
    if n == 0 || 14 + (n + 1) * 2 > b.len() {
        return None;
    }
    // n records plus the start of free space, stored backwards from the end.
    let v: Vec<usize> = (0..=n)
        .map(|i| be16(b, b.len() - 2 * (i + 1)) as usize)
        .collect();
    let limit = b.len() - 2 * (n + 1);
    (v[0] == 14 && v.windows(2).all(|w| w[0] < w[1]) && v[n] <= limit).then_some(v)
}

struct Tree {
    node: usize,
    nodes: u64,
    first_leaf: u32,
}

fn tree(vol: &Vol, f: &Fork) -> Option<Tree> {
    let h = vol.read_fork(&f.runs, 0, 512)?;
    let node = be16(&h, 32) as usize;
    if h[8] != 1 || !(512..=MAX_NODE).contains(&node) || !node.is_power_of_two() {
        return None;
    }
    // A damaged size may claim far more nodes than there is room for.
    let room: u64 = f.runs.iter().map(|r| r.1 as u64 * vol.bs).sum();
    Some(Tree {
        node,
        nodes: f.size.min(room).min(vol.src.size()) / node as u64,
        first_leaf: be32(&h, 24),
    })
}

const DATA: u8 = 0;
const RESOURCE: u8 = 0xFF;

/// (Fork, file ID) → start block → extents, for forks with more than eight
/// extents.
type Overflow = HashMap<(u8, u32), BTreeMap<u32, Vec<Run>>>;

fn overflow_records(b: &[u8], offs: &[usize], total: u32, out: &mut Overflow) {
    for w in offs.windows(2) {
        let (o, end) = (w[0], w[1]);
        if end - o < 76 || be16(b, o) != 10 || !matches!(b[o + 2], DATA | RESOURCE) {
            continue;
        }
        let runs = runs8(&b[o + 12..o + 76]);
        if runs.iter().all(|r| r.0 as u64 + r.1 as u64 <= total as u64) {
            out.entry((b[o + 2], be32(b, o + 4)))
                .or_default()
                .entry(be32(b, o + 8))
                .or_insert(runs);
        }
    }
}

/// The attribute that describes a compressed file, if there is one at `o`:
/// (file ID, attribute).
fn attribute(b: &[u8], o: usize) -> Option<(u32, Stored)> {
    let n = ATTRIBUTE.len();
    let h = b.get(o..o + 30 + n * 2)?;
    let named = || {
        let name = h[14..].as_chunks::<2>().0;
        name.iter()
            .zip(ATTRIBUTE.bytes())
            .all(|(u, c)| *u == [0, c])
    };
    let d = 14 + n * 2;
    // Key length, name length, name, then "the data is right here".
    if be16(h, 0) as usize != d - 2 || be16(h, 12) as usize != n || !named() || be32(h, d) != 0x10 {
        return None;
    }
    let start = o + d + 16;
    let data = b.get(start..start.checked_add(be32(h, d + 12) as usize)?)?;
    Some((be32(h, 4), Stored::parse(data)?))
}

/// Attributes of compressed files anywhere in `b`, current or left over. One
/// that can be unpacked is preferred.
fn attributes(b: &[u8], out: &mut HashMap<u32, Stored>) {
    for o in (14..b.len()).step_by(2) {
        if let Some((id, s)) = attribute(b, o) {
            if out.get(&id).is_none_or(|have| !have.sound() && s.sound()) {
                out.insert(id, s);
            }
        }
    }
}

/// Is `a` a better record for a deleted file than `b`? Deleting truncates the
/// file first, so an emptied record is never preferred. macOS may also park an
/// item in a private folder as `tempNN` first: its real name is the other one.
fn better(a: &Item, b: &Item, private: &HashSet<u32>) -> bool {
    let parked = |i: &Item| private.contains(&i.parent);
    if parked(a) != parked(b) && a.has_blocks() == b.has_blocks() {
        return parked(b);
    }
    (a.has_blocks(), a.modified, a.data.size) > (b.has_blocks(), b.modified, b.data.size)
}

pub fn scan(
    src: &dyn BlockSource,
    opts: &Options,
    progress: Progress,
) -> Result<(String, Vec<Entry>)> {
    let h = src.read_full(1024, 512)?;
    let fs_name = match &h[0..2] {
        b"H+" => "HFS+",
        b"HX" => "HFSX",
        _ => bail!("not an HFS+ volume header"),
    };
    let vol = Vol {
        src,
        bs: be32(&h, 40) as u64,
        total: be32(&h, 44),
    };
    if vol.bs == 0 || vol.total == 0 {
        bail!("damaged HFS+ volume header");
    }
    let alloc = fork(&h[112..192]);
    let ext_file = fork(&h[192..272]);
    let mut cat = fork(&h[272..352]);
    let mut attr = fork(&h[352..432]);

    let mut overflow = Overflow::new();
    if let Some(t) = tree(&vol, &ext_file) {
        for i in 0..t.nodes {
            if let Some(b) = vol.read_fork(&ext_file.runs, i * t.node as u64, t.node) {
                if let Some(o) = leaf_offsets(&b) {
                    overflow_records(&b, &o, vol.total, &mut overflow);
                }
            }
        }
    }
    // The catalog itself (file ID 4) may be fragmented.
    extend(&mut cat, overflow.get(&(DATA, 4)));
    let Some(t) = tree(&vol, &cat) else {
        bail!("the catalog file is damaged; use a carving scan");
    };

    // ---- live catalog: follow the leaf chain
    let mut live: HashMap<u32, Item> = HashMap::new();
    let mut on_chain: HashSet<u32> = HashSet::new();
    let mut n = t.first_leaf;
    while n != 0 && (n as u64) < t.nodes && on_chain.insert(n) {
        if opts.cancelled() {
            break;
        }
        if on_chain.len().is_multiple_of(256) {
            progress("hfs+ catalog", on_chain.len() as u64, t.nodes);
        }
        let Some(b) = vol.read_fork(&cat.runs, n as u64 * t.node as u64, t.node) else {
            break;
        };
        let Some(offs) = leaf_offsets(&b) else { break };
        for &o in &offs[..offs.len() - 1] {
            if let Some((it, _)) = vol.record(&b, o) {
                live.insert(it.id, it);
            }
        }
        n = be32(&b, 0);
    }
    if live.is_empty() {
        bail!("the catalog file is damaged; use a carving scan");
    }
    let label = live.get(&ROOT).map(|r| r.name.clone()).unwrap_or_default();

    let private: HashSet<u32> = live
        .values()
        .filter(|i| i.is_dir && i.parent == ROOT && i.name.contains("HFS+ Private D"))
        .map(|i| i.id)
        .collect();

    // ---- how compressed files are stored
    let mut packed: HashMap<u32, Stored> = HashMap::new();
    extend(&mut attr, overflow.get(&(DATA, 8)));
    let attr_tree = tree(&vol, &attr);
    if let Some(t) = &attr_tree {
        let node = |n: u64| vol.read_fork(&attr.runs, n * t.node as u64, t.node);
        let mut seen: HashSet<u32> = HashSet::new();
        let mut n = t.first_leaf;
        while n != 0 && (n as u64) < t.nodes && seen.insert(n) && !opts.cancelled() {
            let Some(b) = node(n as u64) else { break };
            let Some(offs) = leaf_offsets(&b) else { break };
            packed.extend(
                offs[..offs.len() - 1]
                    .iter()
                    .filter_map(|&o| attribute(&b, o)),
            );
            n = be32(&b, 0);
        }
        for n in (1..t.nodes).take_while(|_| !opts.cancelled()) {
            if let Some(b) = node(n) {
                attributes(&b, &mut packed);
            }
        }
    }

    // ---- old copies
    // From before and after compression, if a file was compressed later on.
    let mut old: HashMap<(u32, bool), Item> = HashMap::new();
    let mut keep = |it: Item| {
        if live.contains_key(&it.id) {
            return;
        }
        match old.get(&(it.id, it.compressed)) {
            Some(have) if !better(&it, have, &private) => {}
            _ => {
                old.insert((it.id, it.compressed), it);
            }
        }
    };
    // Any record-shaped bytes in a stretch of slack.
    let sweep = |b: &[u8], from: usize, keep: &mut dyn FnMut(Item)| {
        let mut o = from.next_multiple_of(2);
        while o + 96 < b.len() {
            match vol.record(b, o) {
                Some((it, len)) => {
                    keep(it);
                    o += len;
                }
                None => o += 2,
            }
        }
    };
    for i in 1..t.nodes {
        if opts.cancelled() {
            break;
        }
        if i.is_multiple_of(256) {
            progress("hfs+ old records", i, t.nodes);
        }
        let Some(b) = vol.read_fork(&cat.runs, i * t.node as u64, t.node) else {
            continue;
        };
        let from = match leaf_offsets(&b) {
            Some(o) if on_chain.contains(&(i as u32)) => *o.last().unwrap(),
            _ => 14,
        };
        sweep(&b, from, &mut keep);
    }

    // ---- journal: node images at any sector boundary
    let jib = be32(&h, 12);
    if be32(&h, 4) & 0x2000 != 0 && jib != 0 {
        if let Ok(j) = src.read_full(jib as u64 * vol.bs, 52) {
            let (joff, jsize) = (be64(&j, 36), be64(&j, 44));
            if be32(&j, 0) & 1 != 0 && joff.checked_add(jsize).is_some_and(|e| e <= src.size()) {
                const CHUNK: u64 = 4 << 20;
                let mut at = 0;
                while at < jsize && !opts.cancelled() {
                    progress("hfs+ journal", at, jsize);
                    let len = (CHUNK + MAX_NODE as u64).min(jsize - at) as usize;
                    if let Ok(b) = src.read_full(joff + at, len) {
                        for o in (0..len.min(CHUNK as usize)).step_by(512) {
                            if o + 14 > b.len() || b[o + 8] != 0xFF || b[o + 9] != 1 {
                                continue;
                            }
                            // Extents and catalog trees can differ in node size.
                            for size in [t.node, 4096, 8192, 16384] {
                                let Some(nb) = b.get(o..o + size) else {
                                    continue;
                                };
                                let Some(offs) = leaf_offsets(nb) else {
                                    continue;
                                };
                                overflow_records(nb, &offs, vol.total, &mut overflow);
                                sweep(nb, 14, &mut keep);
                                attributes(nb, &mut packed);
                                break;
                            }
                        }
                    }
                    at += CHUNK;
                }
            }
        }
    }

    let (after, before): (Vec<Item>, Vec<Item>) = old.into_values().partition(|i| i.compressed);
    let mut old: HashMap<u32, Item> = before.into_iter().map(|i| (i.id, i)).collect();
    for it in after {
        let usable = packed
            .get(&it.id)
            .is_some_and(|s| s.sound() && (!s.in_fork() || it.resource.blocks > 0));
        let newest = old
            .get(&it.id)
            .is_none_or(|b| b.data.blocks == 0 || usable && it.modified >= b.modified);
        if newest {
            old.insert(it.id, it);
        }
    }

    // ---- listing
    let bitmap = read_all(&vol, &alloc);
    let is_free = |b: u32| {
        bitmap
            .as_ref()
            .and_then(|m| m.get(b as usize / 8))
            .is_some_and(|x| x & (0x80 >> (b % 8)) == 0)
    };
    let path = |it: &Item| {
        let mut parts = vec![it.name.clone()];
        let mut p = it.parent;
        let mut seen = HashSet::new();
        while p != ROOT {
            match live.get(&p).or_else(|| old.get(&p)) {
                Some(d) if d.is_dir && seen.insert(p) => {
                    parts.push(d.name.clone());
                    p = d.parent;
                }
                _ => {
                    parts.push("$Orphan".into());
                    break;
                }
            }
        }
        parts
            .iter()
            .rev()
            .map(|s| format!("/{s}"))
            .collect::<String>()
    };
    let mut list: Vec<(&Item, bool)> = old.values().map(|i| (i, true)).collect();
    if opts.include_live {
        list.extend(live.values().filter(|i| i.id != ROOT).map(|i| (i, false)));
    }
    list.sort_by_key(|(i, _)| i.id);
    let mut out = Vec::new();
    for (it, deleted) in list {
        let mut x = Entry::new(fs_name, path(it), it.name.clone());
        let time = |t: u32| (t != 0).then_some(t as i64 - MAC_EPOCH);
        x.deleted = deleted;
        x.is_dir = it.is_dir;
        x.created = time(it.created);
        x.modified = time(it.modified);
        x.size = it.data.size;
        if it.is_dir || (x.size == 0 && !it.compressed) {
            x.intact_percent = 100;
            x.chance = Chance::Excellent;
            out.push(x);
            continue;
        }
        let mut f = it.data.clone();
        let mut stored = None;
        if it.compressed {
            let Some(s) = packed.get(&it.id) else {
                x.note = Some("compressed by macOS, and the record of how is gone".into());
                out.push(x);
                continue;
            };
            x.size = s.size;
            if !s.in_fork() || !s.supported() {
                x.stored_in_record(s.clone());
                out.push(x);
                continue;
            }
            f = it.resource.clone();
            stored = Some(s.clone());
        }
        let size = f.size;
        extend(
            &mut f,
            overflow.get(&(if it.compressed { RESOURCE } else { DATA }, it.id)),
        );
        let have: u64 = f.runs.iter().map(|r| r.1 as u64).sum();
        let need = size.div_ceil(vol.bs);
        x.extents = f
            .runs
            .iter()
            .map(|r| Extent {
                offset: r.0 as u64 * vol.bs,
                len: r.1 as u64 * vol.bs,
                sparse: false,
            })
            .collect();
        let free = if deleted {
            // Blocks past the end of the bitmap are never free.
            let known = bitmap.as_ref().map_or(0, |m| m.len() as u64 * 8);
            f.runs
                .iter()
                .flat_map(|r| r.0 as u64..(r.0 as u64 + r.1 as u64).min(known))
                .take(need as usize)
                .map(|b| b as u32)
                .filter(|&b| is_free(b))
                .count() as u64
        } else {
            have.min(need)
        };
        x.intact_percent = percent(free, need);
        x.chance = Chance::from_percent(x.intact_percent);
        if let Some(mut s) = stored {
            s.fork = x.extents.clone();
            s.fork_len = size;
            x.macos = Some(Box::new(s));
        }
        if have == 0 {
            x.intact_percent = 0;
            x.chance = Chance::Poor;
            x.note = Some("its block list is gone; use a carving scan for this file".into());
        } else if have < need {
            x.note = Some("fragmented, and part of its block list is gone".into());
        } else if x.intact_percent < 100 {
            x.note = Some("some of its blocks are now used by other files".into());
        }
        out.push(x);
    }
    Ok((label, out))
}

/// Append overflow extents to a fork that needs them.
fn extend(f: &mut Fork, more: Option<&BTreeMap<u32, Vec<Run>>>) {
    let Some(more) = more else { return };
    let mut have: u64 = f.runs.iter().map(|r| r.1 as u64).sum();
    while have < f.blocks as u64 {
        let Some(r) = more.get(&(have as u32)).filter(|r| !r.is_empty()) else {
            break;
        };
        have += r.iter().map(|x| x.1 as u64).sum::<u64>();
        f.runs.extend(r);
    }
}

fn read_all(vol: &Vol, f: &Fork) -> Option<Vec<u8>> {
    // Blocks past the end of the volume need no bits.
    let blocks = (vol.src.size() / vol.bs + 1).min(vol.total as u64);
    vol.read_fork(&f.runs, 0, blocks.div_ceil(8) as usize)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rx_media::MemSource;

    fn file_record(parent: u32, id: u32, name: &str, start: u32, size: u64) -> Vec<u8> {
        let u: Vec<u16> = name.encode_utf16().collect();
        let mut r = Vec::new();
        r.extend((6 + u.len() as u16 * 2).to_be_bytes());
        r.extend(parent.to_be_bytes());
        r.extend((u.len() as u16).to_be_bytes());
        r.extend(u.iter().flat_map(|c| c.to_be_bytes()));
        let mut d = vec![0u8; 248];
        d[1] = 2;
        d[8..12].copy_from_slice(&id.to_be_bytes());
        d[88..96].copy_from_slice(&size.to_be_bytes());
        d[100..104].copy_from_slice(&1u32.to_be_bytes());
        d[104..108].copy_from_slice(&start.to_be_bytes());
        d[108..112].copy_from_slice(&1u32.to_be_bytes());
        r.extend(d);
        r
    }

    #[test]
    fn parses_record_and_rejects_noise() {
        let src = MemSource {
            name: "v".into(),
            data: vec![0; 512],
        };
        let vol = Vol {
            src: &src,
            bs: 4096,
            total: 1000,
        };
        let mut b = vec![0xA5u8; 10];
        b.extend(file_record(2, 30, "a/b.txt", 77, 900));
        let (it, len) = vol.record(&b, 10).unwrap();
        assert_eq!((it.id, it.parent, it.name.as_str()), (30, 2, "a:b.txt"));
        assert_eq!(it.data.runs, vec![(77, 1)]);
        assert_eq!(len, b.len() - 10);
        assert!(vol.record(&b, 8).is_none());
        // Extent outside the volume.
        assert!(vol.record(&file_record(2, 30, "x", 5000, 900), 0).is_none());
    }

    #[test]
    fn finds_attributes_of_compressed_files() {
        let mut b = vec![0u8; 14];
        b.extend([0, 46, 0, 0, 0, 0, 0, 30, 0, 0, 0, 0, 0, 17]);
        b.extend(ATTRIBUTE.bytes().flat_map(|c| [0, c]));
        b.extend([0, 0, 0, 0x10, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 22]);
        b.extend(b"fpmc\x03\0\0\0\x05\0\0\0\0\0\0\0\xFFhello");
        let mut found = HashMap::new();
        attributes(&b, &mut found);
        assert_eq!((found[&30].method, found[&30].size), (3, 5));
        assert!(found[&30].sound());
        for n in 0..b.len() {
            attributes(&b[..n], &mut HashMap::new());
        }
        b[14 + 14 + 34 + 12] = 0xFF;
        assert!(attribute(&b, 14).is_none());
    }

    #[test]
    fn damaged_tree_size_is_limited() {
        let mut data = vec![0u8; 8192];
        data[8] = 1;
        data[32..34].copy_from_slice(&4096u16.to_be_bytes());
        let src = MemSource {
            name: "v".into(),
            data,
        };
        let vol = Vol {
            src: &src,
            bs: 4096,
            total: 2,
        };
        let f = Fork {
            size: u64::MAX,
            blocks: 2,
            runs: vec![(0, u32::MAX)],
        };
        assert_eq!(tree(&vol, &f).unwrap().nodes, 2);
    }

    #[test]
    fn emptied_record_is_not_preferred() {
        let src = MemSource {
            name: "v".into(),
            data: vec![0; 512],
        };
        let vol = Vol {
            src: &src,
            bs: 4096,
            total: 1000,
        };
        let full = vol.record(&file_record(2, 30, "x", 7, 900), 0).unwrap().0;
        let mut empty = full.clone();
        empty.data = Fork::default();
        empty.modified = full.modified + 5;
        assert!(better(&full, &empty, &HashSet::new()));
        let mut parked = full.clone();
        parked.parent = 19;
        parked.modified += 5;
        assert!(better(&full, &parked, &HashSet::from([19])));
        assert!(!better(&parked, &full, &HashSet::from([19])));
    }
}
