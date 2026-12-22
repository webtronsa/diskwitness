//! Finds USB sticks and memory cards that claim more space than they have.
//!
//! Such a drive either loses what is written past its real end or puts it on
//! top of earlier data. The test writes small marked blocks all over the
//! drive, reads them back, and puts the original contents back. Those are
//! first saved to a journal on another drive, like for any repair, so a test
//! that was cut off can be undone.

use crate::target::Target;
use crate::{check_journal_location, new_journal_path, now_unix, save_journal, sha};
use crate::{Journal, JournalWrite, JOURNAL_FORMAT};
use anyhow::{bail, Result};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Marks a journal whose blocks are put back whatever is there now.
pub const PLAN: &str = "capacity";
const BLOCK: u64 = 4096;
const MIN: u64 = 16 << 20;
/// Read between writing and checking, to push marks out of the drive's memory.
const FLUSH: u64 = 32 << 20;
/// How closely the real end is looked for.
const NEAR: u64 = 1 << 20;

/// Contents by position.
type Blocks = BTreeMap<u64, Vec<u8>>;

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// Every block tested kept its data.
    Genuine,
    /// Nothing past `real` keeps its data.
    Fake,
    /// Some blocks fail, but not everything past a certain point.
    Faulty,
}

#[derive(Debug, Clone, Serialize)]
pub struct Capacity {
    pub verdict: Verdict,
    pub claimed: u64,
    /// Space that kept its data, at least.
    pub real: u64,
    /// Data past the real end lands on top of earlier data.
    pub wraps: bool,
    pub tested: usize,
    pub failed: usize,
    /// The original contents were put back and checked.
    pub restored: bool,
    pub journal: PathBuf,
}

/// The block written at `offset`: unlike any other block, and tells where it
/// was meant to go.
fn mark(nonce: u64, offset: u64) -> Vec<u8> {
    let mut v = Vec::with_capacity(BLOCK as usize);
    v.extend(b"DWITNESS");
    v.extend(nonce.to_le_bytes());
    v.extend(offset.to_le_bytes());
    let mut x = nonce ^ offset.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    while v.len() < BLOCK as usize {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        v.extend(x.to_le_bytes());
    }
    v
}

fn marked_for(b: &[u8], nonce: u64) -> Option<u64> {
    let word = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap());
    let offset = word(16);
    (b[..8] == *b"DWITNESS" && word(8) == nonce && b == mark(nonce, offset)).then_some(offset)
}

/// Blocks to test between `from` and `to`, and where each would land if the
/// drive ignored its higher address bits.
fn places(from: u64, to: u64, n: u64) -> BTreeSet<u64> {
    let step = (to - from).div_ceil(n).max(BLOCK);
    let mut out = BTreeSet::new();
    let mut add = |p: u64| {
        let p = p / BLOCK * BLOCK;
        out.insert(p);
        let mut m = MIN / 4;
        while m <= p {
            out.insert(p % m);
            m *= 2;
        }
    };
    // Off the round numbers, where partitions and headers sit.
    (0..n)
        .map(|i| from + i * step + step / 3)
        .filter(|p| p + BLOCK <= to)
        .for_each(&mut add);
    add(to - BLOCK);
    out
}

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 {
        a
    } else {
        gcd(b, a % b)
    }
}

/// What a drive must offer to be tested.
trait Drive {
    fn size(&self) -> u64;
    fn read(&self, offset: u64, len: usize) -> Result<Vec<u8>>;
    fn write(&self, offset: u64, data: &[u8]) -> Result<()>;
    /// Make later reads come from the drive itself.
    fn settle(&self) -> Result<()>;
}

impl Drive for Target {
    fn size(&self) -> u64 {
        self.size()
    }
    fn read(&self, offset: u64, len: usize) -> Result<Vec<u8>> {
        self.read(offset, len)
    }
    fn write(&self, offset: u64, data: &[u8]) -> Result<()> {
        self.write(offset, data)
    }
    fn settle(&self) -> Result<()> {
        self.flush()?;
        self.forget();
        let mut at = 0;
        while at < FLUSH.min(self.size()) {
            let n = (1 << 20).min(self.size() - at);
            // Only the reading matters, not what comes back.
            let _ = self.read(at, n as usize);
            at += n;
        }
        self.forget();
        Ok(())
    }
}

