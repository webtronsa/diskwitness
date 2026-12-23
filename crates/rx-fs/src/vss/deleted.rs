//! Shadow copies that were deleted, for example by ransomware.
//!
//! Windows only empties their entries in the catalog and deletes the files
//! they are kept in. Until that space is used again, everything is still
//! there: a header, a list of blocks, and the blocks. This finds them, puts
//! the copies together, and works out what can no longer be trusted:
//!
//! - space of the copy that holds something else by now,
//! - parts of the volume that changed after the copy was deleted, when nobody
//!   kept their old contents,
//! - missing parts of the list.
//!
//! The volume's own file table tells the first two. Every file record has the
//! number of its last change, counted over the whole volume, and so has the
//! record of the copy's own file: what has a higher number came after.

use super::*;
use crate::ntfs::{decode_runs, fixup};
use crate::undelete::{percent, utf16, utf16_bytes};
use std::collections::BTreeMap;

/// Copies put together in one volume, newest first. Windows keeps 64 at most
/// for shared folders.
const COPIES: usize = 128;
/// Records of shadow copies looked at in one volume.
const RECORDS: usize = 1 << 20;
/// Blocks of lists read for one volume.
const LISTS: usize = 2 * MOST / 512;
/// Pieces of lists without their beginning that are matched up.
const PIECES: usize = 1024;
/// Where the first blocks of these are inside a copy.
const LIST_AT: u64 = BLOCK;
const RANGES_AT: u64 = 2 * BLOCK;
/// Entries in one block of a list.
const ENTRIES: u64 = (BLOCK - 128) / 32;
const FIRST_USER_RECORD: u64 = 24;

/// Start and end of areas, in order and not touching.
pub(super) type Spans = Vec<(u64, u64)>;

fn merge(mut v: Spans) -> Spans {
    v.sort_unstable();
    let mut out: Spans = Vec::new();
    for (a, b) in v {
        match out.last_mut() {
            Some(l) if a <= l.1 => l.1 = l.1.max(b),
            _ => out.push((a, b)),
        }
    }
    out
}

pub(super) fn hit(v: &[(u64, u64)], from: u64, to: u64) -> bool {
    let i = v.partition_point(|s| s.1 <= from);
    v.get(i).is_some_and(|s| s.0 < to)
}

/// What is no longer there of one deleted copy.
#[derive(Default)]
pub(super) struct Loss {
    /// Kept blocks whose space was used again: which 512-byte parts.
    reused: HashMap<u64, u32>,
    /// Areas that changed when no copy was looking, as the next copy (or the
    /// volume) has them.
    changed: Spans,
    /// Records of files from after this copy, by block: place inside it.
    newer: HashMap<u64, Vec<u64>>,
    /// Old files whose contents were in such a record.
    small: u64,
    /// Missing or damaged parts of the list.
    list: u64,
    /// Files that may have changed after the copy was deleted.
    doubtful: u64,
    /// Files whose record was used again after that.
    replaced: u64,
    /// There is nothing to check the above with.
    unchecked: bool,
    guessed_time: bool,
}

impl Loss {
    pub(super) fn reused(&self, at: u64, skip: u64, len: u64) -> bool {
        self.reused.get(&at).is_some_and(|parts| {
            (skip / 512..(skip + len).div_ceil(512).min(32)).any(|i| parts >> i & 1 != 0)
        })
    }
    pub(super) fn changed(&self, at: u64, len: u64) -> bool {
        hit(&self.changed, at, at + len)
    }
    pub(super) fn newer(&self, block: u64) -> &[u64] {
        self.newer
            .get(&block)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }
}

/// A deleted copy, ready to be shown.
pub(super) struct Rebuilt {
    /// This one, then the later deleted ones it needs.
    pub chain: Vec<Arc<Store>>,
    /// The list of the live copy that follows them.
    pub next: Option<u64>,
    pub tables: Arc<Spans>,
    pub complete: u8,
    pub note: Option<String>,
}

/// A volume with a view over it.
struct Seen<'a> {
    vol: &'a dyn BlockSource,
    view: &'a View,
}

