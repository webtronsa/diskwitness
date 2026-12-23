//! Windows Volume Shadow Copies read straight from a drive or an image,
//! without Windows. Showing one makes the whole program see that volume as it
//! was when the copy was made; nothing is written.
//!
//! A shadow copy holds the old contents of every 16 KiB block that changed
//! since. A block that did not change until a later copy was made is in that
//! later copy, and one that never changed is still in the volume itself.
//! Follows the format description published by the libvshadow project.
//!
//! Copies that were deleted are looked for by [`search`], see [`deleted`].

mod deleted;

use crate::{filetime_to_unix, le16, le32, le64};
use anyhow::{bail, Context, Result};
use rx_media::overlay::{attach, detach, for_path, Decrypt, Overlay, ReadBelow, Trust};
use rx_media::{BlockSource, FileSource, MediaError, SliceSource};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const ID: [u8; 16] = [
    0x6B, 0x87, 0x08, 0x38, 0x76, 0xC1, 0x48, 0x4E, 0xB7, 0xAE, 0x04, 0x04, 0x6E, 0x6C, 0xC7, 0x52,
];
const BLOCK: u64 = 0x4000;
const HEADER: u64 = 0x1E00;
/// Blocks in one list: enough for a store of 16 TiB.
const MOST: usize = 1 << 22;

#[derive(Debug, Clone, Serialize)]
pub struct Snapshot {
    /// Counted from 1, oldest first, over the whole drive. Deleted copies
    /// come after all others.
    pub number: usize,
    /// Where the volume starts on the drive.
    pub volume: u64,
    pub id: String,
    /// Unix seconds; 0 if not known.
    pub created: i64,
    pub size: u64,
    /// This is what the drive shows now.
    pub shown: bool,
    /// It was deleted, and rebuilt from what is left of it.
    pub deleted: bool,
    /// How much of it is left, in percent.
    pub complete: u8,
    /// What is missing or could not be checked.
    pub note: Option<String>,
}

#[derive(Clone, Copy)]
enum Base {
    /// Kept at this place in the volume.
    Kept(u64),
    /// Moved: the next newer copy knows it under this address.
    Moved(u64),
}

#[derive(Default)]
struct Block {
    base: Option<Base>,
    /// Changes made to the copy itself: place, and which 512-byte parts.
    own: Vec<(u64, u32)>,
}

#[derive(Default)]
struct Store {
    id: String,
    /// As Windows writes it: 100 ns since 1601.
    time: u64,
    size: u64,
    /// Where its list and its header are.
    list: u64,
    head: u64,
    blocks: HashMap<u64, Block>,
    /// What a deleted copy has lost.
    loss: deleted::Loss,
}

fn guid(b: &[u8]) -> String {
    format!(
        "{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{}",
        le32(b, 0),
        le16(b, 4),
        le16(b, 6),
        b[8],
        b[9],
        b[10..16]
            .iter()
            .map(|x| format!("{x:02X}"))
            .collect::<String>()
    )
}

/// Read a chain of blocks of this kind.
fn chain(vol: &dyn BlockSource, mut at: u64, kind: u32) -> Result<Vec<Vec<u8>>> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    while at != 0 && seen.insert(at) && out.len() < MOST / 512 {
        let b = vol.read_vec(at, BLOCK as usize)?;
        if b.len() < BLOCK as usize || b[..16] != ID || le32(&b, 20) != kind {
            bail!("damaged shadow copy records at byte {at}");
        }
        at = le64(&b, 40);
        out.push(b);
    }
    Ok(out)
}

/// The list of what a copy holds, put together block by block.
#[derive(Default)]
struct List {
    map: HashMap<u64, Block>,
    /// From where a block was moved to, back to where it belongs.
    back: HashMap<u64, u64>,
}