struct Test<'a> {
    drive: &'a dyn Drive,
    nonce: u64,
    /// Contents before the test. Read before anything is written, so blocks
    /// that share the same real space agree on what belongs there.
    before: Blocks,
    good: BTreeSet<u64>,
    bad: BTreeSet<u64>,
    /// How far apart addresses are that share the same real space.
    wrap: u64,
}

impl Test<'_> {
    /// `save` is given the originals before any block is overwritten.
    fn round(
        &mut self,
        want: BTreeSet<u64>,
        save: &mut dyn FnMut(&Blocks) -> Result<()>,
        stop: &AtomicBool,
    ) -> Result<()> {
        let mut todo = Vec::new();
        for p in want {
            if stop.load(Ordering::Relaxed) {
                bail!("stopped");
            }
            if self.before.contains_key(&p) {
                todo.push(p);
                continue;
            }
            match self.drive.read(p, BLOCK as usize) {
                Ok(b) => {
                    self.before.insert(p, b);
                    todo.push(p);
                }
                Err(_) => {
                    self.bad.insert(p);
                }
            }
        }
        save(&self.before)?;
        // Upwards, so that a drive that wraps around hits marks already there.
        for &p in &todo {
            if stop.load(Ordering::Relaxed) {
                bail!("stopped");
            }
            if self.drive.write(p, &mark(self.nonce, p)).is_err() {
                self.bad.insert(p);
            }
        }
        self.drive.settle()?;
        for &p in &todo {
            let found = self
                .drive
                .read(p, BLOCK as usize)
                .ok()
                .and_then(|b| marked_for(&b, self.nonce));
            match found {
                Some(at) if at == p => {
                    self.good.insert(p);
                }
                // Another block's mark: both are the same place.
                Some(at) => self.wrap = gcd(self.wrap, at.abs_diff(p)),
                None => {
                    self.bad.insert(p);
                }
            }
        }
        // Put everything back at once: a drive may be pulled out any time.
        for (&p, b) in &self.before {
            let _ = self.drive.write(p, b);
        }
        self.drive.settle()
    }

    fn end(&self) -> u64 {
        if self.wrap > 0 {
            self.wrap
        } else {
            self.drive.size()
        }
    }

    /// (end of the last block known good, start of the first bad one)
    fn edge(&self) -> (u64, u64) {
        let end = self.end();
        let hi = self.bad.range(..end).next().copied().unwrap_or(end);
        let good = self.good.range(..hi).next_back();
        (good.map_or(0, |g| g + BLOCK), hi)
    }

    fn verdict(&self) -> (Verdict, u64) {
        let size = self.drive.size();
        let (lo, hi) = self.edge();
        if hi == size {
            return (Verdict::Genuine, size);
        }
        // Good blocks well past a bad one: worn out rather than fake.
        let past = self.good.range(hi..self.end()).count();
        let all = past + self.bad.range(hi..self.end()).count();
        if past * 10 > all {
            return (Verdict::Faulty, lo);
        }
        (Verdict::Fake, if hi == self.end() { hi } else { lo })
    }

    fn restored(&self) -> bool {
        let limit = self.verdict().1;
        self.before
            .range(..limit)
            .filter(|(p, _)| !self.bad.contains(p))
            .all(|(&p, b)| self.drive.read(p, BLOCK as usize).is_ok_and(|n| n == *b))
    }
}