impl BlockSource for Seen<'_> {
    fn size(&self) -> u64 {
        self.vol.size()
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> rx_media::Result<()> {
        self.view.read(offset, buf, &|o, b| self.vol.read_at(o, b))
    }
    fn describe(&self) -> String {
        self.vol.describe()
    }
}

/// A file record, as far as it matters here.
#[derive(Default)]
struct Record {
    no: u64,
    /// Where it is in the volume.
    at: u64,
    /// Number of its last change.
    lsn: u64,
    seq: u16,
    used: bool,
    dir: bool,
    /// It goes on from this record.
    base: Option<u64>,
    created: u64,
    /// Contents or properties changed.
    changed: u64,
    parent: u64,
    name: String,
    /// The contents are in the record itself.
    inside: bool,
    /// All areas it uses.
    spans: Vec<(u64, u64)>,
    /// Those of its unnamed contents, in order: place and length.
    data: Vec<(u64, u64)>,
}

impl Record {
    /// The file of a shadow copy is named after the copy and the service.
    fn is_store(&self) -> bool {
        let rest = self.name.get(38..).unwrap_or_default();
        rest.to_ascii_lowercase().starts_with("{3808876b-")
    }
}

/// The file table of an NTFS volume.
struct Table<'a> {
    src: &'a dyn BlockSource,
    cluster: u64,
    record: u64,
    data: Vec<(u64, u64)>,
}

impl<'a> Table<'a> {
    fn open(src: &'a dyn BlockSource) -> Option<Self> {
        let boot = src.read_full(0, 512).ok()?;
        if boot[3..11] != *b"NTFS    " {
            return None;
        }
        let per = match boot[13] {
            v if v > 0x80 => 1u64.checked_shl(256 - v as u32)?,
            v => v as u64,
        };
        let cluster = per.checked_mul(le16(&boot, 11) as u64)?;
        let record = match boot[0x40] as i8 {
            n if n > 0 => n as u64 * cluster,
            n => 1u64.checked_shl(-(n as i32) as u32)?,
        };
        let sane = |v: u64, most| v.is_power_of_two() && (512..=most).contains(&v);
        if !sane(cluster, 1 << 21) || !sane(record, BLOCK) {
            return None;
        }
        let at = le64(&boot, 0x30)
            .checked_mul(cluster)
            .filter(|&at| at < src.size())?;
        let mut t = Table {
            src,
            cluster,
            record,
            data: vec![(at, record)],
        };
        t.data = t.get(0)?.data;
        // A table in many pieces goes on in other records.
        for no in 1..64 {
            if let Some(r) = t.get(no).filter(|r| r.base == Some(0)) {
                t.data.extend(r.data);
            }
        }
        Some(t)
    }

    fn get(&self, no: u64) -> Option<Record> {
        let mut byte = no.checked_mul(self.record)?;
        for &(at, len) in &self.data {
            if byte < len {
                let mut b = self.src.read_full(at + byte, self.record as usize).ok()?;
                return fixup(&mut b).then(|| self.parse(&b, no, at + byte));
            }
            byte -= len;
        }
        None
    }

    fn walk(&self, each: &mut dyn FnMut(Record)) {
        let (mut no, mut read) = (0, 0);
        for &(at, len) in &self.data {
            let mut pos = 0;
            // No table is larger than its volume.
            while pos < len && read < self.src.size() {
                let n = (len - pos).min(1 << 20);
                let mut b = self.src.read_vec(at + pos, n as usize).unwrap_or_default();
                for (i, r) in b.chunks_exact_mut(self.record as usize).enumerate() {
                    let i = i as u64;
                    if fixup(r) {
                        each(self.parse(r, no + i, at + pos + i * self.record));
                    }
                }
                no += n / self.record;
                pos += n;
                read += n;
            }
        }
    }

