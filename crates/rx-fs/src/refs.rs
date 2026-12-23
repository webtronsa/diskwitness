//! ReFS 3.x (Windows Server 2016 and later, Windows 10 and 11).
//!
//! All records live in trees of 16 or 64 KiB pages. ReFS never changes a page
//! in place: it writes a new one elsewhere, so after a deletion the page that
//! still lists the file stays on the disk until its space is used again.
//! Those old pages are found by their own headers, which name the folder they
//! belong to and the checkpoint they were written in.

use crate::undelete::{Chance, Entry, Extent, Options, Progress};
use anyhow::{bail, Result};
use rx_media::BlockSource;
use std::collections::{BTreeMap, HashMap, HashSet};

#[path = "refs_log.rs"]
mod log;

const ROOT: u64 = 0x600;
/// Volumes up to this size are searched whole; on larger ones only the parts
/// that hold records.
const SEARCH_ALL: u64 = 64 << 30;
const MAX_DEPTH: u32 = 12;

// Out-of-range reads give 0, which the callers treat as empty.
fn u16_(b: &[u8], o: usize) -> usize {
    b.get(o..o + 2)
        .map_or(0, |s| u16::from_le_bytes(s.try_into().unwrap()) as usize)
}
fn u32_(b: &[u8], o: usize) -> usize {
    b.get(o..o + 4)
        .map_or(0, |s| u32::from_le_bytes(s.try_into().unwrap()) as usize)
}
fn u64_(b: &[u8], o: usize) -> u64 {
    b.get(o..o + 8)
        .map_or(0, |s| u64::from_le_bytes(s.try_into().unwrap()))
}

pub fn detect(src: &dyn BlockSource) -> bool {
    src.read_vec(0, 512)
        .is_ok_and(|b| b.len() == 512 && &b[3..8] == b"ReFS\0" && &b[16..20] == b"FSRS")
}

/// Where a page is: up to four clusters.
type Place = [u64; 4];

fn place(b: &[u8]) -> Place {
    [0, 8, 16, 24].map(|o| u64_(b, o))
}

struct Vol<'a> {
    src: &'a dyn BlockSource,
    cluster: u64,
    /// Clusters per container. Addresses name a container and a cluster in
    /// it; a table says where each container is.
    per: u64,
    containers: HashMap<u64, u64>,
}

struct Row<'b> {
    key: &'b [u8],
    value: &'b [u8],
}

/// The entries of a tree node: its level, and the rows.
fn node(b: &[u8], head: usize) -> (u8, Vec<Row<'_>>) {
    let level = b.get(head + 12).copied().unwrap_or(0);
    let mut out = Vec::new();
    for e in entries(b, head) {
        let part = |o: usize, n: usize| b.get(e + o..e + o + n);
        if let (Some(key), Some(value)) = (
            part(u16_(b, e + 4), u16_(b, e + 6)),
            part(u16_(b, e + 10), u16_(b, e + 12)),
        ) {
            out.push(Row { key, value });
        }
    }
    (level, out)
}

fn entries(b: &[u8], head: usize) -> impl Iterator<Item = usize> + '_ {
    let (index, count) = (
        head.saturating_add(u32_(b, head + 16)),
        u32_(b, head + 20).min(b.len() / 4),
    );
    (0..count)
        .map(move |i| index.saturating_add(i * 4))
        .take_while(|&o| o + 4 <= b.len())
        .map(move |o| head + u16_(b, o))
}

/// Size of the file a row describes.
fn size_of_row(value: &[u8]) -> u64 {
    value.get(0x58..0x60).map_or(0, |b| u64_(b, 0))
}

