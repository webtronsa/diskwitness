//! Files macOS stored compressed, on HFS+ and APFS. The `com.apple.decmpfs`
//! attribute holds the real size and the method, and either the data itself or
//! a pointer to the resource fork, where the file lies in pieces of 64 KiB.

use crate::lzfse::{lzfse, lzvn};
use crate::undelete::Extent;
use crate::{le32, le64};
use anyhow::{bail, ensure, Context, Result};
use rx_media::BlockSource;
use std::io::{Read, Write};

pub(crate) const ATTRIBUTE: &str = "com.apple.decmpfs";
pub(crate) const FORK: &str = "com.apple.ResourceFork";
const PIECE: u64 = 65536;
/// Largest file accepted inside an attribute, which itself holds about 4 KB.
const MAX_INLINE: u64 = 4 << 20;
/// Most pieces accepted: half a terabyte.
const MAX_PIECES: u64 = 1 << 23;

/// The stored form of a compressed file.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Stored {
    pub method: u32,
    /// Size once unpacked.
    pub size: u64,
    inline: Vec<u8>,
    pub(crate) fork: Vec<Extent>,
    pub(crate) fork_len: u64,
    /// A resource fork small enough to be kept in an attribute.
    pub(crate) fork_bytes: Option<Vec<u8>>,
}

impl Stored {
    /// Read the attribute.
    pub(crate) fn parse(b: &[u8]) -> Option<Self> {
        if b.len() < 16 || b[..4] != *b"fpmc" {
            return None;
        }
        Some(Stored {
            method: le32(b, 4),
            size: le64(b, 8),
            inline: b[16..].to_vec(),
            ..Default::default()
        })
    }

    pub(crate) fn in_fork(&self) -> bool {
        matches!(self.method, 4 | 8 | 10 | 12)
    }

    pub(crate) fn supported(&self) -> bool {
        matches!(self.method, 1 | 3 | 4 | 7..=12)
    }

    fn unpack_inline(&self) -> Result<Vec<u8>> {
        ensure!(
            self.size <= MAX_INLINE,
            "impossible size of a compressed file"
        );
        unpack(self.method, &self.inline, self.size as usize)
    }

    /// Can the part kept in the attribute be unpacked?
    pub(crate) fn sound(&self) -> bool {
        self.in_fork() || self.unpack_inline().is_ok()
    }

    fn read_fork(
        &self,
        src: &dyn BlockSource,
        base: u64,
        mut at: u64,
        len: usize,
    ) -> Result<Vec<u8>> {
        let damaged = "damaged compressed file: a piece lies outside it";
        ensure!(
            at.checked_add(len as u64)
                .is_some_and(|e| e <= self.fork_len),
            damaged
        );
        if let Some(b) = &self.fork_bytes {
            let b = b.get(at as usize..at as usize + len).context(damaged)?;
            return Ok(b.to_vec());
        }
        let mut out = Vec::with_capacity(len);
        for x in &self.fork {
            if out.len() == len {
                break;
            }
            if at >= x.len {
                at -= x.len;
                continue;
            }
            let n = (x.len - at).min((len - out.len()) as u64) as usize;
            if x.sparse {
                out.resize(out.len() + n, 0);
            } else {
                out.extend(src.read_full(base + x.offset + at, n)?);
            }
            at = 0;
        }
        ensure!(out.len() == len, damaged);
        Ok(out)
    }

    /// Position and size of the first `count` pieces in the resource fork.
    fn pieces(&self, src: &dyn BlockSource, base: u64, count: u64) -> Result<Vec<(u64, u64)>> {
        let damaged = "damaged compressed file: its list of pieces is wrong";
        ensure!(count <= MAX_PIECES && count * 4 <= self.fork_len, damaged);
        let n = count as usize;
        if self.method == 4 {
            // An ordinary resource fork with one resource in it.
            let h = self.read_fork(src, base, 0, 4)?;
            let at = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as u64 + 4;
            let have = le32(&self.read_fork(src, base, at, 4)?, 0) as u64;
            ensure!(have >= count, damaged);
            let t = self.read_fork(src, base, at + 4, n * 8)?;
            return Ok((0..n)
                .map(|i| (at + le32(&t, i * 8) as u64, le32(&t, i * 8 + 4) as u64))
                .collect());
        }
        let first = le32(&self.read_fork(src, base, 0, 4)?, 0) as u64;
        // One entry more than there are pieces: the end of the last one.
        ensure!(first / 4 > count, damaged);
        let t = self.read_fork(src, base, 0, (n + 1) * 4)?;
        (0..n)
            .map(|i| {
                let (a, b) = (le32(&t, i * 4) as u64, le32(&t, i * 4 + 4) as u64);
                Ok((a, b.checked_sub(a).context(damaged)?))
            })
            .collect()
    }

    /// Write the unpacked file. A piece that can't be unpacked becomes zeros,
    /// and that is an error once the rest has been written.
    pub fn write(&self, src: &dyn BlockSource, base: u64, out: &mut dyn Write) -> Result<u64> {
        ensure!(
            self.supported(),
            "stored with an unknown kind of macOS compression"
        );
        if !self.in_fork() {
            out.write_all(&self.unpack_inline()?)?;
            return Ok(self.size);
        }
        let count = self.size.div_ceil(PIECE);
        let mut bad = 0;
        for (i, (at, len)) in self.pieces(src, base, count)?.into_iter().enumerate() {
            let full = (self.size - i as u64 * PIECE).min(PIECE) as usize;
            let piece = || {
                ensure!(len <= 2 * PIECE, "damaged compressed data");
                unpack(
                    self.method,
                    &self.read_fork(src, base, at, len as usize)?,
                    full,
                )
            };
            match piece() {
                Ok(b) => out.write_all(&b)?,
                Err(e) => {
                    bad += 1;
                    if bad == 16 && i == 15 {
                        return Err(e);
                    }
                    out.write_all(&vec![0; full])?;
                }
            }
        }
        if bad > 0 {
            bail!("{bad} of {count} compressed pieces are damaged; they were filled with zeros");
        }
        Ok(self.size)
    }
}