impl List {
    /// With the size of the volume, entries that cannot be right are left
    /// out. Returns whether all were right.
    fn add(&mut self, b: &[u8], size: Option<u64>) -> bool {
        let (map, back) = (&mut self.map, &mut self.back);
        let (mut right, mut empty) = (true, 0);
        for d in b[128..].as_chunks::<32>().0 {
            // The limit keeps later sums from overflowing.
            let place = |i| le64(d, i).min(1 << 62);
            let (mut home, relative, at) = (place(0), place(8), place(16));
            let (flags, parts) = (le32(d, 24), le32(d, 28));
            if d.iter().all(|&x| x == 0) {
                empty += 1;
                continue;
            }
            // Lists have no holes; a whole empty cluster was wiped.
            right &= size.is_none() || empty < 128;
            empty = 0;
            if flags & 4 != 0 {
                continue;
            }
            let to = if flags & 3 == 1 { relative } else { at };
            if size.is_some_and(|s| {
                let fits = |p: u64| p.is_multiple_of(BLOCK) && p < s;
                flags > 0xFF || !fits(home) || !fits(to)
            }) {
                right = false;
                continue;
            }
            if flags & 2 != 0 {
                map.entry(home).or_default().own.push((at, parts));
                continue;
            }
            let moved = flags & 1 != 0;
            if let Some(h) = back.remove(&home) {
                home = h;
                if moved && home == relative {
                    // Back where it came from.
                    if let Some(b) = map.get_mut(&home) {
                        b.base = None;
                    }
                    continue;
                }
            }
            map.entry(home).or_default().base = Some(if moved {
                back.insert(relative, home);
                Base::Moved(relative)
            } else {
                Base::Kept(at)
            });
        }
        right
    }
}

fn blocks(vol: &dyn BlockSource, list: u64) -> Result<HashMap<u64, Block>> {
    let mut l = List::default();
    for b in chain(vol, list, 3)? {
        l.add(&b, None);
    }
    Ok(l.map)
}

/// The entries of catalog blocks.
#[derive(Default)]
struct Catalog {
    /// Identifier, volume size, time and order.
    about: Vec<(Vec<u8>, u64, u64, u64)>,
    /// Where the list and the header are.
    places: HashMap<Vec<u8>, (u64, u64)>,
}

impl Catalog {
    fn add(&mut self, b: &[u8]) {
        for e in b[128..].as_chunks::<128>().0 {
            let key = e[16..32].to_vec();
            match le64(e, 0) {
                2 => (self.about).push((key, le64(e, 8), le64(e, 48), le64(e, 32))),
                3 => {
                    self.places.insert(key, (le64(e, 8), le64(e, 32)));
                }
                _ => {}
            }
        }
    }
}

/// Windows shows the copy's own identifier, not that of its file.
fn own_id(vol: &dyn BlockSource, head: u64) -> Option<String> {
    let b = vol.read_vec(head, 176).ok()?;
    (b.len() == 176 && b[..16] == ID && le32(&b, 20) == 4).then(|| guid(&b[144..160]))
}

/// The shadow copies of one volume, oldest first. `lists` also reads what
/// each one holds, which takes longer.
fn stores(vol: &dyn BlockSource, lists: bool) -> Result<Vec<Store>> {
    let h = vol.read_vec(HEADER, 512)?;
    if h.len() < 512 || h[..16] != ID || le32(&h, 20) != 1 || le64(&h, 48) == 0 {
        return Ok(vec![]);
    }
    let mut c = Catalog::default();
    for b in chain(vol, le64(&h, 48), 2)? {
        c.add(&b);
    }
    let Catalog { mut about, places } = c;
    about.sort_by_key(|a| (a.2, a.3));
    let mut out = Vec::new();
    for (key, size, time, _) in about {
        let Some(&(list, head)) = places.get(&key) else {
            continue;
        };
        out.push(Store {
            id: own_id(vol, head).unwrap_or_else(|| guid(&key)),
            time,
            size,
            list,
            head,
            blocks: if lists {
                blocks(vol, list)?
            } else {
                HashMap::new()
            },
            ..Default::default()
        });
    }
    Ok(out)
}

/// A volume as it was: the chosen copy first, then every newer one.
#[derive(Default)]
struct View {
    stores: Vec<Arc<Store>>,
    number: usize,
    /// The unlocked volume this is a copy of, if it is encrypted.
    under: Option<Arc<dyn Decrypt>>,
    tables: Arc<deleted::Tables>,
}

/// Where a part of a block is now.
struct Place {
    at: u64,
    /// File records in it that are newer than the copy.
    newer: Vec<u64>,
    /// It may have been used for something else in between.
    unsure: bool,
}

