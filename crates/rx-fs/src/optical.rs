//! CDs, DVDs, Blu-ray discs and images of them: ISO 9660 with its long-name
//! extensions (Joliet, Rock Ridge), and UDF.
//!
//! A disc written in several sessions keeps every earlier list of files. What
//! a later session dropped or replaced is still on the disc, so it is listed
//! as deleted. UDF is also used on rewritable discs and USB drives, where a
//! deleted file stays in its folder's list with a mark on it.

use crate::undelete::{days_from_civil, percent, Chance, Entry, Extent, Options, Progress};
use crate::{le16, le32, le64};
use anyhow::{bail, Result};
use rx_media::BlockSource;
use std::collections::{HashMap, HashSet};

const SECTOR: u64 = 2048;
/// Most folders looked at, in case a damaged disc loops.
const FOLDERS: usize = 1 << 20;
/// Largest folder or allocation list read.
const LIST: u64 = 64 << 20;

pub fn detect(src: &dyn BlockSource) -> bool {
    let iso = src
        .read_vec(16 * SECTOR, 6)
        .is_ok_and(|b| b.len() == 6 && &b[1..] == b"CD001");
    iso || Udf::open(src).is_some()
}

pub fn scan(
    src: &dyn BlockSource,
    opts: &Options,
    progress: Progress,
) -> Result<(String, Vec<Entry>)> {
    // Discs with both hold the same files twice; UDF has the better names.
    if let Some(u) = Udf::open(src) {
        let label = u.label.clone();
        return Ok((label, u.scan(opts, progress)));
    }
    iso(src, opts, progress)
}

fn unix(y: i64, m: u8, d: u8, h: u8, mi: u8, s: u8, zone: i64) -> Option<i64> {
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let days = days_from_civil(y, m as i64, d as i64);
    Some(days * 86_400 + h as i64 * 3600 + mi as i64 * 60 + s as i64 - zone * 60)
}

fn wide(b: &[u8]) -> String {
    let u: Vec<u16> = b
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_be_bytes(*c))
        .collect();
    String::from_utf16_lossy(&u)
}

fn join(folder: &str, name: &str) -> String {
    // A name from a damaged disc must not lead out of its folder.
    let name: String = name
        .chars()
        .map(|c| if c == '/' || c == '\0' { '_' } else { c })
        .collect();
    format!("{folder}/{name}")
}

fn entry(fs: &'static str, path: String, size: u64, extents: Vec<Extent>) -> Entry {
    let name = path.rsplit('/').next().unwrap_or_default().to_string();
    let mut e = Entry::new(fs, path, name);
    e.size = size;
    e.extents = extents;
    e.deleted = false;
    (e.intact_percent, e.chance) = (100, Chance::Excellent);
    e
}

// ------------------------------------------------------------ ISO 9660

/// One list of files: the folder it starts from and how to read names.
#[derive(Clone, Copy)]
struct Tree {
    root: u64,
    len: u64,
    joliet: bool,
}

struct Record<'a> {
    at: u64,
    len: u64,
    time: Option<i64>,
    flags: u8,
    name: &'a [u8],
    /// Space for extensions such as Rock Ridge.
    more: &'a [u8],
}

fn record(b: &[u8]) -> Option<Record<'_>> {
    let n = b[0] as usize;
    if n < 34 || n > b.len() {
        return None;
    }
    let b = &b[..n];
    let name = b.get(33..33 + b[32] as usize)?;
    let more = 33 + (name.len() | 1);
    Some(Record {
        // Extended attributes come before the contents.
        at: le32(b, 2) as u64 + b[1] as u64,
        len: le32(b, 10) as u64,
        time: unix(
            1900 + b[18] as i64,
            b[19],
            b[20],
            b[21],
            b[22],
            b[23],
            b[24] as i8 as i64 * 15,
        ),
        flags: b[25],
        name,
        more: b.get(more..).unwrap_or_default(),
    })
}

/// What Rock Ridge says about a file.
#[derive(Default)]
struct Rock {
    name: Option<String>,
    /// The folder was moved up to stay within the depth limit; it is here.
    moved_to: Option<u64>,
    moved: bool,
    special: bool,
    packed: bool,
}