    fn parse(&self, b: &[u8], no: u64, at: u64) -> Record {
        let flags = le16(b, 22);
        let base = le64(b, 32);
        let mut r = Record {
            no,
            at,
            lsn: le64(b, 8),
            seq: le16(b, 16),
            used: flags & 1 != 0,
            dir: flags & 2 != 0,
            base: (base != 0).then_some(base & 0xFFFF_FFFF_FFFF),
            ..Default::default()
        };
        let end = (le32(b, 24) as usize).min(b.len());
        let mut o = le16(b, 20) as usize;
        while o + 24 <= end {
            let (kind, len) = (le32(b, o), le32(b, o + 4) as usize);
            if kind == u32::MAX || len < 24 || len > end - o {
                break;
            }
            let a = &b[o..o + len];
            o += len;
            if a[8] != 0 {
                if a.len() >= 0x40 {
                    let runs = a.get(le16(a, 0x20) as usize..).unwrap_or_default();
                    self.runs(runs, kind == 0x80 && a[9] == 0, &mut r);
                }
                continue;
            }
            let v = (a.get(le16(a, 20) as usize..))
                .and_then(|v| v.get(..le32(a, 16) as usize))
                .unwrap_or_default();
            match kind {
                0x10 if v.len() >= 32 => r.changed = le64(v, 8).max(le64(v, 16)),
                0x30 if v.len() >= 0x42 => {
                    let n = &v[0x42..];
                    let n = &n[..n.len().min(v[0x40] as usize * 2)];
                    // The short name comes as a second one.
                    if n.len() / 2 > r.name.len() || r.name.is_empty() {
                        r.name = utf16(&utf16_bytes(n));
                    }
                    r.parent = le64(v, 0) & 0xFFFF_FFFF_FFFF;
                    r.created = le64(v, 8);
                }
                0x80 if a[9] == 0 => r.inside = true,
                _ => {}
            }
        }
        r
    }

    fn runs(&self, b: &[u8], main: bool, r: &mut Record) {
        let size = self.src.size();
        for run in decode_runs(b) {
            let Some(lcn) = run.lcn else { continue };
            let Some(at) = lcn.checked_mul(self.cluster).filter(|&a| a < size) else {
                break;
            };
            let len = run.len.saturating_mul(self.cluster).min(size - at);
            if len > 0 {
                r.spans.push((at, at + len));
                if main {
                    r.data.push((at, len));
                }
            }
        }
    }
}

/// Which clusters of a volume are in use.
struct Bits<'a> {
    src: &'a dyn BlockSource,
    cluster: u64,
    data: Vec<(u64, u64)>,
    /// The part read last.
    at: u64,
    part: Vec<u8>,
}

impl<'a> Bits<'a> {
    fn open(t: &Table<'a>) -> Option<Self> {
        let data = t.get(6)?.data;
        (!data.is_empty()).then_some(Bits {
            src: t.src,
            cluster: t.cluster,
            data,
            at: u64::MAX,
            part: vec![],
        })
    }

    /// Whether the cluster at this place is in use, also if that is unknown.
    fn used(&mut self, place: u64) -> bool {
        const PART: u64 = 1 << 16;
        let bit = place / self.cluster;
        let at = bit / 8 / PART * PART;
        if self.at != at {
            self.at = at;
            self.part.clear();
            let mut skip = at;
            for &(start, len) in &self.data {
                let left = PART - self.part.len() as u64;
                if skip < len && left > 0 {
                    let n = (len - skip).min(left) as usize;
                    match self.src.read_full(start + skip, n) {
                        Ok(b) => self.part.extend(b),
                        Err(_) => break,
                    }
                }
                skip = skip.saturating_sub(len);
            }
        }
        (self.part.get((bit / 8 - at) as usize)).is_none_or(|b| b >> (bit % 8) & 1 != 0)
    }
}

struct Piece {
    kind: u32,
    /// Its place inside the copy it belongs to.
    inside: u64,
    next: u64,
}