/// Files whose rows are still in a page although nothing points to them any
/// more. Removing or moving a row leaves its bytes until they are needed.
fn leftovers(b: &[u8], head: usize) -> Vec<Row<'_>> {
    let used: HashSet<usize> = entries(b, head).collect();
    let mut out = Vec::new();
    for e in (0x50..b.len().saturating_sub(16)).step_by(8) {
        // Size, then place and length of the key and of the value.
        let (size, key, value) = (u32_(b, e), u16_(b, e + 6), u16_(b, e + 12));
        if u16_(b, e + 4) != 16
            || b[e + 16..].get(..4) != Some(&[0x30, 0, 1, 0])
            || used.contains(&e)
        {
            continue;
        }
        let at = u16_(b, e + 10);
        if at < 16 + key || size < at + value {
            continue;
        }
        if let (Some(key), Some(value)) =
            (b.get(e + 16..e + 16 + key), b.get(e + at..e + at + value))
        {
            out.push(Row { key, value });
        }
    }
    out
}

/// Where the tree node starts in a page.
fn head(page: &[u8]) -> usize {
    0x50 + u32_(page, 0x50).min(page.len())
}

/// Keys and values of a table, copied out.
type Rows = Vec<(Vec<u8>, Vec<u8>)>;

impl Vol<'_> {
    fn block(&self, address: u64) -> Option<u64> {
        let c = self.containers.get(&(address / (2 * self.per)))?;
        let within = address % (2 * self.per);
        // Within reach, so that the place in bytes fits in 64 bits.
        let at = c.checked_add(within).filter(|&n| n < 1 << 47)?;
        (within < self.per).then_some(at)
    }

    /// A page; `direct` when its place needs no container table.
    fn page(&self, p: Place, direct: bool) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        for (i, &a) in p.iter().enumerate() {
            if i > 0 && (a == 0 || self.cluster >= 65536) {
                break;
            }
            let at = if direct { a } else { self.block(a)? };
            let at = at.checked_mul(self.cluster)?;
            out.extend(self.src.read_full(at, self.cluster as usize).ok()?);
        }
        out.starts_with(b"MSB+").then_some(out)
    }

    /// Every row below a node. Asks before it reads a page: damaged trees may
    /// lead to the same one over and over.
    fn walk(
        &self,
        b: &[u8],
        head: usize,
        direct: bool,
        depth: u32,
        f: &mut dyn FnMut(&[u8], &[u8]),
        go_on: &mut dyn FnMut(Place) -> bool,
    ) {
        let (level, rows) = node(b, head);
        for r in rows {
            if level == 0 {
                f(r.key, r.value);
            } else if depth < MAX_DEPTH {
                let p = place(r.value);
                if !go_on(p) {
                    continue;
                }
                if let Some(b) = self.page(p, direct) {
                    self.walk(&b, self::head(&b), direct, depth + 1, f, go_on);
                }
            }
        }
    }

    fn table(&self, p: Place, direct: bool, seen: &mut dyn FnMut(Place)) -> Option<Rows> {
        let b = self.page(p, direct)?;
        seen(p);
        let mut out = Vec::new();
        let mut been = HashSet::from([p]);
        self.walk(
            &b,
            head(&b),
            direct,
            0,
            &mut |k, v| out.push((k.to_vec(), v.to_vec())),
            &mut |p| {
                let new = been.insert(p);
                if new {
                    seen(p);
                }
                new
            },
        );
        Some(out)
    }

    /// Dates, attributes and size of a file.
    fn head(&self, v: &[u8]) -> File {
        File {
            created: u64_(v, 0x28),
            modified: u64_(v, 0x30),
            attributes: u32_(v, 0x48),
            size: u64_(v, 0x58),
            valid: u64::MAX,
            resident: None,
            runs: Vec::new(),
            found: false,
        }
    }

    fn file(&self, v: &[u8]) -> File {
        let mut f = self.head(v);
        let mut been = HashSet::new();
        self.walk(
            v,
            u32_(v, 0),
            false,
            0,
            &mut |k, val| {
                if u16_(k, 12) != 0x80 {
                    return;
                }
                match u32_(k, 8) {
                    // Small files are kept in the record itself.
                    0x8000_0001 => {
                        let at = u32_(val, 8) + u32_(val, 12);
                        let end = at.saturating_add(f.size as usize);
                        f.resident = val.get(at..end).map(<[u8]>::to_vec);
                        f.found = true;
                    }
                    0x8000_0002 if u32_(val, 0) >= 0x48 && val.len() > 0x88 => {
                        f.valid = u64_(val, 0x40);
                        self.runs(val, u32_(val, 0), 0, &mut f.runs, &mut HashSet::new());
                        f.found = true;
                    }
                    _ => {}
                }
            },
            &mut |p| been.insert(p),
        );
        f.runs.sort_by_key(|r| r.vcn);
        f
    }

    fn runs(
        &self,
        b: &[u8],
        head: usize,
        depth: u32,
        out: &mut Vec<Run>,
        been: &mut HashSet<Place>,
    ) {
        if b.get(head + 12).copied().unwrap_or(0) > 0 {
            for r in node(b, head).1 {
                let at = place(r.value);
                if depth >= MAX_DEPTH || !been.insert(at) {
                    continue;
                }
                if let Some(p) = self.page(at, false) {
                    self.runs(&p, self::head(&p), depth + 1, out, been);
                }
            }
            return;
        }
        for e in entries(b, head) {
            let promised = u32_(b, e + 8) & log::PROMISED != 0;
            let run = Run {
                // Space promised before blocks were chosen is nowhere.
                address: if promised { u64::MAX } else { u64_(b, e) },
                vcn: u64_(b, e + 12),
                count: u32_(b, e + 20) as u64,
            };
            if run.count > 0 && run.count <= self.per && run.vcn < 1 << 47 {
                out.push(run);
            }
        }
    }

    fn extents(&self, f: &File) -> Option<Vec<Extent>> {
        let mut out: Vec<Extent> = Vec::new();
        let end = f.size.min(f.valid);
        let mut pos = 0;
        let mut push = |offset, len, sparse| {
            if len > 0 {
                out.push(Extent {
                    offset,
                    len,
                    sparse,
                });
            }
        };
        for r in &f.runs {
            let start = r.vcn * self.cluster;
            if start < pos {
                return None;
            }
            if start >= end {
                break;
            }
            push(0, start - pos, true);
            let len = (r.count * self.cluster).min(end - start);
            push(self.block(r.address)? * self.cluster, len, false);
            pos = start + len;
        }
        // Holes, and space set aside but not written yet, read as zeros.
        push(0, f.size - pos.min(f.size), true);
        Some(out)
    }
}

