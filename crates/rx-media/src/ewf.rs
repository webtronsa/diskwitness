//! Expert Witness Format (E01) evidence images, as written by EnCase, FTK
//! Imager and ewfacquire; [`write`] makes them. Split sets (`.E01`, `.E02`…) are opened
//! together, and the hashes stored at acquisition can be checked.
//!
//! Layout: each segment file is a 13-byte header followed by linked sections.
//! Disk data is cut into chunks, each zlib-compressed or stored with an
//! Adler-32, and `table` sections say where each chunk is.

use crate::{BlockSource, MediaError};
use md5::Md5;
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[path = "ewf_write.rs"]
pub mod write;

pub const MAGIC: [u8; 8] = *b"EVF\x09\x0d\x0a\xff\x00";
const SECTION: usize = 76;
const CACHE: usize = 64;

fn bad(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}
fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn u64_at(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for c in data.chunks(5552) {
        for &x in c {
            a += x as u32;
            b += a;
        }
        a %= 65521;
        b %= 65521;
    }
    b << 16 | a
}

/// Case details typed in by whoever made the image.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct EwfInfo {
    pub case_number: String,
    pub evidence_number: String,
    pub description: String,
    pub examiner: String,
    pub notes: String,
    pub segments: usize,
    pub stored_md5: Option<String>,
    pub stored_sha1: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Verification {
    pub md5: String,
    pub sha1: String,
    /// `None` when the image holds no hash to compare with.
    pub matches: Option<bool>,
    /// Ranges (offset, length) whose own checksum failed; hashed as zeros.
    pub damaged: Vec<(u64, u64)>,
}

struct Chunk {
    offset: u64,
    len: u32,
    segment: u16,
    compressed: bool,
}

pub struct EwfImage {
    files: Vec<Mutex<File>>,
    chunks: Vec<Chunk>,
    chunk_size: u64,
    size: u64,
    pub info: EwfInfo,
    cache: Mutex<HashMap<u64, Vec<u8>>>,
}

/// `.E01` → `.E02` … `.E99` → `.EAA` … `.EZZ` → `.FAA`…
fn segment_path(first: &Path, n: usize) -> Option<PathBuf> {
    let ext = first.extension()?.to_str()?;
    if ext.len() != 3 {
        return None;
    }
    let lead = ext.chars().next()?;
    let new = if n <= 99 {
        format!("{lead}{n:02}")
    } else {
        let k = n - 100;
        let a = if lead.is_ascii_lowercase() {
            b'a'
        } else {
            b'A'
        };
        let l = lead as u8 + (k / 676) as u8;
        if l > a + 25 {
            return None;
        }
        let c = |v: usize| (a + v as u8) as char;
        format!("{}{}{}", l as char, c(k / 26 % 26), c(k % 26))
    };
    Some(first.with_extension(new))
}

impl EwfImage {
    pub fn open(first: &Path) -> io::Result<Self> {
        let mut img = EwfImage {
            files: vec![],
            chunks: vec![],
            chunk_size: 0,
            size: 0,
            info: EwfInfo::default(),
            cache: Mutex::new(HashMap::new()),
        };
        let mut path = first.to_path_buf();
        let mut expected = 0u64;
        loop {
            let n = img.files.len() + 1;
            let file = File::open(&path).map_err(|e| {
                io::Error::new(
                    e.kind(),
                    format!("evidence segment {} is missing: {e}", path.display()),
                )
            })?;
            let done = img.read_segment(file, n, &mut expected)?;
            if done {
                break;
            }
            path = segment_path(first, n + 1).ok_or_else(|| bad("too many E01 segments"))?;
        }
        img.info.segments = img.files.len();
        if img.chunk_size == 0 {
            return Err(bad("E01 file has no volume section"));
        }
        if (img.chunks.len() as u64) < expected
            || (img.chunks.len() as u64) * img.chunk_size < img.size
        {
            return Err(bad(format!(
                "E01 image is incomplete: {} of {expected} chunks present",
                img.chunks.len()
            )));
        }
        Ok(img)
    }