impl View {
    fn below(&self, at: u64, buf: &mut [u8], disk: ReadBelow) -> rx_media::Result<()> {
        match &self.under {
            Some(u) => u.read(at, buf, disk),
            None => disk(at, buf),
        }
    }
    /// Where a part of the file table is lost, a later copy or the volume may
    /// still have a record that did not change in between.
    /// `trust` calls that part lost all the same.
    fn later_records(&self, home: u64, skip: u64, buf: &mut [u8], disk: ReadBelow) {
        let (size, end) = (self.tables.record, skip + buf.len() as u64);
        let Some(first) = self.stores.first().filter(|_| size > 0) else {
            return;
        };
        let own = first.blocks.get(&home).is_some_and(|b| !b.own.is_empty());
        for at in (skip / size * size..end).step_by(size as usize) {
            if !self.tables.has(home + at, size) {
                continue;
            }
            for n in own as usize..=self.stores.len() {
                let Some(p) = Self::place_in(&self.stores[n..], home, at, size) else {
                    continue;
                };
                let mut b = vec![0; size as usize];
                if self.below(p.at.saturating_add(at), &mut b, disk).is_err() {
                    continue;
                }
                let fits = if n == 0 {
                    Some(!p.newer.contains(&at))
                } else {
                    deleted::was_so(&b, first.time)
                };
                if fits == Some(true) {
                    let (from, to) = (at.max(skip), (at + size).min(end));
                    buf[(from - skip) as usize..(to - skip) as usize]
                        .copy_from_slice(&b[(from - at) as usize..(to - at) as usize]);
                }
                // Even later ones are no older.
                if fits.is_some() {
                    break;
                }
            }
        }
    }
    /// `None`: the old contents are lost.
    fn place(&self, home: u64, skip: u64, len: u64) -> Option<Place> {
        Self::place_in(&self.stores, home, skip, len)
    }
    fn place_in(stores: &[Arc<Store>], home: u64, skip: u64, len: u64) -> Option<Place> {
        let mut p = Place {
            at: home,
            newer: vec![],
            unsure: false,
        };
        for s in stores {
            match s.blocks.get(&p.at).and_then(|b| b.base) {
                Some(Base::Kept(at)) => {
                    if s.loss.reused(at, skip, len) {
                        return None;
                    }
                    p.at = at;
                    p.unsure |= s.loss.unsure_kept;
                    break;
                }
                Some(Base::Moved(to)) => p.at = to,
                None => {}
            }
            if s.loss.changed(p.at.saturating_add(skip), len) {
                return None;
            }
            p.unsure |= s.loss.unsure(p.at.saturating_add(skip), len);
            p.newer.extend(s.loss.newer(p.at));
        }
        Some(p)
    }
    /// Read inside one block.
    fn block(&self, home: u64, skip: u64, buf: &mut [u8], disk: ReadBelow) -> rx_media::Result<()> {
        let len = buf.len() as u64;
        let lost = |buf: &mut [u8]| {
            let from = home + skip;
            if self.tables.fixed(from, len) {
                // The first records and the boot sector hardly ever change.
                return self.below(from, buf, disk);
            }
            if self.tables.holds(from, len) {
                // Zeros count as empty records, so the files around them can
                // still be found.
                buf.fill(0);
                self.later_records(home, skip, buf, disk);
                return self
                    .tables
                    .fixed_part(from, buf, &|at, b| self.below(at, b, disk));
            }
            Err(MediaError::Io {
                offset: home + skip,
                source: std::io::Error::other(
                    "the old contents of this place were overwritten after the shadow copy was deleted",
                ),
            })
        };
        let Some(Place { at, newer, .. }) = self.place(home, skip, len) else {
            return lost(buf);
        };
        self.below(at.saturating_add(skip), buf, disk)?;
        for r in newer {
            // Without its signature a record counts as empty.
            for i in (r..r + 4).filter(|i| (skip..skip + len).contains(i)) {
                buf[(i - skip) as usize] = 0;
            }
        }
        let Some((s, b)) = self
            .stores
            .first()
            .and_then(|s| Some((s, s.blocks.get(&home)?)))
        else {
            return Ok(());
        };
        for &(at, parts) in &b.own {
            for i in (0..32).filter(|i| parts >> i & 1 != 0) {
                let (start, end) = (i * 512, (i + 1) * 512);
                let (from, to) = (start.max(skip), end.min(skip + buf.len() as u64));
                if from < to {
                    if s.loss.reused(at, from, to - from) {
                        return lost(buf);
                    }
                    let part = &mut buf[(from - skip) as usize..(to - skip) as usize];
                    self.below(at.saturating_add(from), part, disk)?;
                }
            }
        }
        Ok(())
    }
}