struct Run {
    address: u64,
    vcn: u64,
    count: u64,
}

struct File {
    created: u64,
    modified: u64,
    attributes: usize,
    size: u64,
    valid: u64,
    resident: Option<Vec<u8>>,
    runs: Vec<Run>,
    /// A record of its contents was there, whether or not it is complete.
    found: bool,
}

impl File {
    /// Tells a file that was only renamed or moved from one that is gone.
    fn same(&self) -> (u64, u64, u64, Option<Vec<u8>>) {
        let first = self.runs.first().map_or(0, |r| r.address);
        (self.created, self.size, first, self.resident.clone())
    }
}

fn unix(t: u64) -> Option<i64> {
    (t > 0).then(|| (t / 10_000_000) as i64 - 11_644_473_600)
}

enum Item {
    File(String),
    /// Name and number of a folder.
    Dir(String, u64),
}

fn name_of(k: &[u8]) -> Option<String> {
    if u16_(k, 0) != 0x30 || k.len() < 6 {
        return None;
    }
    let name: Vec<u16> = k[4..]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    let name = String::from_utf16_lossy(&name);
    (!name.contains(['/', '\0']) && name != "." && name != "..").then_some(name)
}

fn item(k: &[u8], v: &[u8]) -> Option<Item> {
    let name = name_of(k)?;
    match u16_(k, 2) {
        1 if v.len() > 0xA8 => Some(Item::File(name)),
        2 if v.len() >= 0x48 => Some(Item::Dir(name, u64_(v, 8))),
        _ => None,
    }
}