fn run(
    drive: &dyn Drive,
    nonce: u64,
    save: &mut dyn FnMut(&Blocks) -> Result<()>,
    progress: &mut dyn FnMut(u64, u64),
    stop: &AtomicBool,
) -> Result<(Capacity, bool)> {
    let size = drive.size() / BLOCK * BLOCK;
    if size < MIN {
        bail!("this drive is too small to test");
    }
    let mut t = Test {
        drive,
        nonce,
        before: BTreeMap::new(),
        good: BTreeSet::new(),
        bad: BTreeSet::new(),
        wrap: 0,
    };
    const ROUNDS: u64 = 5;
    let mut result = Ok(());
    for i in 0..ROUNDS {
        progress(i, ROUNDS);
        let want = if i == 0 {
            places(0, size, 64)
        } else {
            let (lo, hi) = t.edge();
            if t.verdict().0 != Verdict::Fake || hi - lo <= NEAR || hi == t.end() {
                break;
            }
            places(lo, hi, 24)
        };
        result = t.round(want, save, stop);
        if result.is_err() {
            break;
        }
    }
    if result.is_err() {
        // Stopped or failed half way.
        for (&p, b) in &t.before {
            let _ = drive.write(p, b);
        }
        let _ = drive.settle();
    }
    let restored = t.restored();
    if let Err(e) = result {
        return Err(e.context(if restored {
            "the original contents were put back"
        } else {
            "not everything could be put back; open the journal under Repair to undo"
        }));
    }
    let (verdict, real) = t.verdict();
    let limit = t.end();
    let failed = t.bad.len() + t.good.range(limit..).count();
    Ok((
        Capacity {
            verdict,
            claimed: drive.size(),
            real: if verdict == Verdict::Genuine {
                drive.size()
            } else {
                real
            },
            wraps: t.wrap > 0,
            tested: t.good.union(&t.bad).count(),
            failed,
            restored,
            journal: PathBuf::new(),
        },
        restored,
    ))
}

/// Test the real size of a whole drive. Its volumes are closed meanwhile.
pub fn test(
    path: &str,
    journal_dir: &Path,
    mut progress: impl FnMut(u64, u64),
    stop: &AtomicBool,
) -> Result<Capacity> {
    check_journal_location(path, journal_dir)?;
    #[cfg(target_os = "linux")]
    if let Some(m) = mounted(path) {
        bail!("{m} is in use; unmount it first");
    }
    std::fs::create_dir_all(journal_dir)?;
    let t = Target::open(path, &[(0, i64::MAX as u64)])?;
    let file = new_journal_path(journal_dir, PLAN);
    let mut j = Journal {
        format: JOURNAL_FORMAT.into(),
        tool_version: env!("CARGO_PKG_VERSION").into(),
        created_unix: now_unix(),
        target: path.into(),
        target_size: t.size(),
        plan_id: PLAN.into(),
        title: "Test of the real size".into(),
        state: "pending".into(),
        writes: Vec::new(),
    };
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(1, |d| d.as_nanos() as u64);
    let mut save = |before: &Blocks| {
        j.writes = before
            .iter()
            .map(|(&offset, b)| JournalWrite {
                offset,
                what: "block used by the size test".into(),
                old_hex: hex::encode(b),
                old_sha256: sha(b),
                new_sha256: sha(&mark(nonce, offset)),
            })
            .collect();
        save_journal(&j, &file)
    };
    let (mut c, restored) = run(&t, nonce, &mut save, &mut progress, stop)?;
    if restored {
        j.state = "undone".into();
        save_journal(&j, &file)?;
    }
    c.journal = file;
    Ok(c)
}