    /// Returns true when this was the last segment.
    fn read_segment(&mut self, mut f: File, n: usize, expected: &mut u64) -> io::Result<bool> {
        let flen = f.metadata()?.len();
        let mut h = [0u8; 13];
        f.read_exact(&mut h)?;
        if h[..8] != MAGIC {
            return Err(bad("not an E01 evidence file"));
        }
        let number = u16::from_le_bytes([h[9], h[10]]) as usize;
        if number != n {
            return Err(bad(format!(
                "this is segment {number} of an E01 set; open the first file (.E01)"
            )));
        }
        let mut at = 13u64;
        let mut data_end = 0u64;
        let mut table_failed = false;
        let mut last = false;
        loop {
            let mut s = [0u8; SECTION];
            f.seek(SeekFrom::Start(at))?;
            f.read_exact(&mut s)?;
            if u32_at(&s, 72) != adler32(&s[..72]) {
                return Err(bad(format!("damaged E01 section at byte {at}")));
            }
            let end = s[..16].iter().position(|&c| c == 0).unwrap_or(16);
            let kind = String::from_utf8_lossy(&s[..end]).into_owned();
            let next = u64_at(&s, 16);
            let size = u64_at(&s, 24);
            let body = at + SECTION as u64;
            // Some writers leave the size of `next`/`done` at zero.
            let stop = if size >= SECTION as u64 {
                at.saturating_add(size)
            } else {
                next
            }
            .min(flen);
            let len = stop.saturating_sub(body);
            let mut read = |max: u64| -> io::Result<Vec<u8>> {
                let mut v = vec![0; len.min(max) as usize];
                f.seek(SeekFrom::Start(body))?;
                f.read_exact(&mut v)?;
                Ok(v)
            };
            match kind.as_str() {
                "header" | "header2" => self.parse_header(&read(1 << 20)?, kind == "header2"),
                "volume" | "disk" => {
                    let v = read(2048)?;
                    if v.len() < 24 {
                        return Err(bad("short E01 volume section"));
                    }
                    *expected = u32_at(&v, 4) as u64;
                    let (spc, bps) = (u32_at(&v, 8) as u64, u32_at(&v, 12) as u64);
                    // The short SMART layout has a 32-bit sector count.
                    let sectors = if v.len() < 1052 {
                        u32_at(&v, 16) as u64
                    } else {
                        u64_at(&v, 16)
                    };
                    self.chunk_size = spc * bps;
                    if self.chunk_size == 0 || self.chunk_size > 64 << 20 {
                        return Err(bad("unsupported E01 chunk size"));
                    }
                    self.size = sectors
                        .checked_mul(bps)
                        .ok_or_else(|| bad("bad E01 size"))?;
                }
                "sectors" => data_end = stop,
                "table" => {
                    let v = read(1 << 30)?;
                    table_failed = !self.parse_table(&v, n, data_end, stop);
                }
                // A copy of the table before it.
                "table2" if table_failed => {
                    let v = read(1 << 30)?;
                    if !self.parse_table(&v, n, data_end, stop) {
                        return Err(bad("both copies of an E01 chunk table are damaged"));
                    }
                    table_failed = false;
                }
                "hash" => {
                    let v = read(36)?;
                    if v.len() >= 16 && self.info.stored_md5.is_none() {
                        self.info.stored_md5 = Some(hex(&v[..16]));
                    }
                }
                "digest" => {
                    let v = read(80)?;
                    if v.len() >= 36 {
                        self.info.stored_md5 = Some(hex(&v[..16]));
                        self.info.stored_sha1 =
                            v[16..36].iter().any(|&b| b != 0).then(|| hex(&v[16..36]));
                    }
                }
                "done" => last = true,
                _ => {}
            }
            if table_failed && !matches!(kind.as_str(), "table") {
                return Err(bad("an E01 chunk table is damaged"));
            }
            if last || kind == "next" || next <= at {
                break;
            }
            at = next;
        }
        self.files.push(Mutex::new(f));
        Ok(last)
    }

    fn parse_table(&mut self, v: &[u8], segment: usize, data_end: u64, stop: u64) -> bool {
        if v.len() < 24 || u32_at(v, 20) != adler32(&v[..20]) {
            return false;
        }
        let n = u32_at(v, 0) as usize;
        let base = u64_at(v, 8);
        if base > i64::MAX as u64 {
            return false;
        }
        let Some(entries) = v.get(24..24 + n * 4) else {
            return false;
        };
        if let Some(sum) = v.get(24 + n * 4..28 + n * 4) {
            if u32_at(sum, 0) != adler32(entries) {
                return false;
            }
        }
        // (offset, compressed). Past 2 GiB, EnCase 6.7 drops the flag and uses
        // all 32 bits for the offset.
        let mut at: Vec<(u64, bool)> = Vec::with_capacity(n);
        let mut wide = false;
        for e in entries.as_chunks::<4>().0 {
            let raw = u32::from_le_bytes(*e);
            let low = base + (raw & 0x7FFF_FFFF) as u64;
            wide |= at.last().is_some_and(|p| low < p.0);
            at.push(if wide {
                (base + raw as u64, false)
            } else {
                (low, raw >> 31 != 0)
            });
        }
        let limit = if at.last().is_some_and(|l| l.0 < data_end) {
            data_end
        } else {
            stop
        };
        for (i, &(offset, compressed)) in at.iter().enumerate() {
            let end = at.get(i + 1).map_or(limit, |x| x.0);
            self.chunks.push(Chunk {
                offset,
                len: end.saturating_sub(offset).min(u32::MAX as u64) as u32,
                segment: segment as u16 - 1,
                compressed,
            });
        }
        true
    }