fn rock(src: &dyn BlockSource, first: &[u8]) -> Rock {
    let mut r = Rock::default();
    let mut name = Vec::new();
    let mut area = first.to_vec();
    for _ in 0..32 {
        let mut next = None;
        let mut b = &area[..];
        while b.len() >= 4 && b[2] as usize >= 4 && b[2] as usize <= b.len() {
            let (e, rest) = b.split_at(b[2] as usize);
            match &e[..2] {
                b"NM" if e.len() >= 5 && e[4] & 6 == 0 => name.extend(&e[5..]),
                b"CE" if e.len() >= 28 => next = Some((le32(e, 4), le32(e, 12), le32(e, 20))),
                b"CL" if e.len() >= 12 => r.moved_to = Some(le32(e, 4) as u64),
                b"RE" => r.moved = true,
                // Neither a file nor a folder: a link, a device.
                b"PX" if e.len() >= 8 => {
                    r.special = !matches!(le32(e, 4) & 0xF000, 0x8000 | 0x4000)
                }
                b"ZF" => r.packed = true,
                b"ST" => break,
                _ => {}
            }
            b = rest;
        }
        let Some((block, skip, len)) = next else {
            break;
        };
        let at = block as u64 * SECTOR + skip as u64;
        area = src
            .read_vec(at, len.min(65536) as usize)
            .unwrap_or_default();
    }
    if !name.is_empty() {
        r.name = Some(String::from_utf8_lossy(&name).into_owned());
    }
    r
}

/// The list of files a volume descriptor at sector `at` starts, if it is real.
fn tree(src: &dyn BlockSource, b: &[u8], joliet: bool) -> Option<Tree> {
    let r = record(&b[156..190])?;
    let block = le16(b, 128) as u64;
    let first = src.read_vec(r.at * SECTOR, 256).ok()?;
    // The first record of a folder is the folder itself. This also rules out
    // disc images stored as files on this disc.
    let own = record(first.get(..256)?)?;
    (block == SECTOR && r.len > 0 && own.at == r.at && own.flags & 2 != 0).then_some(Tree {
        root: r.at,
        len: r.len,
        joliet,
    })
}

/// The lists of the session whose descriptors start at sector `at`.
fn session(src: &dyn BlockSource, at: u64) -> Option<(Tree, Option<Tree>, String)> {
    let mut main = None;
    let mut long = None;
    let mut label = String::new();
    for n in at..at + 32 {
        let b = src.read_full(n * SECTOR, SECTOR as usize).ok()?;
        if b.len() < SECTOR as usize || &b[1..6] != b"CD001" || b[0] == 255 {
            break;
        }
        if b[0] == 1 && main.is_none() {
            main = tree(src, &b, false);
            label = String::from_utf8_lossy(&b[40..72]).trim().to_string();
        }
        if b[0] == 2 && matches!(&b[88..91], b"%/@" | b"%/C" | b"%/E") {
            long = tree(src, &b, true);
        }
    }
    Some((main?, long, label))
}

struct Found {
    path: String,
    size: u64,
    extents: Vec<Extent>,
    time: Option<i64>,
    packed: bool,
}

fn walk(src: &dyn BlockSource, t: Tree, opts: &Options) -> (Vec<Found>, bool) {
    let mut out: Vec<Found> = Vec::new();
    let mut rocky = false;
    let mut seen = HashSet::new();
    let mut todo = vec![(t.root, t.len, String::new())];
    while let Some((at, len, folder)) = todo.pop() {
        if opts.cancelled() || seen.len() > FOLDERS || !seen.insert(at) {
            continue;
        }
        let Ok(b) = src.read_vec(at * SECTOR, len.min(LIST) as usize) else {
            continue;
        };
        // A file over 4 GiB takes several records in a row.
        let mut open = false;
        // Records never cross from one sector to the next.
        for s in b.chunks(SECTOR as usize) {
            let mut p = 0;
            while p + 34 <= s.len() {
                let Some(r) = record(&s[p..]) else {
                    break;
                };
                p += s[p] as usize;
                if matches!(r.name, [0] | [1]) {
                    continue;
                }
                let k = if t.joliet {
                    Rock::default()
                } else {
                    rock(src, r.more)
                };
                rocky |= k.name.is_some();
                if k.moved || k.special {
                    continue;
                }
                let plain = || {
                    let n = if t.joliet {
                        wide(r.name)
                    } else {
                        String::from_utf8_lossy(r.name).into_owned()
                    };
                    let n = n.rsplit_once(';').map_or(n.as_str(), |x| x.0);
                    n.strip_suffix('.').unwrap_or(n).to_string()
                };
                let path = join(&folder, &k.name.unwrap_or_else(plain));
                if let Some(to) = k.moved_to {
                    let own = src.read_vec(to * SECTOR, 256).unwrap_or_default();
                    if let Some(o) = own.get(..256).and_then(record) {
                        todo.push((to, o.len, path));
                    }
                    continue;
                }
                if r.flags & 2 != 0 {
                    todo.push((r.at, r.len, path));
                    continue;
                }
                let x = Extent {
                    offset: r.at * SECTOR,
                    len: r.len,
                    sparse: false,
                };
                match out.last_mut() {
                    Some(f) if open && f.path == path => {
                        f.size += r.len;
                        f.extents.push(x);
                    }
                    _ => out.push(Found {
                        path,
                        size: r.len,
                        extents: vec![x],
                        time: r.time,
                        packed: k.packed,
                    }),
                }
                open = r.flags & 0x80 != 0;
            }
        }
    }
    (out, rocky)
}

