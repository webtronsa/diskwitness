//! Files a filesystem stored compressed: zlib, LZO and Zstandard, as Btrfs
//! writes them.

use anyhow::{bail, Context, Result};
use std::io::Read;

/// Largest unpacked piece accepted; Btrfs itself stops at 128 KiB.
const MAX: u64 = 16 << 20;

/// The stored form of one of an entry's extents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packed {
    /// Which of the entry's extents this fills.
    pub extent: usize,
    pub offset: u64,
    pub len: u64,
    /// Size once unpacked.
    pub full: u64,
    /// Where the extent starts in the unpacked data.
    pub skip: u64,
    pub method: u8,
    pub sector: usize,
}

impl Packed {
    pub fn read(&self, src: &dyn rx_media::BlockSource, base: u64) -> Result<Vec<u8>> {
        if self.full > MAX || self.len > MAX {
            bail!("impossible size of compressed data");
        }
        let raw = src.read_vec(base + self.offset, self.len as usize)?;
        unpack(self.method, &raw, self.full as usize, self.sector)
    }
}

/// Unpack to exactly `full` bytes; what is missing at the end is zeros.
pub(crate) fn unpack(method: u8, raw: &[u8], full: usize, sector: usize) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    match method {
        0 => out.extend(raw),
        1 => {
            flate2::read::ZlibDecoder::new(raw)
                .take(full as u64)
                .read_to_end(&mut out)
                .context("damaged compressed data")?;
        }
        2 => lzo_pieces(raw, full, sector, &mut out).context("damaged compressed data")?,
        3 => {
            ruzstd::decoding::StreamingDecoder::new(raw)
                .ok()
                .context("damaged compressed data")?
                .take(full as u64)
                .read_to_end(&mut out)
                .context("damaged compressed data")?;
        }
        _ => bail!("stored with an unknown kind of compression"),
    }
    out.resize(full, 0);
    Ok(out)
}

/// Btrfs packs every sector on its own, each after its packed length. A
/// length is never split over two sectors.
fn lzo_pieces(raw: &[u8], full: usize, sector: usize, out: &mut Vec<u8>) -> Option<()> {
    let word = |o: usize| Some(u32::from_le_bytes(raw.get(o..o + 4)?.try_into().ok()?) as usize);
    let end = word(0)?.min(raw.len());
    let mut o = 4;
    while o < end && out.len() < full {
        let left = sector - o % sector;
        if left < 4 {
            o += left;
        }
        let n = word(o)?;
        o += 4;
        let start = out.len();
        lzo(raw.get(o..o.checked_add(n)?)?, sector, out)?;
        o += n;
        // Only the last one may be short.
        if out.len() - start < sector && out.len() < full && o < end {
            return None;
        }
    }
    Some(())
}

/// LZO1X, up to `max` bytes added to `out`.
fn lzo(raw: &[u8], max: usize, out: &mut Vec<u8>) -> Option<()> {
    let base = out.len();
    let mut at = 0;
    let mut next = || {
        at += 1;
        raw.get(at - 1).copied()
    };
    // A length too long for its bits goes on in the next bytes.
    fn long(short: usize, limit: usize, next: &mut dyn FnMut() -> Option<u8>) -> Option<usize> {
        if short != 0 {
            return Some(short);
        }
        let mut n = limit;
        loop {
            match next()? {
                0 => n += 255,
                b => return Some(n + b as usize),
            }
            if n > 1 << 20 {
                return None;
            }
        }
    }
    let mut op = next()? as usize;
    // How many plain bytes followed the last step; 4 means a long run.
    let mut state = 0;
    if op > 17 {
        let n = op - 17;
        for _ in 0..n {
            out.push(next()?);
        }
        state = n.min(4);
        op = next()? as usize;
    }
    loop {
        let (len, back, after);
        match op {
            0..=15 if state == 0 => {
                let n = 3 + long(op, 15, &mut next)?;
                for _ in 0..n {
                    out.push(next()?);
                }
                if out.len() - base > max {
                    return None;
                }
                state = 4;
                op = next()? as usize;
                continue;
            }
            0..=15 => {
                let h = next()? as usize;
                after = op & 3;
                back = (h << 2) + (op >> 2) + if state == 4 { 2049 } else { 1 };
                len = if state == 4 { 3 } else { 2 };
            }
            16..=63 => {
                let far = op < 32;
                let (bits, limit) = if far { (op & 7, 7) } else { (op & 31, 31) };
                len = 2 + long(bits, limit, &mut next)?;
                let w = next()? as usize | (next()? as usize) << 8;
                after = w & 3;
                back = if far {
                    16384 + ((op & 8) << 11) + (w >> 2)
                } else {
                    (w >> 2) + 1
                };
                if far && back == 16384 {
                    return Some(());
                }
            }
            _ => {
                let h = next()? as usize;
                after = op & 3;
                back = (h << 3) + (op >> 2 & 7) + 1;
                len = if op >= 128 {
                    5 + (op >> 5 & 3)
                } else {
                    3 + (op >> 5 & 1)
                };
            }
        }
        let from = (out.len() - base).checked_sub(back)? + base;
        if out.len() - base + len + after > max {
            return None;
        }
        for i in 0..len {
            out.push(out[from + i]);
        }
        for _ in 0..after {
            out.push(next()?);
        }
        state = after;
        op = next()? as usize;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lzo_by_hand() {
        // "abcd" as a first run, then 10 bytes from 4 back, then the end.
        let raw = [21, b'a', b'b', b'c', b'd', 0x20 | 8, 3 << 2, 0, 17, 0, 0];
        let mut out = b"before".to_vec();
        lzo(&raw, 4096, &mut out).unwrap();
        assert_eq!(out, b"beforeabcdabcdabcdab");
        // Reaching back before the start.
        let raw = [21, b'a', b'b', b'c', b'd', 0x20 | 8, 9 << 2, 0, 17, 0, 0];
        assert!(lzo(&raw, 4096, &mut Vec::new()).is_none());
        assert!(lzo(&raw[..3], 4096, &mut Vec::new()).is_none());
    }

    #[test]
    fn noise_does_not_panic() {
        let mut seed = 9u32;
        for n in 0..3000 {
            let raw: Vec<u8> = (0..n % 300)
                .map(|_| {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (seed >> 24) as u8
                })
                .collect();
            for method in 0..5 {
                let _ = unpack(method, &raw, 5000, 4096);
            }
        }
    }
}