/// Every block of shadow copy records in the volume, by place.
fn pieces(vol: &dyn BlockSource, progress: &mut dyn FnMut(u64)) -> BTreeMap<u64, Piece> {
    const PART: u64 = 1 << 22;
    let size = vol.size();
    let mut out = BTreeMap::new();
    let mut look = |at: u64, b: &[u8]| {
        if b.len() < 48 || b[..16] != ID || le64(b, 32) != at || out.len() >= RECORDS {
            return;
        }
        let p = Piece {
            kind: le32(b, 20),
            inside: le64(b, 24),
            next: le64(b, 40),
        };
        if (2..=6).contains(&p.kind) && p.inside.is_multiple_of(BLOCK) && p.inside < size {
            out.insert(at, p);
        }
    };
    let mut at = 0;
    while at < size {
        if let Ok(b) = vol.read_vec(at, PART as usize) {
            for (i, b) in b.chunks(BLOCK as usize).enumerate() {
                look(at + i as u64 * BLOCK, b);
            }
        } else {
            // Something here cannot be read; the rest may be.
            for at in (at..size.min(at + PART)).step_by(BLOCK as usize) {
                look(at, &vol.read_vec(at, 48).unwrap_or_default());
            }
        }
        at += PART;
        progress(at.min(size));
    }
    out
}

/// Blocks of one kind that follow each other, and whether the end is there.
fn follow(all: &BTreeMap<u64, Piece>, kind: u32) -> Vec<(Vec<u64>, bool)> {
    let is = |at: u64| all.get(&at).filter(|p| p.kind == kind);
    let of_kind = || all.iter().filter(move |(_, p)| p.kind == kind);
    let later: HashSet<u64> = of_kind()
        .filter(|(at, p)| p.next != **at && is(p.next).is_some())
        .map(|(_, p)| p.next)
        .collect();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for (&first, _) in of_kind().filter(|(at, _)| !later.contains(*at)) {
        let (mut at, mut run) = (first, Vec::new());
        while let Some(p) = is(at).filter(|_| seen.insert(at)) {
            run.push(at);
            at = p.next;
        }
        out.push((run, at == 0));
    }
    out
}

/// A block of records, if it is still what it was.
fn block(vol: &dyn BlockSource, at: u64) -> Option<Vec<u8>> {
    vol.read_full(at, BLOCK as usize).ok()
}

/// A copy being put together.
struct Draft {
    /// Where its header is or was.
    head: Option<u64>,
    /// Pieces of its list: place inside the copy, blocks, end is there.
    list: Vec<(u64, Vec<u64>, bool)>,
}

/// What the file table says about the file of a copy.
struct File {
    no: u64,
    name: String,
    created: u64,
    /// Number of its last change if it is deleted: that was the deletion.
    deleted: Option<u64>,
    spans: Vec<(u64, u64)>,
}

/// A deleted file and the space it used.
struct Gone {
    lsn: u64,
    changed: u64,
    spans: Vec<(u64, u64)>,
}