/// A folder's name, the folder it is in, and when that was written.
type Dirs = HashMap<u64, (u64, String, u64)>;

fn path(live: &Dirs, old: &Dirs, mut dir: u64, name: &str) -> String {
    let mut parts = vec![name];
    let mut seen = HashSet::new();
    while dir != ROOT {
        match live.get(&dir).or_else(|| old.get(&dir)) {
            Some((parent, n, _)) if seen.insert(dir) => {
                parts.push(n);
                dir = *parent;
            }
            _ => {
                parts.push("$Orphan");
                break;
            }
        }
    }
    parts.iter().rev().map(|p| format!("/{p}")).collect()
}

fn open(src: &dyn BlockSource) -> Result<(Vol<'_>, Vec<Place>)> {
    let b = src.read_full(0, 512)?;
    let (major, minor) = (b[40], b[41]);
    if major != 3 {
        bail!("ReFS version {major}.{minor} is not supported, only version 3 (Windows Server 2016, Windows 10 and later)");
    }
    let cluster = (u32_(&b, 32) * u32_(&b, 36)) as u64;
    let container = match u64_(&b, 64) {
        0 => 64 << 20,
        n => n,
    };
    if !matches!(cluster, 4096 | 65536)
        || !container.is_power_of_two()
        || !(1 << 20..=1 << 40).contains(&container)
    {
        bail!("damaged ReFS header");
    }
    let mut vol = Vol {
        src,
        cluster,
        per: container / cluster,
        containers: HashMap::new(),
    };
    // The main header is kept three times: near the start and at the end.
    let last = src
        .size()
        .min(u64_(&b, 24).saturating_mul(u32_(&b, 32) as u64))
        / cluster;
    let mut checkpoints = Vec::new();
    for at in [30, last.saturating_sub(3), last.saturating_sub(2)] {
        let s = src
            .read_full(at * cluster, cluster as usize)
            .unwrap_or_default();
        if !s.starts_with(b"SUPB") {
            continue;
        }
        let list = u32_(&s, 0x70);
        for i in 0..u32_(&s, 0x74).min(8) {
            let Some(at) = u64_(&s, list + i * 8).checked_mul(cluster) else {
                continue;
            };
            let c = src.read_full(at, cluster as usize).unwrap_or_default();
            if c.starts_with(b"CHKP") {
                checkpoints.push((u64_(&c, 16), c));
            }
        }
        if !checkpoints.is_empty() {
            break;
        }
    }
    checkpoints.sort_by_key(|c| std::cmp::Reverse(c.0));
    for (_, c) in &checkpoints {
        // Newer versions keep the list of tables elsewhere in the page.
        for list in [0x94, u32_(c, 0x94)] {
            let roots: Vec<Place> = (0..u32_(c, 0x90).min(32))
                .map(|i| place(c.get(u32_(c, list + i * 4)..).unwrap_or_default()))
                .collect();
            let Some(rows) = roots.get(7).and_then(|&p| vol.table(p, true, &mut |_| {})) else {
                continue;
            };
            vol.containers = rows
                .iter()
                .filter(|(k, v)| k.len() >= 4 && v.len() >= 32)
                .map(|(k, v)| (u32_(k, 0) as u64, u64_(v, v.len() - 16)))
                .collect();
            if vol.page(roots[0], false).is_some() {
                return Ok((vol, roots));
            }
        }
    }
    bail!("the main records of this ReFS volume are damaged; use a carving scan")
}

