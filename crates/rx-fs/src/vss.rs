//! Windows Volume Shadow Copies read straight from a drive or an image,
//! without Windows. Showing one makes the whole program see that volume as it
//! was when the copy was made; nothing is written.
//!
//! A shadow copy holds the old contents of every 16 KiB block that changed
//! since. A block that did not change until a later copy was made is in that
//! later copy, and one that never changed is still in the volume itself.
//! Follows the format description published by the libvshadow project.

use crate::{filetime_to_unix, le16, le32, le64};
use anyhow::{bail, Context, Result};
use rx_media::overlay::{attach, detach, for_path, Decrypt, Overlay, ReadBelow};
use rx_media::{BlockSource, FileSource, SliceSource};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

const ID: [u8; 16] = [
    0x6B, 0x87, 0x08, 0x38, 0x76, 0xC1, 0x48, 0x4E, 0xB7, 0xAE, 0x04, 0x04, 0x6E, 0x6C, 0xC7, 0x52,
];
const BLOCK: u64 = 0x4000;
const HEADER: u64 = 0x1E00;
/// Blocks in one list: enough for a store of 16 TiB.
const MOST: usize = 1 << 22;

#[derive(Debug, Clone, Serialize)]
pub struct Snapshot {
    /// Counted from 1, oldest first, over the whole drive.
    pub number: usize,
    /// Where the volume starts on the drive.
    pub volume: u64,
    pub id: String,
    /// Unix seconds.
    pub created: i64,
    pub size: u64,
    /// This is what the drive shows now.
    pub shown: bool,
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

struct Store {
    id: String,
    created: i64,
    size: u64,
    blocks: HashMap<u64, Block>,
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

fn blocks(vol: &dyn BlockSource, list: u64) -> Result<HashMap<u64, Block>> {
    let mut map: HashMap<u64, Block> = HashMap::new();
    // From where a block was moved to, back to where it belongs.
    let mut back: HashMap<u64, u64> = HashMap::new();
    for b in chain(vol, list, 3)? {
        for d in b[128..].as_chunks::<32>().0 {
            let (mut home, relative, at) = (le64(d, 0), le64(d, 8), le64(d, 16));
            let (flags, parts) = (le32(d, 24), le32(d, 28));
            if flags & 4 != 0 || d.iter().all(|&x| x == 0) {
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
    }
    Ok(map)
}

/// The shadow copies of one volume, oldest first. `lists` also reads what
/// each one holds, which takes longer.
fn stores(vol: &dyn BlockSource, lists: bool) -> Result<Vec<Store>> {
    let h = vol.read_vec(HEADER, 512)?;
    if h.len() < 512 || h[..16] != ID || le32(&h, 20) != 1 || le64(&h, 48) == 0 {
        return Ok(vec![]);
    }
    let mut about = Vec::new();
    let mut places = HashMap::new();
    for b in chain(vol, le64(&h, 48), 2)? {
        for e in b[128..].as_chunks::<128>().0 {
            match le64(e, 0) {
                2 => about.push((e[16..32].to_vec(), le64(e, 8), le64(e, 48), le64(e, 32))),
                3 => {
                    places.insert(e[16..32].to_vec(), (le64(e, 8), le64(e, 32)));
                }
                _ => {}
            }
        }
    }
    about.sort_by_key(|a| (a.2, a.3));
    let mut out = Vec::new();
    for (key, size, created, _) in about {
        let Some(&(list, head)) = places.get(&key) else {
            continue;
        };
        // Windows shows the copy's own identifier, not that of its file.
        let id = vol
            .read_vec(head, 176)
            .ok()
            .filter(|b| b.len() == 176 && b[..16] == ID && le32(b, 20) == 4)
            .map_or_else(|| guid(&key), |b| guid(&b[144..160]));
        out.push(Store {
            id,
            created: filetime_to_unix(created),
            size,
            blocks: if lists {
                blocks(vol, list)?
            } else {
                HashMap::new()
            },
        });
    }
    Ok(out)
}

/// A volume as it was: the chosen copy first, then every newer one.
struct View {
    stores: Vec<Store>,
    number: usize,
    /// The unlocked volume this is a copy of, if it is encrypted.
    under: Option<Arc<dyn Decrypt>>,
}

impl View {
    fn below(&self, at: u64, buf: &mut [u8], disk: ReadBelow) -> rx_media::Result<()> {
        match &self.under {
            Some(u) => u.read(at, buf, disk),
            None => disk(at, buf),
        }
    }
    /// Read inside one block.
    fn block(&self, home: u64, skip: u64, buf: &mut [u8], disk: ReadBelow) -> rx_media::Result<()> {
        let mut place = home;
        for s in &self.stores {
            match s.blocks.get(&place).and_then(|b| b.base) {
                Some(Base::Kept(at)) => {
                    place = at;
                    break;
                }
                Some(Base::Moved(to)) => place = to,
                None => {}
            }
        }
        self.below(place.saturating_add(skip), buf, disk)?;
        let Some(b) = self.stores.first().and_then(|s| s.blocks.get(&home)) else {
            return Ok(());
        };
        for &(at, parts) in &b.own {
            for i in (0..32).filter(|i| parts >> i & 1 != 0) {
                let (start, end) = (i * 512, (i + 1) * 512);
                let (from, to) = (start.max(skip), end.min(skip + buf.len() as u64));
                if from < to {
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

fn volumes(src: &FileSource) -> Vec<(u64, u64)> {
    let is = |o: u64| {
        src.read_vec(o + HEADER, 24)
            .is_ok_and(|b| b.len() == 24 && b[..16] == ID)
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

/// Every shadow copy on a drive or image, oldest first in each volume.
pub fn list(path: &Path) -> Result<Vec<Snapshot>> {
    let shown: HashSet<usize> = for_path(path)
        .iter()
        .filter_map(|o| Some(o.volume.snapshot_of()?.0))
        .collect();
    let src = present(path)?;
    let mut out = Vec::new();
    for (start, len) in volumes(&src) {
        let vol = SliceSource {
            inner: &src,
            start,
            len,
        };
        for s in stores(&vol, false)? {
            let number = out.len() + 1;
            out.push(Snapshot {
                number,
                volume: start,
                id: s.id,
                created: s.created,
                size: s.size,
                shown: shown.contains(&number),
            });
        }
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
    let first = all
        .iter()
        .position(|s| s.volume == all[i].volume)
        .unwrap_or(0);
    let src = present(path)?;
    let (start, len) = volumes(&src)
        .into_iter()
        .find(|v| v.0 == all[i].volume)
        .context("the drive changed")?;
    let vol = SliceSource {
        inner: &src,
        start,
        len,
    };
    let mut stores = stores(&vol, true)?;
    if i - first >= stores.len() {
        bail!("the drive changed");
    }
    let stores = stores.split_off(i - first);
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
                stores,
                number,
                under,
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