/// Finds the deleted copies of a volume, oldest first.
pub(super) fn find(
    vol: &dyn BlockSource,
    live: Vec<Arc<Store>>,
    progress: &mut dyn FnMut(u64),
) -> Vec<Rebuilt> {
    let all = pieces(vol, progress);
    if !all.values().any(|p| p.kind == 3) {
        return vec![];
    }

    // What the volume knows about them.
    let table = Table::open(vol);
    let (mut files, mut gone) = (Vec::new(), Vec::new());
    if let Some(t) = &table {
        t.walk(&mut |r| {
            if r.is_store() {
                if !r.spans.is_empty() {
                    files.push(File {
                        no: r.no,
                        name: r.name,
                        created: r.created,
                        deleted: (!r.used).then_some(r.lsn),
                        spans: r.spans,
                    });
                }
            } else if !r.used && !r.spans.is_empty() {
                gone.push(Gone {
                    lsn: r.lsn,
                    changed: r.changed.max(r.created),
                    spans: r.spans,
                });
            }
        });
    }
    let tables: Arc<Spans> = Arc::new(merge(
        table
            .iter()
            .flat_map(|t| t.data.iter().map(|d| (d.0, d.0 + d.1)))
            .collect(),
    ));

    let drafts = drafts(vol, &all, &files, &live);
    let mut stores = Vec::new();
    let old = catalog(vol, &all);
    let mut budget = LISTS;
    for d in drafts {
        stores.push(build(vol, d, &files, &old, &mut budget));
    }
    stores.sort_by_key(|(s, _)| (s.time, s.list));
    let stores = stores.split_off(stores.len().saturating_sub(COPIES));

    // From the newest to the oldest, as each one builds on the later ones.
    let next_live = |time: u64| live.iter().position(|l| l.time > time);
    let mut bits = table.as_ref().and_then(Bits::open);
    // Space that belongs to files of copies is only lost where they use it.
    let own = files.iter().filter(|f| f.deleted.is_none());
    let own = merge(own.flat_map(|f| f.spans.iter().copied()).collect());
    let mut taken: HashSet<u64> = live.iter().flat_map(|l| kept(l)).collect();
    let heads: HashSet<u64> = (stores.iter().map(|(s, _)| s.head))
        .chain(live.iter().map(|l| l.head))
        .collect();
    let mut done: Vec<Arc<Store>> = Vec::new();
    let mut later = u64::MAX;
    for (mut s, lists) in stores.into_iter().rev() {
        let file = files.iter().find(|f| f.spans[0].0 == s.head);
        let next = next_live(s.time);
        let ahead: Vec<Arc<Store>> = done
            .iter()
            .rev()
            .filter(|d| next_live(d.time) == next)
            .chain(next.iter().flat_map(|&n| &live[n..]))
            .cloned()
            .collect();
        s.loss.unchecked = bits.is_none();

        // Has its space been used for something else?
        let over = merge(
            gone.iter()
                .filter(|g| match file.map(|f| f.deleted) {
                    Some(Some(lsn)) => g.lsn > lsn,
                    Some(None) => false,
                    None => g.changed > s.time,
                })
                .flat_map(|g| g.spans.iter().copied())
                .collect(),
        );
        let mut parts = |at: u64| -> u32 {
            if taken.contains(&at) {
                return u32::MAX;
            }
            let mut m = 0;
            for i in 0..32 {
                let p = at + i * 512;
                let used = bits.as_mut().is_some_and(|b| b.used(p)) && !hit(&own, p, p + 512);
                if used || hit(&over, p, p + 512) {
                    m |= 1 << i;
                }
            }
            m
        };
        s.loss.list += lists.iter().filter(|&&at| parts(at) != 0).count() as u64;
        let kept = kept(&s);
        for &at in &kept {
            let m = if all.contains_key(&at) {
                u32::MAX
            } else {
                parts(at)
            };
            if m != 0 {
                s.loss.reused.insert(at, m);
            }
        }
        taken.extend(kept);
        taken.extend(lists);

        // Was there another one before the next, of which no list is left?
        let next_time = next.map_or(u64::MAX, |n| live[n].time).min(later);
        let known = |f: &File| heads.contains(&f.spans[0].0);
        if (files.iter()).any(|f| f.created > s.time && f.created < next_time && !known(f)) {
            s.loss.list += 1;
        }
        later = s.time;

        let view = View {
            stores: ahead,
            tables: tables.clone(),
            ..Default::default()
        };
        changes(&mut s, file, &Seen { vol, view: &view });
        done.push(Arc::new(s));
    }
    done.reverse();

    (0..done.len())
        .map(|i| {
            let next = next_live(done[i].time);
            let chain: Vec<Arc<Store>> = done[i..]
                .iter()
                .take_while(|d| next_live(d.time) == next)
                .cloned()
                .collect();
            let deleted = chain.len();
            let view = View {
                stores: chain
                    .iter()
                    .chain(next.iter().flat_map(|&n| &live[n..]))
                    .cloned()
                    .collect(),
                tables: tables.clone(),
                ..Default::default()
            };
            let (complete, note) = judge(vol, &view, deleted);
            Rebuilt {
                chain,
                next: next.map(|n| live[n].list),
                tables: tables.clone(),
                complete,
                note,
            }
        })
        .collect()
}