/// A mounted volume on this drive.
#[cfg(target_os = "linux")]
fn mounted(path: &str) -> Option<String> {
    let real = std::fs::canonicalize(path).ok()?;
    let real = real.to_str()?;
    let list = std::fs::read_to_string("/proc/mounts").ok()?;
    list.lines()
        .filter_map(|l| l.split(' ').next())
        .filter(|d| d.starts_with('/'))
        .filter_map(|d| Some(std::fs::canonicalize(d).ok()?.to_str()?.to_string()))
        .find(|d| {
            d.strip_prefix(real).is_some_and(|rest| {
                rest.trim_start_matches('p')
                    .chars()
                    .all(|c| c.is_ascii_digit())
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// A pretend drive of `size` with only `real` bytes behind it.
    struct Pretend {
        data: Mutex<Vec<u8>>,
        size: u64,
        wraps: Option<u64>,
        broken: Vec<u64>,
    }

    impl Pretend {
        fn new(size: u64, real: u64, wraps: Option<u64>) -> Self {
            let data = (0..real).map(|i| (i * 7 / 512) as u8).collect();
            Pretend {
                data: Mutex::new(data),
                size,
                wraps,
                broken: vec![],
            }
        }
        fn place(&self, o: u64) -> Option<usize> {
            let o = self.wraps.map_or(o, |w| o % w);
            let inside = o < self.data.lock().unwrap().len() as u64;
            (inside && !self.broken.contains(&(o / NEAR))).then_some(o as usize)
        }
    }

    impl Drive for Pretend {
        fn size(&self) -> u64 {
            self.size
        }
        fn read(&self, o: u64, len: usize) -> Result<Vec<u8>> {
            Ok(match self.place(o) {
                Some(p) => self.data.lock().unwrap()[p..p + len].to_vec(),
                None => vec![0; len],
            })
        }
        fn write(&self, o: u64, d: &[u8]) -> Result<()> {
            if let Some(p) = self.place(o) {
                self.data.lock().unwrap()[p..p + d.len()].copy_from_slice(d);
            }
            Ok(())
        }
        fn settle(&self) -> Result<()> {
            Ok(())
        }
    }

    fn check(d: Pretend) -> Capacity {
        let before = d.data.lock().unwrap().clone();
        let mut saved = 0;
        let (c, restored) = run(
            &d,
            77,
            &mut |b| {
                saved = b.len();
                Ok(())
            },
            &mut |_, _| {},
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(restored && saved > 0);
        assert!(*d.data.lock().unwrap() == before, "contents put back");
        c
    }

    const M: u64 = 1 << 20;

    #[test]
    fn honest_drive() {
        let c = check(Pretend::new(100 * M, 100 * M, None));
        assert_eq!((c.verdict, c.real), (Verdict::Genuine, 100 * M));
    }

    #[test]
    fn writes_past_the_end_are_lost() {
        let c = check(Pretend::new(512 * M, 37 * M, None));
        assert_eq!((c.verdict, c.wraps), (Verdict::Fake, false));
        assert!(c.real <= 37 * M && c.real >= 36 * M, "{}", c.real);
    }

    #[test]
    fn writes_past_the_end_wrap_around() {
        let c = check(Pretend::new(512 * M, 64 * M, Some(64 * M)));
        assert_eq!((c.verdict, c.wraps, c.real), (Verdict::Fake, true, 64 * M));
        // Wraps at 64 MB, but only 40 MB of that is there.
        let c = check(Pretend::new(512 * M, 40 * M, Some(64 * M)));
        assert_eq!((c.verdict, c.wraps), (Verdict::Fake, true));
        assert!(c.real <= 40 * M && c.real >= 39 * M, "{}", c.real);
    }

    #[test]
    fn worn_out_is_not_fake() {
        let mut d = Pretend::new(256 * M, 256 * M, None);
        d.broken = vec![81, 82, 83, 84, 85, 86];
        assert_eq!(check(d).verdict, Verdict::Faulty);
    }

    #[test]
    fn a_cut_off_test_can_be_undone() {
        let t = tempfile::tempdir().unwrap();
        let img = t.path().join("stick.img");
        let data: Vec<u8> = (0..20 * M).map(|i| (i / 999) as u8).collect();
        std::fs::write(&img, &data).unwrap();
        let p = img.to_str().unwrap();
        let c = test(p, &t.path().join("j"), |_, _| {}, &AtomicBool::new(false)).unwrap();
        assert_eq!(c.verdict, Verdict::Genuine);
        assert!(c.restored && std::fs::read(&img).unwrap() == data);
        // As if it had been cut off: a mark is still there, and other junk.
        let mut d = data.clone();
        let j = crate::load_journal(&c.journal).unwrap();
        for w in &j.writes {
            d[w.offset as usize..][..9].copy_from_slice(b"leftovers");
        }
        std::fs::write(&img, d).unwrap();
        crate::undo(&c.journal, None).unwrap();
        assert!(std::fs::read(&img).unwrap() == data);
    }
}