fn iso(src: &dyn BlockSource, opts: &Options, progress: Progress) -> Result<(String, Vec<Entry>)> {
    // Every session begins with its own descriptors, wherever that may be.
    let mut starts = vec![16];
    const CHUNK: u64 = 4 << 20;
    for at in (0..src.size()).step_by(CHUNK as usize) {
        if opts.cancelled() {
            break;
        }
        progress("iso sessions", at, src.size());
        // Damaged places are skipped: one unreadable part hides one session.
        let Ok(b) = src.read_vec(at, CHUNK as usize) else {
            continue;
        };
        for (i, s) in b.chunks(SECTOR as usize).enumerate() {
            if s.starts_with(b"\x01CD001\x01") {
                starts.push(at / SECTOR + i as u64);
            }
        }
    }
    starts.sort_unstable();
    starts.dedup();
    let mut sessions: Vec<_> = starts.iter().filter_map(|&s| session(src, s)).collect();
    // Rewritable discs repeat the newest list at the start, so the order on the
    // disc says little; the lists themselves are always written further on.
    sessions.sort_by_key(|s| std::cmp::Reverse(s.0.root));
    sessions.dedup_by_key(|s| s.0.root);
    let Some(label) = sessions.first().map(|s| s.2.clone()) else {
        bail!("the list of files on this disc is damaged; use a carving scan");
    };
    let mut seen: HashMap<String, u64> = HashMap::new();
    let mut listed: HashSet<(String, u64)> = HashSet::new();
    let mut out = Vec::new();
    for (n, (main, long, _)) in sessions.iter().enumerate() {
        let (mut files, rocky) = walk(src, *main, opts);
        if let Some(l) = long.filter(|_| !rocky) {
            files = walk(src, l, opts).0;
        }
        for f in files {
            let at = f.extents.first().map_or(0, |x| x.offset);
            if n == 0 {
                seen.insert(f.path.clone(), at);
            }
            // Empty files have no place of their own.
            let place = if f.size == 0 { 0 } else { at };
            if !listed.insert((f.path.clone(), place)) || (n > 0 && f.size == 0) {
                continue;
            }
            let replaced = seen.contains_key(&f.path);
            let end = f.extents.iter().map(|x| x.offset + x.len).max();
            let mut e = entry("ISO 9660", f.path, f.size, f.extents);
            e.modified = f.time;
            e.deleted = n > 0;
            if n > 0 {
                e.note = Some(if replaced {
                    "an earlier version, from an earlier session".into()
                } else {
                    "from an earlier session of this disc".into()
                });
            } else if f.packed {
                e.note = Some("compressed on the disc; comes back in its compressed form".into());
            }
            if end > Some(src.size()) {
                (e.intact_percent, e.chance) = (0, Chance::Poor);
                e.note = Some("part of it lies past the end of this image".into());
            }
            if e.deleted || opts.include_live {
                out.push(e);
            }
        }
    }
    Ok((label, out))
}

// ------------------------------------------------------------ UDF

enum Map {
    Plain,
    /// Lists live in a file of their own (Blu-ray, Windows).
    Metadata(Vec<(u64, u64)>),
    /// Write-once discs: numbers are looked up in the newest table.
    Virtual(Vec<u32>),
    /// Rewritable discs: worn packets are replaced by spare ones.
    Sparable(u64, HashMap<u64, u64>),
}