/// Where a copy keeps its blocks, in order.
fn kept(s: &Store) -> Vec<u64> {
    let mut v: Vec<u64> = Vec::new();
    for b in s.blocks.values() {
        if let Some(Base::Kept(at)) = b.base {
            v.push(at);
        }
        v.extend(b.own.iter().map(|o| o.0));
    }
    v.sort_unstable();
    v
}

/// Sort the pieces of lists by the copy they belong to.
fn drafts(
    vol: &dyn BlockSource,
    all: &BTreeMap<u64, Piece>,
    files: &[File],
    live: &[Arc<Store>],
) -> Vec<Draft> {
    // Areas of each copy: place in the volume, inside the copy, size.
    let mut areas: Vec<(u64, u64, u64, u64)> = Vec::new();
    for (run, _) in follow(all, 5) {
        let Some(head) = run[0]
            .checked_sub(RANGES_AT)
            .filter(|_| all[&run[0]].inside == RANGES_AT)
        else {
            continue;
        };
        for b in run.iter().take(LISTS).filter_map(|&at| block(vol, at)) {
            for e in b[128..].as_chunks::<24>().0 {
                let (at, inside, len) = (le64(e, 0), le64(e, 8), le64(e, 16));
                if len > 0 && at < vol.size() && areas.len() < RECORDS {
                    areas.push((head, at, inside, len));
                }
            }
        }
    }
    for f in files {
        let mut inside = 0;
        for &(from, to) in &f.spans {
            areas.push((f.spans[0].0, from, inside, to - from));
            inside += to - from;
        }
    }
    let mut loose = 0;
    let mut home = |at: u64| -> Option<u64> {
        let inside = all[&at].inside;
        let head = at.checked_sub(inside)?;
        if inside == LIST_AT || all.get(&head).is_some_and(|p| p.kind == 4) {
            return Some(head);
        }
        loose += 1;
        if loose > PIECES {
            return None;
        }
        areas
            .iter()
            .find(|a| at >= a.1 && at - a.1 < a.3 && inside.checked_sub(a.2) == Some(at - a.1))
            .map(|a| a.0)
    };
    let mut known: BTreeMap<u64, Draft> = BTreeMap::new();
    let mut lost = Vec::new();
    for (run, end) in follow(all, 3) {
        if live.iter().any(|l| run.contains(&l.list)) {
            continue;
        }
        let head = home(run[0]);
        if head.is_some_and(|h| live.iter().any(|l| l.head == h)) {
            continue;
        }
        let part = (all[&run[0]].inside, run, end);
        match head {
            Some(h) => known
                .entry(h)
                .or_insert(Draft { head, list: vec![] })
                .list
                .push(part),
            None => lost.push(Draft {
                head: None,
                list: vec![part],
            }),
        }
    }
    let mut out: Vec<Draft> = known.into_values().chain(lost).collect();
    // Those with a beginning matter more than loose pieces.
    out.sort_by_key(|d| d.head.is_none());
    out.truncate(4 * COPIES);
    out
}

/// Entries of a catalog that was moved or cut off, but not emptied.
fn catalog(vol: &dyn BlockSource, all: &BTreeMap<u64, Piece>) -> Catalog {
    let mut c = Catalog::default();
    let blocks = all.iter().filter(|(_, p)| p.kind == 2).take(1024);
    for b in blocks.filter_map(|(&at, _)| block(vol, at)) {
        c.add(&b);
    }
    c
}