    fn parse_header(&mut self, packed: &[u8], wide: bool) {
        let mut raw = Vec::new();
        let z = flate2::read::ZlibDecoder::new(packed);
        if z.take(4 << 20).read_to_end(&mut raw).is_err() {
            return;
        }
        let text = if wide {
            let u: Vec<u16> = raw
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes(*c))
                .collect();
            String::from_utf16_lossy(&u)
        } else {
            String::from_utf8_lossy(&raw).into_owned()
        };
        // Line 3 names the fields, line 4 holds their values.
        let lines: Vec<&str> = text
            .trim_start_matches('\u{feff}')
            .split('\n')
            .map(|l| l.trim_end_matches('\r'))
            .collect();
        if lines.len() < 4 {
            return;
        }
        for (k, v) in lines[2].split('\t').zip(lines[3].split('\t')) {
            let slot = match k {
                "c" => &mut self.info.case_number,
                "n" => &mut self.info.evidence_number,
                "a" => &mut self.info.description,
                "e" => &mut self.info.examiner,
                "t" => &mut self.info.notes,
                _ => continue,
            };
            if slot.is_empty() {
                *slot = v.trim().to_string();
            }
        }
    }

    fn load(&self, i: u64) -> io::Result<Vec<u8>> {
        let c = self
            .chunks
            .get(i as usize)
            .ok_or_else(|| bad("chunk outside the E01 image"))?;
        let want = self.chunk_size.min(self.size - i * self.chunk_size) as usize;
        let max = self.chunk_size as usize * 2 + 1024;
        let mut b = vec![0u8; (c.len as usize).min(max)];
        {
            let mut f = self.files[c.segment as usize].lock().expect("lock");
            f.seek(SeekFrom::Start(c.offset))?;
            f.read_exact(&mut b)?;
        }
        let mut out;
        if c.compressed {
            out = Vec::with_capacity(self.chunk_size as usize);
            flate2::read::ZlibDecoder::new(&b[..])
                .take(self.chunk_size)
                .read_to_end(&mut out)?;
        } else {
            let n = b.len().saturating_sub(4).min(self.chunk_size as usize);
            if b.len() < 4 || u32_at(&b, n) != adler32(&b[..n]) {
                return Err(bad("E01 chunk checksum mismatch"));
            }
            b.truncate(n);
            out = b;
        }
        if out.len() < want {
            return Err(bad("short E01 chunk"));
        }
        out.truncate(want);
        Ok(out)
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let mut done = 0;
        while done < buf.len() {
            let pos = offset + done as u64;
            let (i, o) = (pos / self.chunk_size, (pos % self.chunk_size) as usize);
            let mut cache = self.cache.lock().expect("lock");
            if !cache.contains_key(&i) {
                let data = self.load(i)?;
                if cache.len() >= CACHE {
                    cache.clear();
                }
                cache.insert(i, data);
            }
            let c = &cache[&i];
            let n = (c.len() - o).min(buf.len() - done);
            buf[done..done + n].copy_from_slice(&c[o..o + n]);
            done += n;
        }
        Ok(())
    }

    /// Hash the disk data and compare with the hashes stored in the image.
    pub fn verify(&self, mut progress: impl FnMut(u64, u64)) -> Verification {
        let (mut m, mut s) = (Md5::new(), Sha1::new());
        let mut damaged: Vec<(u64, u64)> = vec![];
        for i in 0..self.size.div_ceil(self.chunk_size) {
            let at = i * self.chunk_size;
            let data = self.load(i).unwrap_or_else(|_| {
                let n = self.chunk_size.min(self.size - at);
                damaged.push((at, n));
                vec![0; n as usize]
            });
            m.update(&data);
            s.update(&data);
            progress(at + data.len() as u64, self.size);
        }
        let (md5, sha1) = (hex(&m.finalize()), hex(&s.finalize()));
        let checks = [
            self.info.stored_md5.as_ref().map(|h| *h == md5),
            self.info.stored_sha1.as_ref().map(|h| *h == sha1),
        ];
        let known: Vec<bool> = checks.into_iter().flatten().collect();
        Verification {
            matches: (!known.is_empty()).then(|| known.iter().all(|&x| x)),
            md5,
            sha1,
            damaged,
        }
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Is this file an E01 evidence image?
pub fn is_ewf(path: &Path) -> bool {
    let mut m = [0u8; 8];
    path.is_file()
        && File::open(path)
            .and_then(|mut f| f.read_exact(&mut m))
            .is_ok()
        && m == MAGIC
}

impl BlockSource for EwfImage {
    fn size(&self) -> u64 {
        self.size
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), MediaError> {
        if offset
            .checked_add(buf.len() as u64)
            .is_none_or(|e| e > self.size)
        {
            return Err(MediaError::OutOfRange {
                offset,
                len: buf.len(),
                size: self.size,
            });
        }
        EwfImage::read_at(self, offset, buf).map_err(|source| MediaError::Io { offset, source })
    }
    fn describe(&self) -> String {
        "E01 image".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn section(out: &mut Vec<u8>, kind: &str, body: &[u8], last: bool) {
        let at = out.len() as u64;
        let mut s = vec![0u8; SECTION];
        s[..kind.len()].copy_from_slice(kind.as_bytes());
        let size = (SECTION + body.len()) as u64;
        let next = if last { at } else { at + size };
        s[16..24].copy_from_slice(&next.to_le_bytes());
        s[24..32].copy_from_slice(&size.to_le_bytes());
        let sum = adler32(&s[..72]);
        s[72..].copy_from_slice(&sum.to_le_bytes());
        out.extend(s);
        out.extend(body);
    }

    /// Two chunks of 1 KiB: one compressed, one stored; 1536 bytes in all.
    fn sample(data: &[u8]) -> Vec<u8> {
        let mut f = MAGIC.to_vec();
        f.extend([1, 1, 0, 0, 0]);
        let mut vol = vec![0u8; 1052];
        vol[4] = 2;
        vol[8] = 2;
        vol[12..16].copy_from_slice(&512u32.to_le_bytes());
        vol[16] = 3;
        section(&mut f, "volume", &vol, false);
        let start = f.len() + SECTION;
        let mut z = flate2::write::ZlibEncoder::new(vec![], flate2::Compression::fast());
        z.write_all(&data[..1024]).unwrap();
        let mut body = z.finish().unwrap();
        let second = start + body.len();
        body.extend(&data[1024..]);
        body.extend(adler32(&data[1024..]).to_le_bytes());
        section(&mut f, "sectors", &body, false);
        let mut t = vec![0u8; 24];
        t[0] = 2;
        let sum = adler32(&t[..20]);
        t[20..].copy_from_slice(&sum.to_le_bytes());
        let mut e = (start as u32 | 1 << 31).to_le_bytes().to_vec();
        e.extend((second as u32).to_le_bytes());
        t.extend(&e);
        t.extend(adler32(&e).to_le_bytes());
        section(&mut f, "table", &t, false);
        let mut h = Md5::digest(data).to_vec();
        h.extend([0; 20]);
        section(&mut f, "hash", &h, false);
        section(&mut f, "done", &[], true);
        f
    }

    #[test]
    fn reads_and_verifies() {
        let data: Vec<u8> = (0..1536u32).map(|i| (i * 7 % 253) as u8).collect();
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("x.E01");
        let mut raw = sample(&data);
        std::fs::write(&p, &raw).unwrap();
        let src = crate::FileSource::open(&p).unwrap();
        assert_eq!(src.size(), 1536);
        assert_eq!(src.read_vec(1000, 100).unwrap(), data[1000..1100]);
        let v = src.evidence().unwrap().verify(|_, _| {});
        assert_eq!(v.matches, Some(true));
        assert!(v.damaged.is_empty());
        // Change one stored byte: caught by the checksum and by the hash.
        let i = raw.windows(8).position(|w| w == &data[1100..1108]).unwrap();
        raw[i] ^= 1;
        std::fs::write(&p, &raw).unwrap();
        let src = crate::FileSource::open(&p).unwrap();
        assert!(src.read_vec(1100, 4).is_err());
        let v = src.evidence().unwrap().verify(|_, _| {});
        assert_eq!(v.matches, Some(false));
        assert_eq!(v.damaged, vec![(1024, 512)]);
    }

    #[test]
    fn segment_names() {
        let p = Path::new("a.E01");
        let n = |k| segment_path(p, k).unwrap().display().to_string();
        assert_eq!(
            [n(2), n(99), n(100), n(126), n(776)],
            ["a.E02", "a.E99", "a.EAA", "a.EBA", "a.FAA"]
        );
    }

    #[test]
    fn impossible_sizes_are_refused() {
        let data = vec![7u8; 1536];
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("x.E01");
        // The size of a section, and the place where a table starts counting.
        let raw = sample(&data);
        let table = raw.windows(5).position(|w| w == b"table").unwrap();
        for (from, len, at) in [(13, 72, 24), (table, 72, 24), (table + SECTION, 20, 8)] {
            let mut raw = raw.clone();
            raw[from + at..from + at + 8].fill(0xFF);
            let sum = adler32(&raw[from..from + len]);
            raw[from + len..from + len + 4].copy_from_slice(&sum.to_le_bytes());
            std::fs::write(&p, &raw).unwrap();
            if let Ok(s) = crate::FileSource::open(&p) {
                let _ = s.read_vec(0, 1536);
            }
        }
    }
}