struct Part {
    start: u64,
    len: u64,
    map: Map,
}

struct Udf<'a> {
    src: &'a dyn BlockSource,
    block: u64,
    parts: Vec<Part>,
    /// Free blocks of the main partition, one bit each.
    free: Vec<u8>,
    root: (u32, u16),
    label: String,
}

/// A descriptor of this kind, with its checksum right?
fn tagged(b: &[u8], kind: u16) -> bool {
    b.len() >= 16
        && le16(b, 0) == kind
        && (0..16)
            .filter(|&i| i != 4)
            .fold(0u8, |s, i| s.wrapping_add(b[i]))
            == b[4]
}

fn udf_text(b: &[u8]) -> String {
    match b.first() {
        Some(8) => b[1..].iter().map(|&c| c as char).collect(),
        Some(16) => wide(&b[1..]),
        _ => String::new(),
    }
}

fn udf_time(b: &[u8]) -> Option<i64> {
    // Twelve bits, signed: minutes from UTC, or -2047 for "not known".
    let zone = ((le16(b, 0) << 4) as i16 >> 4) as i64;
    let zone = if zone.abs() > 1440 { 0 } else { zone };
    unix(le16(b, 2) as i64, b[4], b[5], b[6], b[7], b[8], zone)
}

/// A file or folder of a UDF volume.
struct Node {
    folder: bool,
    file: bool,
    size: u64,
    time: Option<i64>,
    inline: Option<Vec<u8>>,
    runs: Vec<Extent>,
    complete: bool,
}

/// Partition and block of a record.
type Ref = (u16, u32);

/// The names in a folder's list: flags, name and where each leads.
fn names(b: &[u8]) -> Vec<(u8, String, Ref)> {
    let mut out = Vec::new();
    let mut p = 0;
    while p + 38 <= b.len() {
        let d = &b[p..];
        // Step over damage to the next record.
        p += 4;
        if !tagged(d, 257) {
            continue;
        }
        let (flags, len, skip) = (d[18], d[19] as usize, 38 + le16(d, 36) as usize);
        let Some(name) = d.get(skip..skip + len) else {
            continue;
        };
        p += (skip + len).next_multiple_of(4) - 4;
        if flags & 8 == 0 && len > 0 {
            out.push((flags, udf_text(name), (le16(d, 28), le32(d, 24))));
        }
    }
    out
}

impl<'a> Udf<'a> {
    fn open(src: &'a dyn BlockSource) -> Option<Self> {
        for block in [2048u64, 512, 4096] {
            let last = src.size() / block;
            for at in [256, last.saturating_sub(257), last.saturating_sub(1)] {
                let Ok(a) = src.read_vec(at * block, 512) else {
                    continue;
                };
                if !tagged(&a, 2) || a.len() < 512 || le32(&a, 12) as u64 != at {
                    continue;
                }
                // The main list of descriptors, then the reserve one.
                for o in [16, 24] {
                    let v = Self::volume(src, block, le32(&a, o + 4) as u64, le32(&a, o) as u64);
                    if v.is_some() {
                        return v;
                    }
                }
            }
        }
        None
    }