impl Decrypt for View {
    fn read(&self, mut at: u64, mut buf: &mut [u8], disk: ReadBelow) -> rx_media::Result<()> {
        while !buf.is_empty() {
            let skip = at % BLOCK;
            let n = (BLOCK - skip).min(buf.len() as u64) as usize;
            let (now, rest) = buf.split_at_mut(n);
            self.block(at - skip, skip, now, disk)?;
            at += n as u64;
            buf = rest;
        }
        Ok(())
    }
    fn trust(&self, mut at: u64, mut len: u64) -> Trust {
        let mut worst = Trust::Good;
        while len > 0 && worst < Trust::Lost {
            let skip = at % BLOCK;
            let n = (BLOCK - skip).min(len);
            let own = self.stores.first().is_some_and(|s| {
                let b = s.blocks.get(&(at - skip));
                // Parts of the file table are read a block at a time.
                let (skip, n) = match self.tables.holds(at, n) {
                    true => (0, BLOCK),
                    false => (skip, n),
                };
                b.is_some_and(|b| b.own.iter().any(|o| s.loss.reused(o.0, skip, n)))
            });
            worst = worst.max(match self.place(at - skip, skip, n) {
                Some(_) if own => Trust::Lost,
                Some(p) if p.unsure => Trust::Unsure,
                Some(_) => Trust::Good,
                None => Trust::Lost,
            });
            at = at.saturating_add(n);
            len -= n;
        }
        worst
    }
    fn snapshot_of(&self) -> Option<(usize, Option<Arc<dyn Decrypt>>)> {
        Some((self.number, self.under.clone()))
    }
}

/// The drive as it is now, whatever is being shown.
fn present(path: &Path) -> Result<FileSource> {
    let now = for_path(path)
        .into_iter()
        .filter_map(|o| match o.volume.snapshot_of() {
            Some((_, under)) => under.map(|volume| Overlay { volume, ..o }),
            None => Some(o),
        })
        .collect();
    Ok(FileSource::open_with(path, now)?)
}

/// Volumes that have shadow copies, or with `all` may have had them.
fn volumes(src: &FileSource, all: bool) -> Vec<(u64, u64)> {
    let is = |o: u64| {
        let has = |at, what: &[u8]| {
            src.read_vec(o + at, what.len())
                .is_ok_and(|b| b.as_slice() == what)
        };
        has(HEADER, &ID) || (all && has(3, b"NTFS    "))
    };
    if is(0) {
        return vec![(0, src.size())];
    }
    rx_partition::volumes(src)
        .map(|t| t.partitions)
        .unwrap_or_default()
        .iter()
        .filter(|p| p.offset() < src.size() && is(p.offset()))
        .map(|p| (p.offset(), p.len().min(src.size() - p.offset())))
        .collect()
}

/// Deleted copies found by [`search`], for the rest of the process.
struct Found {
    path: PathBuf,
    /// Tells whether this is still the same drive in the same state.
    state: u64,
    /// With the volume each is in.
    copies: Vec<(u64, Arc<deleted::Rebuilt>)>,
}

static FOUND: Mutex<Vec<Found>> = Mutex::new(Vec::new());

