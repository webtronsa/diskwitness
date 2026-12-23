//! Decrypted views of encrypted volumes, placed over the disk they are on.
//!
//! Unlocking a volume registers it here for the rest of the process. From then
//! on [`crate::FileSource::open`] returns that disk with the volume's area
//! already decrypted, so every tool works on it unchanged. Keys stay in
//! memory and nothing is written anywhere.

use crate::Result;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Whether an area holds what it should. Only views of deleted shadow copies
/// have anything to say about this.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Trust {
    #[default]
    Good,
    /// It may have been used for something else in the meantime.
    Unsure,
    /// Known to be overwritten.
    Lost,
}

/// Reads from the disk below, at offsets inside the volume.
pub type ReadBelow<'a> = &'a dyn Fn(u64, &mut [u8]) -> Result<()>;

/// An unlocked volume.
pub trait Decrypt: Send + Sync {
    /// Fill `buf` with decrypted data from `offset` inside the volume.
    fn read(&self, offset: u64, buf: &mut [u8], below: ReadBelow) -> Result<()>;

    fn trust(&self, _offset: u64, _len: u64) -> Trust {
        Trust::Good
    }

    /// For a view of a shadow copy: its number, and the unlocked volume it is
    /// a copy of, if that one is encrypted.
    fn snapshot_of(&self) -> Option<(usize, Option<Arc<dyn Decrypt>>)> {
        None
    }
}

#[derive(Clone)]
pub struct Overlay {
    /// Where the volume is on the disk.
    pub start: u64,
    pub len: u64,
    pub volume: Arc<dyn Decrypt>,
}

static OPEN: Mutex<Vec<(PathBuf, Overlay)>> = Mutex::new(Vec::new());

fn key(path: &Path) -> PathBuf {
    // `\\.\C:` and friends cannot be canonicalised; compare them as typed.
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Show this volume decrypted whenever `path` is opened.
pub fn attach(path: &Path, o: Overlay) {
    let k = key(path);
    let mut all = OPEN.lock().unwrap();
    all.retain(|(p, x)| *p != k || x.start != o.start);
    all.push((k, o));
}

/// Forget the keys for `path`. Returns how many volumes were locked again.
pub fn detach(path: &Path) -> usize {
    let k = key(path);
    let mut all = OPEN.lock().unwrap();
    let before = all.len();
    all.retain(|(p, _)| *p != k);
    before - all.len()
}

pub fn for_path(path: &Path) -> Vec<Overlay> {
    let all = OPEN.lock().unwrap();
    if all.is_empty() {
        return Vec::new();
    }
    let k = key(path);
    let mut v: Vec<Overlay> = all
        .iter()
        .filter(|(p, _)| *p == k)
        .map(|(_, o)| o.clone())
        .collect();
    v.sort_by_key(|o| o.start);
    v
}

pub(crate) fn trust(overlays: &[Overlay], at: u64, len: u64) -> Trust {
    let end = at.saturating_add(len);
    let parts = overlays.iter().filter_map(|o| {
        let (from, to) = (at.max(o.start), end.min(o.start + o.len));
        (from < to).then(|| o.volume.trust(from - o.start, to - from))
    });
    parts.max().unwrap_or_default()
}

/// Read a range that may cross in and out of unlocked volumes (sorted by start).
pub(crate) fn read(
    overlays: &[Overlay],
    mut at: u64,
    mut buf: &mut [u8],
    below: ReadBelow,
) -> Result<()> {
    while !buf.is_empty() {
        let next = overlays.iter().find(|o| at < o.start + o.len);
        let (n, inside) = match next {
            Some(o) if at >= o.start => (o.start + o.len - at, Some(o)),
            Some(o) => (o.start - at, None),
            None => (u64::MAX, None),
        };
        let n = n.min(buf.len() as u64) as usize;
        let (now, rest) = buf.split_at_mut(n);
        match inside {
            Some(o) => o
                .volume
                .read(at - o.start, now, &|p, b| below(o.start + p, b))?,
            None => below(at, now)?,
        }
        at += n as u64;
        buf = rest;
    }
    Ok(())
}