    fn volume(src: &'a dyn BlockSource, block: u64, at: u64, len: u64) -> Option<Self> {
        // (number, start, length, place of the free-space map)
        let mut areas: Vec<(u16, u64, u64, u32, u32)> = Vec::new();
        let mut set = None;
        for n in at..at + (len / block).min(256) {
            let b = src.read_full(n * block, block as usize).ok()?;
            if tagged(&b, 5) && b.len() >= 512 {
                areas.push((
                    le16(&b, 22),
                    le32(&b, 188) as u64,
                    le32(&b, 192) as u64,
                    le32(&b, 64) & 0x3FFF_FFFF,
                    le32(&b, 68),
                ));
            } else if tagged(&b, 6) {
                set = Some(b);
            } else if tagged(&b, 8) {
                break;
            }
        }
        let l = set.filter(|l| le32(l, 212) as u64 == block)?;
        let n = (l[84..212][127] as usize).min(127);
        let mut u = Udf {
            src,
            block,
            parts: Vec::new(),
            free: Vec::new(),
            root: (0, 0),
            label: udf_text(&l[84..84 + n]),
        };
        let mut maps = l.get(440..440 + le32(&l, 264) as usize)?;
        while maps.len() >= 6 && maps[1] >= 6 && maps[1] as usize <= maps.len() {
            let (m, rest) = maps.split_at(maps[1] as usize);
            maps = rest;
            // Every kind but the plain one takes 64 bytes.
            if m[0] != 1 && m.len() < 64 {
                return None;
            }
            let number = le16(m, if m[0] == 1 { 4 } else { 38 });
            let area = areas.iter().find(|a| a.0 == number)?;
            let mut p = Part {
                start: area.1,
                len: area.2,
                map: Map::Plain,
            };
            if m[0] == 2 {
                p.map = match &m[5..28] {
                    b"*UDF Metadata Partition" => Map::Metadata(u.metadata(&p, m)?),
                    k if k.starts_with(b"*UDF Virtual Partition") => {
                        Map::Virtual(u.virtual_table(p.start)?)
                    }
                    k if k.starts_with(b"*UDF Sparable Partitio") => u.sparing(m),
                    _ => return None,
                };
            }
            u.parts.push(p);
        }
        let (number, _, blocks, len, pos) = *areas.first()?;
        let own = u.parts.iter().position(|p| {
            !matches!(p.map, Map::Metadata(_) | Map::Virtual(_))
                && areas.iter().any(|a| a.0 == number && a.1 == p.start)
        });
        if let (Some(own), 1..) = (own, len) {
            let b = u.bytes(own as u16, pos, len.min(blocks as u32 / 8 + 65536) as usize);
            if let Some(b) = b.filter(|b| tagged(b, 264) && b.len() > 24) {
                u.free = b[24..].to_vec();
            }
        }
        // The file set says where the top folder is.
        let f = u.bytes(le16(&l, 256), le32(&l, 252), 512)?;
        if !tagged(&f, 256) {
            return None;
        }
        u.root = (le32(&f, 404), le16(&f, 408));
        Some(u)
    }

    /// Where the metadata file lies: runs of (block, count) on the disc.
    fn metadata(&self, p: &Part, m: &[u8]) -> Option<Vec<(u64, u64)>> {
        // The file, then its mirror.
        [40, 44].into_iter().find_map(|o| {
            let at = (p.start + le32(m, o) as u64) * self.block;
            let b = self.src.read_full(at, self.block as usize).ok()?;
            let place = |_, pos: u32| Some((p.start + pos as u64) * self.block);
            let n = self.node(&b, &place)?;
            let runs: Vec<_> = n
                .runs
                .iter()
                .filter(|r| !r.sparse)
                .map(|r| (r.offset / self.block, r.len / self.block))
                .collect();
            (!runs.is_empty()).then_some(runs)
        })
    }

    fn virtual_table(&self, start: u64) -> Option<Vec<u32>> {
        // Its entry is the last thing written, a little before the end.
        let last = self.src.size() / self.block;
        (last.saturating_sub(512)..last).rev().find_map(|at| {
            let b = self
                .src
                .read_vec(at * self.block, self.block as usize)
                .ok()?;
            if !(tagged(&b, 261) || tagged(&b, 266)) || !matches!(b[27], 0 | 248) {
                return None;
            }
            let place = |_, pos: u32| Some((start + pos as u64) * self.block);
            let n = self.node(&b, &place)?;
            let t = self.contents(&n)?;
            // The newer kind has a header that gives its own length.
            let skip = if b[27] == 248 {
                le16(t.get(..2)?, 0) as usize
            } else {
                0
            };
            let end = if b[27] == 248 {
                t.len()
            } else {
                t.len().checked_sub(36)?
            };
            let t = t.get(skip..end)?;
            Some(
                t.as_chunks::<4>()
                    .0
                    .iter()
                    .map(|c| u32::from_le_bytes(*c))
                    .collect(),
            )
        })
    }

    fn sparing(&self, m: &[u8]) -> Map {
        let packet = le16(m, 40).max(1) as u64;
        let tables = (m[42] as usize).min(4);
        let moved = (0..tables).find_map(|i| {
            let at = le32(m, 48 + i * 4) as u64 * self.block;
            let b = self
                .src
                .read_vec(at, (le32(m, 44) as usize).min(1 << 20))
                .ok()?;
            if b.len() < 56 || !tagged(&b, 0) || !b[17..].starts_with(b"*UDF Sparing Table") {
                return None;
            }
            let list = b[56..]
                .as_chunks::<8>()
                .0
                .iter()
                .take(le16(&b, 48) as usize);
            Some(
                list.map(|e| (le32(e, 0) as u64, le32(e, 4) as u64))
                    .filter(|e| e.0 < 0xFFFF_FFF0)
                    .collect(),
            )
        });
        Map::Sparable(packet, moved.unwrap_or_default())
    }