/// Read the list of a copy and find out when it was made. Also returns where
/// the blocks of the list are.
fn build(
    vol: &dyn BlockSource,
    mut d: Draft,
    files: &[File],
    old: &Catalog,
    budget: &mut usize,
) -> (Store, Vec<u64>) {
    let size = vol.size();
    d.list.sort_by_key(|p| p.0);
    let mut s = Store {
        list: d.list[0].1[0],
        // Nothing can be here, so nothing is taken for its header.
        head: d.head.unwrap_or(u64::MAX),
        size,
        ..Default::default()
    };
    s.loss.list += (d.list[0].0 != LIST_AT) as u64;
    let (mut list, mut blocks) = (List::default(), Vec::new());
    for (_, run, end) in d.list {
        s.loss.list += !end as u64;
        for at in run {
            if *budget == 0 {
                s.loss.list += 1;
                break;
            }
            *budget -= 1;
            match block(vol, at) {
                Some(b) => s.loss.list += !list.add(&b, Some(size)) as u64,
                None => s.loss.list += 1,
            }
            blocks.push(at);
        }
    }
    s.blocks = list.map;

    let entry = old.about.iter().find(|a| {
        let place = old.places.get(&a.0);
        place.is_some_and(|p| p.0 == s.list || p.1 == s.head)
    });
    let file = files.iter().find(|f| f.spans[0].0 == s.head);
    let id = own_id(vol, s.head);
    if let Some((key, size, time, _)) = entry {
        (s.id, s.size, s.time) = (guid(key), *size, *time);
    } else if let Some(f) = file {
        s.id = f.name.get(1..37).unwrap_or_default().to_uppercase();
        s.time = f.created;
    } else {
        s.id = "unknown".into();
        s.time = newest_record(vol, &kept(&s));
        s.loss.guessed_time = true;
    }
    if let Some(id) = id {
        s.id = id;
    }
    (s, blocks)
}

/// The last change in the file records a copy kept: it was made after that.
fn newest_record(vol: &dyn BlockSource, kept: &[u64]) -> u64 {
    // From 2000 to 2100.
    const SANE: std::ops::Range<u64> = 125_911_584_000_000_000..157_468_320_000_000_000;
    let t = Table {
        src: vol,
        cluster: 512,
        record: 1024,
        data: vec![],
    };
    let mut newest = 0;
    for mut b in kept.iter().take(1 << 14).filter_map(|&at| block(vol, at)) {
        for r in b.as_chunks_mut::<1024>().0 {
            if fixup(r) {
                let time = t.parse(r, 0, 0).changed;
                if SANE.contains(&time) {
                    newest = newest.max(time);
                }
            }
        }
    }
    newest
}

/// Find what changed after `s` was deleted and before the next copy was made.
/// `then` is the volume as that next copy has it, or as it is now.
fn changes(s: &mut Store, file: Option<&File>, then: &Seen) {
    let Some(t) = Table::open(then) else {
        s.loss.unchecked = true;
        return;
    };
    let listed = s.loss.list == 0;
    let own = |r: &Record| r.is_store() && r.spans.first().is_some_and(|x| x.0 == s.head);
    let now = file.and_then(|f| t.get(f.no));
    // It still existed when the next one was made, so nothing was missed.
    let covered = |used: bool| used && listed && !then.view.stores.is_empty();
    if covered(now.is_some_and(|r| own(&r) && r.used)) {
        return;
    }
    let mut lsn = None;
    let mut exists = false;
    let mut folder = None;
    let mut after = Vec::new();
    let mut more: HashMap<u64, Spans> = HashMap::new();
    t.walk(&mut |r| {
        if own(&r) {
            exists = r.used;
            lsn = (!r.used).then_some(r.lsn);
        } else if r.dir && r.parent == 5 && r.name == "System Volume Information" {
            // Deleting the copy's file changed this folder.
            folder = Some(r.changed);
        } else if let Some(base) = r.base {
            more.entry(base).or_default().extend(r.spans);
        // Windows keeps its own logs in some of the first records.
        } else if !r.dir
            && r.no >= FIRST_USER_RECORD
            && !r.is_store()
            && !(r.no < 64 && r.name.starts_with('$'))
            && r.changed.max(r.created) > s.time
        {
            after.push(r);
        }
    });
    if covered(exists) {
        return;
    }
    let folder = folder.filter(|&f| f > s.time && !exists);
    let mut changed = Vec::new();
    for r in after {
        let late = folder.is_some_and(|f| r.changed.max(r.created) > f);
        let last = lsn.is_some_and(|l| r.lsn > l);
        if !(late || !listed || (r.used && last)) {
            s.loss.doubtful += (lsn.is_none() || last) as u64;
            continue;
        }
        let new = r.created > s.time;
        if new || r.inside {
            let (block, inside) = (r.at / BLOCK * BLOCK, r.at % BLOCK);
            s.loss.newer.entry(block).or_default().push(inside);
            s.loss.small += !new as u64;
            s.loss.replaced += (new && r.seq > 1) as u64;
        }
        changed.extend(r.spans);
        changed.extend(more.remove(&r.no).unwrap_or_default());
    }
    s.loss.changed = merge(changed);
}