fn key(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn state(src: &FileSource) -> u64 {
    let mut h = DefaultHasher::new();
    for (start, len) in volumes(src, true) {
        let vol = SliceSource {
            inner: src,
            start,
            len,
        };
        let head = vol.read_vec(0, HEADER as usize + 512).unwrap_or_default();
        (start, len, &head).hash(&mut h);
        if head.len() == HEADER as usize + 512 {
            let list = le64(&head, HEADER as usize + 48);
            chain(&vol, list, 2).unwrap_or_default().hash(&mut h);
        }
    }
    h.finish()
}

fn found(path: &Path, src: &FileSource) -> Vec<(u64, Arc<deleted::Rebuilt>)> {
    let k = key(path);
    let all = FOUND.lock().unwrap();
    let Some(f) = all.iter().find(|f| f.path == k) else {
        return vec![];
    };
    if f.state != state(src) {
        return vec![];
    }
    f.copies.clone()
}

/// Look for deleted shadow copies. This reads the whole drive once; from then
/// on [`list`] and [`show`] know what was found. Returns how many there are.
pub fn search(path: &Path, progress: &mut dyn FnMut(u64, u64)) -> Result<usize> {
    let src = present(path)?;
    let all = volumes(&src, true);
    let total: u64 = all.iter().map(|v| v.1).sum();
    let (mut copies, mut done) = (Vec::new(), 0);
    for (start, len) in all {
        let vol = SliceSource {
            inner: &src,
            start,
            len,
        };
        // Without a readable catalog, all copies count as deleted.
        let live = stores(&vol, true).unwrap_or_default();
        let live = live.into_iter().map(Arc::new).collect();
        let new = deleted::find(&vol, live, &mut |n| progress(done + n, total));
        copies.extend(new.into_iter().map(|c| (start, Arc::new(c))));
        done += len;
    }
    let n = copies.len();
    let f = Found {
        path: key(path),
        state: state(&src),
        copies,
    };
    let mut all = FOUND.lock().unwrap();
    all.retain(|x| x.path != f.path);
    all.push(f);
    Ok(n)
}

/// Every shadow copy on a drive or image, oldest first in each volume, then
/// the deleted ones if [`search`] found any.
pub fn list(path: &Path) -> Result<Vec<Snapshot>> {
    let shown: HashSet<usize> = for_path(path)
        .iter()
        .filter_map(|o| Some(o.volume.snapshot_of()?.0))
        .collect();
    let src = present(path)?;
    let found = found(path, &src);
    let mut out = Vec::new();
    for (start, len) in volumes(&src, false) {
        let vol = SliceSource {
            inner: &src,
            start,
            len,
        };
        let live = match stores(&vol, false) {
            Err(_) if !found.is_empty() => continue,
            s => s?,
        };
        for s in live {
            out.push(Snapshot {
                number: out.len() + 1,
                volume: start,
                id: s.id,
                created: filetime_to_unix(s.time),
                size: s.size,
                shown: false,
                deleted: false,
                complete: 100,
                note: None,
            });
        }
    }
    for (volume, c) in found {
        let s = &c.chain[0];
        out.push(Snapshot {
            number: out.len() + 1,
            volume,
            id: s.id.clone(),
            created: if s.time == 0 {
                0
            } else {
                filetime_to_unix(s.time)
            },
            size: s.size,
            shown: false,
            deleted: true,
            complete: c.complete,
            note: c.note.clone(),
        });
    }
    for s in &mut out {
        s.shown = shown.contains(&s.number);
    }
    Ok(out)
}

/// Show the drive as it was in snapshot `number`, until [`hide`].
pub fn show(path: &Path, number: usize) -> Result<Snapshot> {
    let mut all = list(path)?;
    let i = (all.iter())
        .position(|s| s.number == number)
        .with_context(|| match all.len() {
            0 => "there are no shadow copies on this drive".to_string(),
            n => format!("there is no shadow copy {number}; this drive has {n}"),
        })?;
    let src = present(path)?;
    let (start, len) = volumes(&src, true)
        .into_iter()
        .find(|v| v.0 == all[i].volume)
        .context("the drive changed")?;
    let vol = SliceSource {
        inner: &src,
        start,
        len,
    };
    let (mut chain, mut tables) = (Vec::new(), Arc::default());
    // The live copy to start from, or to go on with after deleted ones.
    let from = if all[i].deleted {
        let nth = i - all.iter().filter(|s| !s.deleted).count();
        let found = found(path, &src);
        let (_, c) = found.get(nth).context("the drive changed")?;
        chain.clone_from(&c.chain);
        tables = c.tables.clone();
        c.next
    } else {
        let first = all.iter().position(|s| s.volume == all[i].volume);
        let live = stores(&vol, false)?;
        Some(
            live.get(i - first.unwrap_or(0))
                .context("the drive changed")?
                .list,
        )
    };
    if let Some(from) = from {
        let live = stores(&vol, true)?;
        let n = live.iter().position(|s| s.list == from);
        chain.extend(
            live.into_iter()
                .skip(n.context("the drive changed")?)
                .map(Arc::new),
        );
    }
    hide(path);
    let under = for_path(path)
        .into_iter()
        .find(|o| o.start == start)
        .map(|o| o.volume);
    attach(
        path,
        Overlay {
            start,
            len,
            volume: Arc::new(View {
                stores: chain,
                number,
                under,
                tables,
            }),
        },
    );
    let mut s = all.swap_remove(i);
    s.shown = true;
    Ok(s)
}

/// Show the drive as it is now again. Unlocked volumes stay unlocked.
pub fn hide(path: &Path) -> bool {
    let all = for_path(path);
    if all.iter().all(|o| o.volume.snapshot_of().is_none()) {
        return false;
    }
    detach(path);
    for o in all {
        match o.volume.snapshot_of() {
            Some((_, Some(volume))) => attach(path, Overlay { volume, ..o }),
            Some((_, None)) => {}
            None => attach(path, o),
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(d: &mut [u8], at: usize, b: &[u8]) {
        d[at..at + b.len()].copy_from_slice(b);
    }

    /// A volume of 64 blocks where block n holds the byte n, with two copies.
    #[test]
    fn older_contents_are_found() {
        let b = BLOCK as usize;
        let mut d: Vec<u8> = (0..64 * b).map(|i| (i / b) as u8).collect();
        let head = |d: &mut Vec<u8>, at: usize, kind: u32| {
            d[at..at + b].fill(0);
            put(d, at, &ID);
            put(d, at + 20, &kind.to_le_bytes());
        };
        put(&mut d, HEADER as usize, &[0; 512]);
        put(&mut d, HEADER as usize, &ID);
        put(&mut d, HEADER as usize + 20, &[1]);
        put(&mut d, HEADER as usize + 48, &(40 * BLOCK).to_le_bytes());
        head(&mut d, 40 * b, 2);
        for (n, time) in [(0u8, 1000u64), (1, 2000)] {
            let e = 40 * b + 128 + n as usize * 256;
            put(&mut d, e, &[2]);
            put(&mut d, e + 16, &[n + 1; 16]);
            put(&mut d, e + 48, &time.to_le_bytes());
            put(&mut d, e + 128, &[3]);
            put(&mut d, e + 136, &((41 + n as u64) * BLOCK).to_le_bytes());
            put(&mut d, e + 144, &[n + 1; 16]);
            head(&mut d, (41 + n as usize) * b, 3);
        }
        let mut add =
            |store: usize, i: usize, home: u64, rel: u64, at: u64, flags: u32, parts: u32| {
                let e = (41 + store) * b + 128 + i * 32;
                for (o, v) in [(0, home), (8, rel), (16, at)] {
                    put(&mut d, e + o, &(v * BLOCK).to_le_bytes());
                }
                put(&mut d, e + 24, &flags.to_le_bytes());
                put(&mut d, e + 28, &parts.to_le_bytes());
            };
        // Older copy: block 5 kept at 50, 6 moved to 7, one part of 8 its own.
        add(0, 0, 5, 1, 50, 0, 0);
        add(0, 1, 6, 7, 0, 1, 0);
        add(0, 2, 8, 1, 51, 2, 0b10);
        add(0, 3, 9, 1, 52, 4, 0);
        // Newer copy: 7 kept at 53, 10 kept at 54.
        add(1, 0, 7, 1, 53, 0, 0);
        add(1, 1, 10, 1, 54, 0, 0);

        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("vol.img");
        std::fs::write(&p, &d).unwrap();
        let at = |n: u64, skip: u64| {
            let s = FileSource::open(&p).unwrap();
            s.read_vec(n * BLOCK + skip, 1).unwrap()[0]
        };
        assert_eq!(list(&p).unwrap().len(), 2);
        show(&p, 1).unwrap();
        let seen: Vec<u8> = (5..11).map(|n| at(n, 0)).collect();
        assert_eq!(seen, [50, 53, 53, 8, 9, 54]);
        assert_eq!((at(8, 511), at(8, 512), at(8, 1024)), (8, 51, 8));
        show(&p, 2).unwrap();
        let seen: Vec<u8> = (5..11).map(|n| at(n, 0)).collect();
        assert_eq!(seen, [5, 6, 53, 8, 9, 54]);
        assert!(list(&p).unwrap()[1].shown);
        assert!(hide(&p) && !hide(&p));
        assert_eq!(at(10, 0), 10);
        assert!(show(&p, 3).is_err());
    }
}