pub fn scan(
    src: &dyn BlockSource,
    opts: &Options,
    progress: Progress,
) -> Result<(String, Vec<Entry>)> {
    let (vol, roots) = open(src)?;
    let mut record_containers = HashSet::new();
    let mut seen = |p: Place| {
        if let Some(b) = vol.block(p[0]) {
            record_containers.insert(b / vol.per);
        }
    };
    for r in &roots {
        seen(*r);
    }

    // ---- what is there now
    let tables: BTreeMap<u64, Place> = vol
        .table(roots[0], false, &mut seen)
        .unwrap_or_default()
        .iter()
        .filter(|(k, v)| k.len() >= 16 && v.len() >= 64)
        .map(|(k, v)| (u64_(k, 8), place(&v[32..])))
        .collect();
    let label = tables
        .get(&0x500)
        .and_then(|p| vol.table(*p, false, &mut seen))
        .and_then(|rows| {
            let (_, v) = rows.into_iter().find(|(k, _)| u32_(k, 0) == 0x510)?;
            let u: Vec<u16> = v
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes(*c))
                .take_while(|c| *c != 0)
                .collect();
            Some(String::from_utf16_lossy(&u))
        })
        .unwrap_or_default();
    let mut dirs = Dirs::new();
    let mut live = Vec::new();
    let folders: Vec<_> = tables.range(ROOT..).collect();
    for (i, (&dir, &at)) in folders.iter().enumerate() {
        if opts.cancelled() {
            break;
        }
        progress("refs folders", i as u64, folders.len() as u64);
        for (k, v) in vol.table(at, false, &mut seen).unwrap_or_default() {
            match item(&k, &v) {
                Some(Item::File(name)) => live.push((dir, name, vol.file(&v))),
                Some(Item::Dir(name, id)) => {
                    dirs.insert(id, (dir, name, 0));
                }
                None => {}
            }
        }
    }
    let known: HashSet<(u64, &str, u64)> = live
        .iter()
        .map(|(d, n, f)| (*d, n.as_str(), f.created))
        .collect();
    let same: HashSet<_> = live.iter().map(|l| l.2.same()).collect();
    // Creation times are too coarse to tell files apart: many written in one
    // go share one. Together with the size they are good enough.
    let live_since: HashSet<(u64, u64)> = live
        .iter()
        .flat_map(|l| [(l.2.created, l.2.size), (l.2.created, 0)])
        .collect();

    // ---- what older pages say
    let whole = src.size() <= SEARCH_ALL;
    let mut parts: Vec<u64> = if whole {
        (0..src.size().div_ceil(vol.per * vol.cluster)).collect()
    } else {
        // The log is made near the start of the volume.
        let step = vol.per * vol.cluster;
        for n in 0..src.size().div_ceil(step).min(1024) {
            let is_log = |at| {
                src.read_vec(n * step + at, log::PAGE)
                    .is_ok_and(|b| log::sequence(&b).is_some())
            };
            if is_log(0) || is_log(log::PAGE as u64) || is_log(vol.cluster) {
                record_containers.insert(n);
            }
        }
        let most = src.size().div_ceil(step);
        record_containers
            .into_iter()
            .filter(|&n| n < most)
            .collect()
    };
    parts.sort_unstable();
    let page = if vol.cluster >= 65536 {
        65536
    } else {
        4 * vol.cluster
    } as usize;
    let mut old: HashMap<(u64, String, u64), (u64, Vec<u8>)> = HashMap::new();
    let mut loose = old.clone();
    let mut old_dirs = Dirs::new();
    let mut log_pages = Vec::new();
    const CHUNK: u64 = 4 << 20;
    let size = vol.per * vol.cluster;
    for (n, part) in parts.iter().enumerate() {
        for at in (part * size..(part + 1) * size).step_by(CHUNK as usize) {
            if opts.cancelled() || at >= src.size() {
                break;
            }
            let total = parts.len() as u64 * size;
            progress("refs old records", n as u64 * size + at % size, total);
            // A page may start at the end of this stretch.
            let len = (CHUNK + page as u64).min(src.size() - at) as usize;
            let Ok(b) = src.read_vec(at, len) else {
                continue;
            };
            for o in (0..b.len().min(CHUNK as usize)).step_by(log::PAGE) {
                if let Some(order) = log::sequence(&b[o..]) {
                    log_pages.push((order, at + o as u64));
                }
            }
            for o in (0..b.len().min(CHUNK as usize)).step_by(vol.cluster as usize) {
                let p = &b[o..(o + page).min(b.len())];
                if p.len() < 0x58 {
                    break;
                }
                let (clock, dir) = (u64_(p, 16), u64_(p, 0x48));
                if !p.starts_with(b"MSB+") || dir < ROOT {
                    continue;
                }
                let (level, rows) = node(p, head(p));
                if level != 0 {
                    continue;
                }
                for r in rows {
                    match item(r.key, r.value) {
                        Some(Item::File(name)) => {
                            let created = u64_(r.value, 0x28);
                            if known.contains(&(dir, name.as_str(), created)) {
                                continue;
                            }
                            let e = old.entry((dir, name, created)).or_default();
                            if e.1.is_empty() || e.0 < clock {
                                *e = (clock, r.value.to_vec());
                            }
                        }
                        Some(Item::Dir(name, id)) => {
                            let e = old_dirs.entry(id).or_insert((dir, name.clone(), clock));
                            if e.2 < clock {
                                *e = (dir, name, clock);
                            }
                        }
                        None => {}
                    }
                }
                for r in leftovers(p, head(p)) {
                    if let Some(Item::File(name)) = item(r.key, r.value) {
                        let created = u64_(r.value, 0x28);
                        // It may be an early record of a file renamed since.
                        if !live_since.contains(&(created, size_of_row(r.value)))
                            && !known.contains(&(dir, name.as_str(), created))
                        {
                            let e = loose.entry((dir, name, created)).or_default();
                            if e.1.is_empty() || e.0 < clock {
                                *e = (clock, r.value.to_vec());
                            }
                        }
                    }
                }
            }
        }
    }
    // The log knows files as they were when they were deleted; a page may be
    // from before their contents were written.
    let (logged, folders) = log::replay(&vol, log_pages, &|| opts.cancelled());
    for (id, dir, name) in folders {
        old_dirs.entry(id).or_insert((dir, name, 0));
    }
    let logged: BTreeMap<(u64, String, u64), File> = logged
        .into_iter()
        .filter(|(dir, name, f)| !known.contains(&(*dir, name.as_str(), f.created)))
        .map(|(dir, name, f)| ((dir, name, f.created), f))
        .collect();
    let ends: HashSet<(u64, u64)> = logged.values().map(|f| (f.created, f.size)).collect();
    old.retain(|k, _| !logged.contains_key(k));
    loose.retain(|k, v| !logged.contains_key(k) && !ends.contains(&(k.2, size_of_row(&v.1))));
    let proper: HashSet<(u64, u64)> = old.iter().map(|(k, v)| (k.2, size_of_row(&v.1))).collect();
    loose.retain(|k, v| !old.contains_key(k) && !proper.contains(&(k.2, size_of_row(&v.1))));
    let extra: HashSet<(u64, String, u64)> = loose.keys().cloned().collect();
    old.extend(loose);

    // ---- listing
    let mut used: Vec<(u64, u64)> = live
        .iter()
        .flat_map(|l| &l.2.runs)
        .filter_map(|r| Some((vol.block(r.address)?, r.count)))
        .collect();
    used.sort_unstable();
    let mut out = Vec::new();
    let mut gone: Vec<_> = old
        .into_iter()
        .map(|(k, (_, v))| (k, vol.file(&v), false))
        .chain(logged.into_iter().map(|(k, f)| (k, f, true)))
        .collect();
    gone.sort_by(|a, b| a.0.cmp(&b.0));
    for ((dir, name, created), f, from_log) in gone {
        let extra = extra.contains(&(dir, name.clone(), created));
        if same.contains(&f.same()) {
            continue;
        }
        let mut e = entry(&vol, path(&dirs, &old_dirs, dir, &name), name, &f);
        if e.chance != Chance::Unknown && e.resident.is_none() {
            // Space another file has taken since.
            let (mut lost, mut all) = (0, 0);
            for r in &f.runs {
                all += r.count;
                let Some(start) = vol.block(r.address) else {
                    continue;
                };
                // Files may share blocks, so look a little further back.
                let i = used.partition_point(|u| u.0 < start + r.count);
                let taken = used[..i]
                    .iter()
                    .rev()
                    .take(64)
                    .filter(|u| u.0 + u.1 > start)
                    .map(|u| (u.0 + u.1).min(start + r.count) - u.0.max(start))
                    .max();
                lost += taken.unwrap_or(0);
            }
            e.intact_percent = crate::undelete::percent(all - lost.min(all), all);
            e.chance = Chance::from_percent(e.intact_percent);
        }
        if !from_log && f.resident.is_none() && f.valid < f.size {
            e.intact_percent = e
                .intact_percent
                .min(crate::undelete::percent(f.valid, f.size));
            e.chance = Chance::from_percent(e.intact_percent);
            e.note = Some(format!(
                "this record is from when only {} of {} bytes were written; the rest comes back as zeros",
                f.valid, f.size
            ));
        }
        if extra && e.note.is_none() {
            e.note = Some("from a leftover record; check that the file opens".into());
        }
        out.push(e);
    }
    if opts.include_live {
        for (dir, name, f) in live {
            let p = path(&dirs, &old_dirs, dir, &name);
            let mut e = entry(&vol, p, name, &f);
            e.deleted = false;
            out.push(e);
        }
    }
    Ok((label, out))
}

