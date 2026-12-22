//! Surface scan: read every part of a drive once and time it. Read-only.
//! Areas that fail are lost; areas that are far slower than the rest are often
//! about to be, because the drive needs many tries to read them.

use crate::{BlockSource, SECTOR};
use serde::Serialize;
use std::time::Instant;

const BLOCK: u64 = 1 << 20;
const PIECE: u64 = 4096;
/// Squares on the map.
pub const CELLS: usize = 600;

#[derive(Debug, Clone, Default, Serialize)]
pub struct Surface {
    pub size: u64,
    /// Read up to here.
    pub done: u64,
    /// Unreadable ranges (offset, length).
    pub bad: Vec<(u64, u64)>,
    /// Readable but very slow ranges.
    pub slow: Vec<(u64, u64)>,
    pub average_ms: f64,
    pub worst_ms: f64,
    /// Worst state in each part of the drive: 0 not read, 1 good, 2 slow, 3 bad.
    pub cells: Vec<u8>,
}

fn add(list: &mut Vec<(u64, u64)>, at: u64, len: u64) {
    match list.last_mut() {
        Some(l) if l.0 + l.1 == at => l.1 += len,
        _ => list.push((at, len)),
    }
}

impl Surface {
    pub fn bad_bytes(&self) -> u64 {
        self.bad.iter().map(|b| b.1).sum()
    }
    pub fn slow_bytes(&self) -> u64 {
        self.slow.iter().map(|b| b.1).sum()
    }
    fn mark(&mut self, at: u64, len: u64, state: u8) {
        let n = self.cells.len() as u128;
        let cell = |o: u64| ((o as u128 * n / self.size as u128) as usize).min(n as usize - 1);
        for c in cell(at)..=cell(at + len - 1) {
            self.cells[c] = self.cells[c].max(state);
        }
    }
}

/// `progress` returns false to stop; the result then covers what was read.
pub fn scan(src: &dyn BlockSource, mut progress: impl FnMut(&Surface) -> bool) -> Surface {
    let size = src.size();
    let mut s = Surface {
        size,
        cells: vec![0; CELLS.min(size.div_ceil(SECTOR) as usize)],
        ..Default::default()
    };
    let mut buf = vec![0u8; BLOCK as usize];
    let (mut good, mut total) = (0u64, 0f64);
    while s.done < size && progress(&s) {
        let at = s.done;
        let n = BLOCK.min(size - at);
        let t = Instant::now();
        let ok = src.read_at(at, &mut buf[..n as usize]).is_ok();
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        if ok {
            s.worst_ms = s.worst_ms.max(ms);
            // The first reads only set the pace: drives start up slowly.
            if good >= 8 && ms >= 200.0 && ms >= 8.0 * s.average_ms {
                add(&mut s.slow, at, n);
                s.mark(at, n, 2);
            } else {
                good += 1;
                total += ms;
                s.average_ms = total / good as f64;
                s.mark(at, n, 1);
            }
        } else {
            // Find out which part of it fails.
            let mut o = at;
            while o < at + n {
                let l = PIECE.min(at + n - o);
                if src.read_at(o, &mut buf[..l as usize]).is_err() {
                    add(&mut s.bad, o, l);
                }
                o += l;
            }
            s.mark(at, n, 3);
        }
        s.done = at + n;
    }
    progress(&s);
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MediaError, MemSource};

    struct Worn(MemSource);
    impl BlockSource for Worn {
        fn size(&self) -> u64 {
            self.0.size()
        }
        fn read_at(&self, o: u64, b: &mut [u8]) -> crate::Result<()> {
            let hit = |at: u64| o <= at && at < o + b.len() as u64;
            if hit((20 << 20) + 5000) {
                return Err(MediaError::Io {
                    offset: o,
                    source: std::io::Error::other("bad"),
                });
            }
            if hit(30 << 20) {
                std::thread::sleep(std::time::Duration::from_millis(700));
            }
            self.0.read_at(o, b)
        }
        fn describe(&self) -> String {
            "worn".into()
        }
    }

    #[test]
    fn finds_bad_and_slow_areas() {
        let src = Worn(MemSource {
            name: "m".into(),
            data: vec![1; 40 << 20],
        });
        let s = scan(&src, |_| true);
        assert_eq!(s.done, s.size);
        assert_eq!(s.bad, [((20 << 20) + 4096, 4096)]);
        assert_eq!(s.slow, [(30 << 20, 1 << 20)]);
        assert_eq!((s.cells[0], s.cells[305], s.cells[455]), (1, 3, 2));
        let s = scan(&src, |s| s.done < 5 << 20);
        assert_eq!(s.done, 5 << 20);
        assert_eq!(s.cells.last(), Some(&0));
    }
}