    /// Byte position of a block, and how many blocks follow it in one piece.
    fn place(&self, part: u16, pos: u32) -> Option<(u64, u64)> {
        let p = self.parts.get(part as usize)?;
        let pos = pos as u64;
        let (block, run) = match &p.map {
            Map::Plain => (p.start + pos, p.len.checked_sub(pos)?),
            Map::Virtual(t) => {
                let to = *t.get(pos as usize)?;
                if to == u32::MAX {
                    return None;
                }
                (p.start + to as u64, 1)
            }
            Map::Sparable(packet, moved) => {
                let (n, i) = (pos / packet * packet, pos % packet);
                (
                    moved.get(&n).copied().unwrap_or(p.start + n) + i,
                    packet - i,
                )
            }
            Map::Metadata(runs) => {
                let mut left = pos;
                let r = runs.iter().find(|r| {
                    let here = left < r.1;
                    if !here {
                        left -= r.1;
                    }
                    here
                })?;
                (r.0 + left, r.1 - left)
            }
        };
        (run > 0 && block * self.block < self.src.size()).then_some((block * self.block, run))
    }

    fn bytes(&self, part: u16, pos: u32, len: usize) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        let mut pos = pos;
        while out.len() < len {
            let (at, run) = self.place(part, pos)?;
            let n = ((len - out.len()) as u64).min(run * self.block);
            let b = self.src.read_vec(at, n as usize).ok()?;
            if b.len() < n as usize {
                return None;
            }
            out.extend(b);
            pos = pos.checked_add(n.div_ceil(self.block) as u32)?;
        }
        Some(out)
    }

    /// Read a file entry. `place` finds the byte position of a block.
    fn node(&self, b: &[u8], place: &dyn Fn(Option<u16>, u32) -> Option<u64>) -> Option<Node> {
        let (time, lists) = match () {
            _ if tagged(b, 261) => (84, 168),
            _ if tagged(b, 266) => (92, 208),
            _ => return None,
        };
        if b.len() < lists + 8 {
            return None;
        }
        let size = le64(b, 56);
        let from = lists + 8 + le32(b, lists) as usize;
        let mut list = b
            .get(from..from.checked_add(le32(b, lists + 4) as usize)?)?
            .to_vec();
        let mut n = Node {
            folder: b[27] == 4,
            file: b[27] == 5,
            size,
            time: udf_time(&b[time..time + 12]),
            inline: None,
            runs: Vec::new(),
            complete: true,
        };
        let step = match le16(b, 34) & 7 {
            0 => 8,
            1 => 16,
            3 => {
                n.inline = Some(list);
                return Some(n);
            }
            _ => return None,
        };
        let mut total = 0u64;
        let mut turns = 0;
        'lists: loop {
            for a in list.chunks_exact(step) {
                let (len, kind) = (le32(a, 0) as u64 & 0x3FFF_FFFF, a[3] >> 6);
                if len == 0 || total >= size && kind != 3 {
                    break 'lists;
                }
                let part = (step == 16).then(|| le16(a, 8));
                if kind == 3 {
                    // The list goes on elsewhere.
                    turns += 1;
                    let more = place(part, le32(a, 4))
                        .filter(|_| turns < 4096)
                        .and_then(|at| self.src.read_vec(at, len.min(LIST) as usize).ok())
                        .filter(|m| tagged(m, 258) && m.len() >= 24);
                    match more.and_then(|m| Some(m.get(24..24 + le32(&m, 20) as usize)?.to_vec())) {
                        Some(m) => list = m,
                        None => {
                            n.complete = false;
                            break 'lists;
                        }
                    }
                    continue 'lists;
                }
                total += len;
                if n.runs.len() >= 1 << 20 {
                    n.complete = false;
                    break 'lists;
                }
                if kind != 0 {
                    n.runs.push(Extent {
                        offset: 0,
                        len,
                        sparse: true,
                    });
                    continue;
                }
                // Block by block only where blocks may be scattered.
                let (mut pos, mut left) = (le32(a, 4), len);
                while left > 0 {
                    let run = match part.map(|p| self.place(p, pos)) {
                        Some(r) => r.map(|r| (r.0, (r.1 * self.block).min(left))),
                        None => place(None, pos).map(|at| (at, self.block.min(left))),
                    };
                    let Some((at, run)) = run else {
                        n.complete = false;
                        break 'lists;
                    };
                    match n.runs.last_mut() {
                        Some(l) if !l.sparse && l.offset + l.len == at => l.len += run,
                        _ => n.runs.push(Extent {
                            offset: at,
                            len: run,
                            sparse: false,
                        }),
                    }
                    left -= run;
                    pos = pos.checked_add(run.div_ceil(self.block) as u32)?;
                }
            }
            break;
        }
        n.complete &= total >= size;
        Some(n)
    }

    fn entry_at(&self, part: u16, pos: u32) -> Option<Node> {
        let b = self.bytes(part, pos, self.block as usize)?;
        // Short addresses are in the same partition as the entry.
        self.node(&b, &|p, pos| Some(self.place(p.unwrap_or(part), pos)?.0))
    }

    fn contents(&self, n: &Node) -> Option<Vec<u8>> {
        if let Some(i) = &n.inline {
            return Some(i.clone());
        }
        let mut out = Vec::new();
        for r in &n.runs {
            if out.len() as u64 + r.len > LIST {
                break;
            }
            if r.sparse {
                out.resize(out.len() + r.len as usize, 0);
            } else {
                out.extend(self.src.read_full(r.offset, r.len as usize).ok()?);
            }
        }
        out.truncate(n.size as usize);
        Some(out)
    }

    /// How much of a deleted file's space is still free.
    fn untouched(&self, n: &Node) -> Option<u8> {
        if self.free.is_empty() {
            return None;
        }
        let start = self.parts.first()?.start;
        let (mut free, mut all) = (0, 0);
        for r in n.runs.iter().filter(|r| !r.sparse) {
            let first = (r.offset / self.block).checked_sub(start)?;
            for b in first..first + r.len.div_ceil(self.block) {
                all += 1;
                free += (self.free.get(b as usize / 8)? >> (b % 8) & 1) as u64;
            }
        }
        Some(percent(free, all))
    }

    fn scan(&self, opts: &Options, progress: Progress) -> Vec<Entry> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let mut folders = HashMap::new();
        let mut live = HashSet::new();
        let mut todo = vec![(self.root.1, self.root.0, String::new(), false)];
        while let Some((part, pos, folder, gone)) = todo.pop() {
            if opts.cancelled() || seen.len() > FOLDERS || !seen.insert((part, pos)) {
                continue;
            }
            progress(
                "udf folders",
                seen.len() as u64,
                (seen.len() + todo.len()) as u64,
            );
            let Some(b) = self
                .entry_at(part, pos)
                .filter(|n| n.folder)
                .and_then(|n| self.contents(&n))
            else {
                continue;
            };
            folders.insert((part, pos), folder.clone());
            for (flags, name, (part, pos)) in names(&b) {
                let gone = gone || flags & 4 != 0;
                let path = join(&folder, &name);
                let Some(n) = self.entry_at(part, pos) else {
                    continue;
                };
                if !gone {
                    live.insert((part, pos));
                }
                if n.folder {
                    todo.push((part, pos, path, gone));
                    continue;
                }
                if !n.file || (gone && n.size == 0) || !(gone || opts.include_live) {
                    continue;
                }
                live.insert((part, pos));
                out.push(self.listed(path, n, gone));
            }
        }
        self.leftovers(&folders, &live, opts, progress, &mut out);
        out
    }

    fn listed(&self, path: String, n: Node, gone: bool) -> Entry {
        let mut e = entry("UDF", path, n.size, Vec::new());
        e.modified = n.time;
        e.deleted = gone;
        if gone {
            match self.untouched(&n) {
                Some(p) => (e.intact_percent, e.chance) = (p, Chance::from_percent(p)),
                None => (e.intact_percent, e.chance) = (0, Chance::Unknown),
            }
        }
        if !n.complete {
            (e.intact_percent, e.chance) = (0, Chance::Unknown);
            e.note = Some("the list of its blocks is damaged".into());
        }
        e.resident = n.inline;
        e.extents = n.runs;
        e
    }

    /// Windows takes a deleted file out of its folder's list, but its record
    /// and often the old list stay until the space is needed.
    fn leftovers(
        &self,
        folders: &HashMap<Ref, String>,
        live: &HashSet<Ref>,
        opts: &Options,
        progress: Progress,
        out: &mut Vec<Entry>,
    ) {
        let mut files = Vec::new();
        // Child: its folder, if known, and its name.
        let mut called: HashMap<Ref, (Option<Ref>, String)> = HashMap::new();
        for (part, p) in self.parts.iter().enumerate() {
            let part = part as u16;
            let len = match &p.map {
                Map::Virtual(_) => continue,
                Map::Metadata(runs) => runs.iter().map(|r| r.1).sum(),
                _ => p.len,
            };
            // A damaged length may be far more than the disc holds.
            let len = len.min(self.src.size() / self.block + 1);
            let mut pos = 0u64;
            while pos < len && !opts.cancelled() {
                progress("udf old records", pos, len);
                let Some((at, run)) = self.place(part, pos as u32) else {
                    pos += 1;
                    continue;
                };
                let count = run.min((4 << 20) / self.block).min(len - pos).max(1);
                let b = self
                    .src
                    .read_vec(at, (count * self.block) as usize)
                    .unwrap_or_default();
                for (i, b) in b.chunks_exact(self.block as usize).enumerate() {
                    let here = (part, pos as u32 + i as u32);
                    let record = (tagged(b, 261) || tagged(b, 266)) && le32(b, 12) == here.1;
                    if !record && !b.as_chunks::<4>().0.iter().any(|w| w[..2] == [1, 1]) {
                        continue;
                    }
                    let mut from = None;
                    if record && b[27] == 5 && !live.contains(&here) {
                        files.push(here);
                    }
                    if record && b[27] == 4 {
                        from = Some(here);
                        // Lists too long for the record itself.
                        let list = self.entry_at(here.0, here.1).filter(|n| n.inline.is_none());
                        for (_, name, to) in list
                            .and_then(|n| self.contents(&n))
                            .map_or(vec![], |b| names(&b))
                        {
                            called.insert(to, (from, name));
                        }
                    }
                    for (_, name, to) in names(b) {
                        let e = called.entry(to).or_insert((from, name.clone()));
                        if e.0.is_none() && from.is_some() {
                            *e = (from, name);
                        }
                    }
                }
                pos += count;
            }
        }
        for r in files {
            let Some(n) = self.entry_at(r.0, r.1).filter(|n| n.size > 0) else {
                continue;
            };
            let (mut path, mut up) = match called.get(&r) {
                Some((up, name)) => (join("", name), *up),
                None => (format!("/file {}-{}", r.0, r.1), None),
            };
            for _ in 0..64 {
                if let Some(f) = up.and_then(|u| folders.get(&u)) {
                    path = format!("{f}{path}");
                    break;
                }
                let Some((next, name)) = up.and_then(|u| called.get(&u)) else {
                    path = format!("/$Orphan{path}");
                    break;
                };
                path = join("", name) + &path;
                up = *next;
            }
            out.push(self.listed(path, n, true));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rx_media::MemSource;

    #[test]
    fn times() {
        // 2024-02-29 12:34:56, two hours ahead of UTC.
        assert_eq!(unix(2024, 2, 29, 12, 34, 56, 120), Some(1_709_202_896));
        assert_eq!(unix(2024, 13, 1, 0, 0, 0, 0), None);
    }

    #[test]
    fn nonsense_is_refused() {
        for fill in [0u8, 1, 0x7F, 0xFF] {
            let mut data = vec![fill; 2 << 20];
            data[16 * 2048..16 * 2048 + 7].copy_from_slice(b"\x01CD001\x01");
            let m = MemSource {
                name: "m".into(),
                data,
            };
            assert!(scan(&m, &Options::default(), &mut |_, _, _| {}).is_err());
        }
    }

    #[test]
    fn short_partition_map_is_refused() {
        let mut data = vec![0u8; 2048];
        data[0] = 6;
        data[212..216].copy_from_slice(&2048u32.to_le_bytes());
        data[264] = 6;
        data[440] = 2;
        data[441] = 6;
        data[4] = data[..16].iter().fold(0u8, |s, b| s.wrapping_add(*b));
        assert!(tagged(&data, 6));
        let m = MemSource {
            name: "m".into(),
            data,
        };
        assert!(Udf::volume(&m, 2048, 0, 2048).is_none());
    }
}