fn entry(vol: &Vol, path: String, name: String, f: &File) -> Entry {
    let mut e = Entry::new("ReFS", path, name);
    e.size = f.size;
    e.created = unix(f.created);
    e.modified = unix(f.modified);
    (e.intact_percent, e.chance) = (100, Chance::Excellent);
    if f.size == 0 {
        return e;
    }
    if let Some(r) = &f.resident {
        e.resident = Some(r.clone());
    } else if let Some(x) = vol.extents(f).filter(|_| f.found) {
        e.extents = x;
    } else {
        (e.intact_percent, e.chance) = (0, Chance::Unknown);
        e.note = Some("the list of its blocks is damaged".into());
    }
    if f.attributes & 0x4000 != 0 {
        e.note = Some("encrypted by Windows (EFS); readable only with the owner's key".into());
    } else if f.attributes & 0x800 != 0 {
        e.note = Some("compressed by Windows; comes back in its compressed form".into());
    }
    e
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn container_that_lies_nowhere() {
        let src = rx_media::MemSource {
            name: "m".into(),
            data: vec![],
        };
        let vol = Vol {
            src: &src,
            cluster: 4096,
            per: 16384,
            containers: HashMap::from([(0, u64::MAX), (1, 7)]),
        };
        assert_eq!(vol.block(5), None);
        assert_eq!(vol.block(2 * 16384 + 5), Some(12));
    }

    #[test]
    fn page_that_leads_to_itself() {
        // Every one of its 64 rows leads to cluster 0, where it is.
        let mut b = vec![0u8; 4096];
        b[..4].copy_from_slice(b"MSB+");
        b[0x50] = 0x10;
        let head = 0x60;
        (b[head + 12], b[head + 16], b[head + 20]) = (1, 0x40, 64);
        for i in 0..64 {
            b[head + 0x40 + i * 4..][..2].copy_from_slice(&0x200u16.to_le_bytes());
        }
        let e = head + 0x200;
        (b[e + 4], b[e + 10], b[e + 12]) = (16, 16, 32);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let src = rx_media::MemSource {
                name: "m".into(),
                data: b,
            };
            let vol = Vol {
                src: &src,
                cluster: 4096,
                per: 16384,
                containers: HashMap::new(),
            };
            let _ = tx.send(vol.table([0; 4], true, &mut |_| {}).map(|r| r.len()));
        });
        assert_eq!(
            rx.recv_timeout(std::time::Duration::from_secs(10)),
            Ok(Some(0))
        );
    }
}