/// How much is left of the first copy in a view, and what to say about it.
fn judge(vol: &dyn BlockSource, view: &View, deleted: usize) -> (u8, Option<String>) {
    let chain = &view.stores[..deleted];
    let (mut total, mut bad, mut changed) = (0, 0, 0);
    let mut seen: HashSet<u64> = HashSet::new();
    for s in chain {
        for &home in s.blocks.keys().filter(|&&h| seen.insert(h)) {
            total += 1;
            let own = view.stores[0].blocks.get(&home);
            let own = own.is_some_and(|b| {
                b.own
                    .iter()
                    .any(|o| view.stores[0].loss.reused(o.0, 0, BLOCK))
            });
            bad += (own || view.place(home, 0, BLOCK).is_none()) as u64;
        }
    }
    let then = Seen { vol, view };
    let mut bits = Table::open(&then).as_ref().and_then(Bits::open);
    for s in chain {
        for &(from, to) in &s.loss.changed {
            for at in (from / BLOCK * BLOCK..to).step_by(BLOCK as usize) {
                // Space that was free back then does not matter.
                let part = at.max(from);
                let len = to.min(at + BLOCK) - part;
                let used = bits.as_mut().is_none_or(|b| b.used(part));
                if used && view.place(at, part - at, len).is_none() && seen.insert(at) {
                    changed += 1;
                }
            }
        }
    }
    let sum = |f: fn(&Loss) -> u64| chain.iter().map(|s| f(&s.loss)).sum::<u64>();
    let (list, small) = (sum(|l| l.list), sum(|l| l.small));
    let (doubtful, replaced) = (sum(|l| l.doubtful), sum(|l| l.replaced));
    let mut note = Vec::new();
    if bad > 0 {
        note.push(format!("{} of its old data was overwritten", amount(bad)));
    }
    if changed > 0 {
        note.push(format!(
            "{} of the drive changed after it was deleted",
            amount(changed)
        ));
    }
    if small > 0 {
        note.push(format!(
            "{small} small files changed after it was deleted and are left out"
        ));
    }
    if list > 0 {
        note.push("part of its list is missing, so files that changed after it was made may be missing or refused".into());
    }
    if doubtful > 0 {
        note.push(format!(
            "{doubtful} files may have changed after it was deleted; check their contents"
        ));
    }
    if replaced > 0 {
        note.push(format!(
            "{replaced} file records were used again, so some files may not be listed"
        ));
    }
    if chain.iter().any(|s| s.loss.unchecked) {
        note.push("could not check whether its space was used again".into());
    }
    let s = &chain[0];
    if s.time == 0 {
        note.push("its date is unknown".into());
    } else if s.loss.guessed_time {
        note.push("its date is an estimate".into());
    }
    let lost = bad + changed + small + list * ENTRIES;
    let all = total + changed + small + list * ENTRIES;
    let mut left = if all == 0 {
        100
    } else {
        percent(all - lost, all)
    };
    if doubtful + replaced > 0 || chain.iter().any(|s| s.loss.unchecked) {
        left = left.min(99);
    }
    (left, (!note.is_empty()).then(|| note.join("; ")))
}

/// Blocks as a size to read.
fn amount(blocks: u64) -> String {
    let kb = blocks * (BLOCK / 1024);
    if kb < 1024 {
        format!("{kb} KB")
    } else {
        format!("{:.1} MB", kb as f64 / 1024.0)
    }
}

#[cfg(test)]
mod tests;