/// Unpack one piece to exactly `full` bytes.
fn unpack(method: u32, raw: &[u8], full: usize) -> Result<Vec<u8>> {
    let damaged = "damaged compressed data";
    let mut out = Vec::new();
    if full == 0 {
        return Ok(out);
    }
    // The first byte tells whether a piece was left as it was.
    let first = *raw.first().context(damaged)?;
    let plain = match method {
        1 => Some(raw),
        3 | 4 if first & 15 == 15 => Some(&raw[1..]),
        7 | 8 if first == 6 => Some(&raw[1..]),
        9 | 10 if first == 0xCC => Some(&raw[1..]),
        11 | 12 if first == 0xFF => Some(&raw[1..]),
        _ => None,
    };
    if let Some(p) = plain {
        return Ok(p.get(..full).context(damaged)?.to_vec());
    }
    match method {
        3 | 4 => {
            flate2::read::ZlibDecoder::new(raw)
                .take(full as u64)
                .read_to_end(&mut out)
                .context(damaged)?;
        }
        7 | 8 => lzvn(raw, full, &mut out).context(damaged)?,
        11 | 12 => lzfse(raw, full, &mut out).context(damaged)?,
        _ => bail!(damaged),
    }
    ensure!(out.len() == full, damaged);
    Ok(out)
}

/// For the fuzzer: an attribute followed by a resource fork.
pub fn unpack_any(data: &[u8]) {
    let (a, f) = data.split_at(data.len().min(16));
    if let Some(mut s) = Stored::parse(a) {
        if s.in_fork() {
            s.fork_len = f.len() as u64;
            s.fork_bytes = Some(f.to_vec());
        } else {
            s.inline = f.to_vec();
        }
        let none = rx_media::MemSource {
            name: String::new(),
            data: vec![],
        };
        let _ = s.write(&none, 0, &mut std::io::sink());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rx_media::MemSource;

    fn attribute(method: u32, size: u64, data: &[u8]) -> Stored {
        let mut b = b"fpmc".to_vec();
        b.extend(method.to_le_bytes());
        b.extend(size.to_le_bytes());
        b.extend(data);
        Stored::parse(&b).unwrap()
    }

    fn zlib(b: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        e.write_all(b).unwrap();
        e.finish().unwrap()
    }

    fn get(s: &Stored, data: Vec<u8>) -> (Result<u64>, Vec<u8>) {
        let src = MemSource {
            name: "m".into(),
            data,
        };
        let mut out = Vec::new();
        let r = s.write(&src, 0, &mut out);
        (r, out)
    }

    #[test]
    fn data_in_the_attribute() {
        for (method, data) in [
            (1, b"hello".to_vec()),
            (3, zlib(b"hello")),
            (3, b"\xFFhello".to_vec()),
            (7, b"\x06hello".to_vec()),
            (7, b"\xE5hello\x06\0\0\0\0\0\0\0".to_vec()),
            (9, b"\xCChello".to_vec()),
            (11, b"\xFFhello".to_vec()),
            (11, b"bvx-\x05\0\0\0hellobvx$".to_vec()),
        ] {
            let s = attribute(method, 5, &data);
            assert!(s.sound());
            assert_eq!(get(&s, vec![]).1, b"hello", "method {method}");
            assert!(!attribute(method, 9, &data).sound());
        }
        assert!(!attribute(3, u64::MAX, b"\xFF").sound());
        assert!(get(&attribute(13, 5, b"hello"), vec![]).0.is_err());
    }

    /// Two pieces in a resource fork that lies in two places on the disk.
    #[test]
    fn data_in_the_fork() {
        let plain: Vec<u8> = (0..70_000u32).map(|i| (i / 300) as u8).collect();
        let (a, b) = (zlib(&plain[..65536]), zlib(&plain[65536..]));
        let mut f = vec![0u8; 256];
        f[2] = 1;
        f.extend([0; 4]);
        f.extend(2u32.to_le_bytes());
        for (at, len) in [(20, a.len()), (20 + a.len(), b.len())] {
            f.extend((at as u32).to_le_bytes());
            f.extend((len as u32).to_le_bytes());
        }
        f.extend(&a);
        f.extend(&b);
        let mut s = attribute(4, 70_000, &[]);
        s.fork_len = f.len() as u64;
        let x = |offset, len| Extent {
            offset,
            len,
            sparse: false,
        };
        s.fork = vec![x(5000, 300), x(0, f.len() as u64 - 300)];
        let mut disk = vec![0u8; 5300];
        disk[..f.len() - 300].copy_from_slice(&f[300..]);
        disk[5000..].copy_from_slice(&f[..300]);
        let (r, out) = get(&s, disk.clone());
        assert_eq!(r.unwrap(), 70_000);
        assert!(out == plain);
        // A damaged first piece costs that piece only.
        disk[5000 + 281] ^= 0xFF;
        let (r, out) = get(&s, disk.clone());
        assert!(r.is_err());
        assert_eq!(out.len(), 70_000);
        assert!(out[65536..] == plain[65536..]);
        // A piece that lies outside the fork.
        disk[5000 + 267] = 0xFF;
        assert!(get(&s, disk).0.is_err());
        s.size = u64::MAX;
        assert!(get(&s, vec![]).0.is_err());
    }
}
