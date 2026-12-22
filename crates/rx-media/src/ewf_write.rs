//! Making E01 evidence images: compressed, checksummed, split into files that
//! fit anywhere, with case details and hashes inside. Laid out like EnCase 6
//! so that EnCase, FTK, X-Ways, Autopsy and libewf open them.
//!
//! Unreadable sectors are stored as zeros and listed in the image. The source
//! is read once, and existing files are never overwritten.

use super::{adler32, hex, segment_path, EwfInfo, MAGIC, SECTION};
use crate::{BlockSource, SECTOR};
use anyhow::{ensure, Context, Result};
use md5::Md5;
use serde::Serialize;
use sha1::{Digest, Sha1};
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

const CHUNK: usize = 32 << 10;
/// Read and compressed together, on all processor cores.
const BATCH: usize = 128 * CHUNK;
/// Older tools accept no more entries in one table.
const TABLE: usize = 16375;
/// Room kept in each file for its tables and closing sections.
const MARGIN: u64 = 1 << 20;
/// Largest file by default: fits on FAT32 and within every tool's limits.
pub const SPLIT: u64 = 1500 << 20;

#[derive(Debug, Clone, Serialize)]
pub struct Created {
    pub files: Vec<PathBuf>,
    pub size: u64,
    pub md5: String,
    pub sha1: String,
    /// Ranges (offset, length) that could not be read, stored as zeros.
    pub bad: Vec<(u64, u64)>,
}

struct Out {
    f: BufWriter<File>,
    at: u64,
}

impl Out {
    fn new(path: &Path, number: usize) -> Result<Self> {
        let f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .with_context(|| format!("creating {}", path.display()))?;
        let mut o = Out {
            f: BufWriter::with_capacity(1 << 20, f),
            at: 0,
        };
        o.put(&MAGIC)?;
        o.put(&[1, number as u8, (number >> 8) as u8, 0, 0])?;
        Ok(o)
    }
    fn put(&mut self, b: &[u8]) -> Result<()> {
        self.f.write_all(b)?;
        self.at += b.len() as u64;
        Ok(())
    }
    /// The last section of a file points to itself.
    fn head(at: u64, kind: &str, body: u64) -> [u8; SECTION] {
        let size = SECTION as u64 + body;
        let next = if matches!(kind, "next" | "done") {
            at
        } else {
            at + size
        };
        let mut s = [0u8; SECTION];
        s[..kind.len()].copy_from_slice(kind.as_bytes());
        s[16..24].copy_from_slice(&next.to_le_bytes());
        s[24..32].copy_from_slice(&size.to_le_bytes());
        let sum = adler32(&s[..72]);
        s[72..].copy_from_slice(&sum.to_le_bytes());
        s
    }
    fn section(&mut self, kind: &str, body: &[u8]) -> Result<()> {
        self.put(&Self::head(self.at, kind, body.len() as u64))?;
        self.put(body)
    }
    fn close(mut self) -> Result<()> {
        self.f.flush()?;
        self.f.get_ref().sync_all()?;
        Ok(())
    }
}

/// Append the checksum that ends most sections.
fn summed(mut b: Vec<u8>) -> Vec<u8> {
    let s = adler32(&b);
    b.extend(s.to_le_bytes());
    b
}

fn deflate(b: &[u8], level: u32) -> Vec<u8> {
    let mut z = flate2::write::ZlibEncoder::new(
        Vec::with_capacity(b.len() / 2),
        flate2::Compression::new(level),
    );
    // Writing to memory does not fail.
    z.write_all(b).expect("memory");
    z.finish().expect("memory")
}

fn pack(b: &[u8]) -> (Vec<u8>, bool) {
    let z = deflate(b, 1);
    if z.len() < b.len() {
        (z, true)
    } else {
        (summed(b.to_vec()), false)
    }
}

/// Year, month, day, hour, minute, second in UTC.
fn date(unix: u64) -> [u64; 6] {
    let (days, s) = (unix / 86400, unix % 86400);
    let z = days + 719_468;
    let era = z / 146_097;
    let d = z % 146_097;
    let y = (d - d / 1460 + d / 36524 - d / 146_096) / 365;
    let doy = d - (365 * y + y / 4 - y / 100);
    let m = (5 * doy + 2) / 153;
    let month = if m < 10 { m + 3 } else { m - 9 };
    [
        y + era * 400 + u64::from(month <= 2),
        month,
        doy - (153 * m + 2) / 5 + 1,
        s / 3600,
        s / 60 % 60,
        s % 60,
    ]
}

/// Case details, in both forms tools look for: UTF-16, and plain text.
fn headers(i: &EwfInfo, now: u64) -> (Vec<u8>, Vec<u8>) {
    let clean = |s: &str| s.replace(['\t', '\r', '\n'], " ");
    let text = |time: &str, end: &str| {
        let values = [
            clean(&i.case_number),
            clean(&i.evidence_number),
            clean(&i.description),
            clean(&i.examiner),
            clean(&i.notes),
            env!("CARGO_PKG_VERSION").into(),
            std::env::consts::OS.into(),
            time.into(),
            time.into(),
            "0".into(),
        ];
        [
            "1",
            "main",
            "c\tn\ta\te\tt\tav\tov\tm\tu\tp",
            &values.join("\t"),
            "",
            "",
        ]
        .join(end)
    };
    let wide: Vec<u8> = std::iter::once(0xFEFF)
        .chain(text(&now.to_string(), "\n").encode_utf16())
        .flat_map(u16::to_le_bytes)
        .collect();
    let d = date(now).map(|n| n.to_string()).join(" ");
    let plain: Vec<u8> = text(&d, "\r\n")
        .chars()
        .map(|c| if c.is_ascii() { c as u8 } else { b'?' })
        .collect();
    (deflate(&wide, 6), deflate(&plain, 6))
}

fn volume(size: u64, chunks: u32, now: u64) -> Vec<u8> {
    let mut v = vec![0u8; 1048];
    v[0] = 1;
    v[4..8].copy_from_slice(&chunks.to_le_bytes());
    v[8..12].copy_from_slice(&((CHUNK as u64 / SECTOR) as u32).to_le_bytes());
    v[12..16].copy_from_slice(&(SECTOR as u32).to_le_bytes());
    v[16..24].copy_from_slice(&(size / SECTOR).to_le_bytes());
    v[36] = 3; // a whole device, read block by block
    v[52] = 1; // fast compression
               // Sectors lost per read error.
    v[56..60].copy_from_slice(&1u32.to_le_bytes());
    // Marks the files of one set as belonging together.
    let id = Md5::digest([now.to_le_bytes(), size.to_le_bytes()].concat());
    v[64..80].copy_from_slice(&id);
    summed(v)
}

/// Fill `buf` from the source; what cannot be read becomes zeros.
fn fill(src: &dyn BlockSource, at: u64, buf: &mut [u8], bad: &mut Vec<(u64, u64)>) {
    if src.read_at(at, buf).is_ok() {
        return;
    }
    let step = if buf.len() > CHUNK {
        CHUNK
    } else {
        SECTOR as usize
    };
    if buf.len() > step {
        for (i, b) in buf.chunks_mut(step).enumerate() {
            fill(src, at + (i * step) as u64, b, bad);
        }
        return;
    }
    // One sector: try once more before giving up on it.
    if src.read_at(at, buf).is_err() {
        buf.fill(0);
        match bad.last_mut() {
            Some(l) if l.0 + l.1 == at => l.1 += buf.len() as u64,
            _ => bad.push((at, buf.len() as u64)),
        }
    }
}

/// Image `src` into `dest` (`name.E01`, then `.E02`…). `progress` gets the
/// position and the unreadable bytes so far, and returns false to stop; then
/// the unfinished files are removed and `None` comes back.
pub fn create(
    src: &dyn BlockSource,
    dest: &Path,
    info: &EwfInfo,
    split: u64,
    mut progress: impl FnMut(u64, u64) -> bool,
) -> Result<Option<Created>> {
    let e01 = dest.extension().and_then(|e| e.to_str());
    ensure!(
        e01.is_some_and(|e| e.eq_ignore_ascii_case("e01")),
        "the name of an evidence image must end in .E01"
    );
    let size = src.size();
    ensure!(
        size > 0 && size.is_multiple_of(SECTOR),
        "the source is not a whole number of sectors"
    );
    ensure!(split >= 2 * MARGIN, "the files would be too small");
    let mut files = Vec::new();
    let r = write(src, dest, info, split, &mut files, &mut progress);
    if !matches!(r, Ok(Some(_))) {
        for f in &files {
            let _ = std::fs::remove_file(f);
        }
    }
    r
}

fn write(
    src: &dyn BlockSource,
    dest: &Path,
    info: &EwfInfo,
    split: u64,
    files: &mut Vec<PathBuf>,
    progress: &mut dyn FnMut(u64, u64) -> bool,
) -> Result<Option<Created>> {
    let size = src.size();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let chunks = u32::try_from(size.div_ceil(CHUNK as u64)).context("the source is too large")?;
    let vol = volume(size, chunks, now);
    let mut out = Out::new(dest, 1)?;
    files.push(dest.to_path_buf());
    let (wide, plain) = headers(info, now);
    out.section("header2", &wide)?;
    out.section("header2", &wide)?;
    out.section("header", &plain)?;
    out.section("volume", &vol)?;

    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    let (mut md5, mut sha1) = (Md5::new(), Sha1::new());
    let mut bad: Vec<(u64, u64)> = Vec::new();
    let mut buf = vec![0u8; BATCH];
    let mut ready: std::collections::VecDeque<(Vec<u8>, bool)> = Default::default();
    let mut at = 0u64;
    while at < size || !ready.is_empty() {
        // One run of chunks with its table.
        let start = out.at;
        out.put(&[0; SECTION])?;
        let mut table: Vec<u32> = Vec::with_capacity(TABLE);
        while table.len() < TABLE && out.at + MARGIN < split {
            if ready.is_empty() {
                if at >= size {
                    break;
                }
                let lost: u64 = bad.iter().map(|b| b.1).sum();
                if !progress(at, lost) {
                    return Ok(None);
                }
                let n = (size - at).min(BATCH as u64) as usize;
                fill(src, at, &mut buf[..n], &mut bad);
                md5.update(&buf[..n]);
                sha1.update(&buf[..n]);
                let share = n.div_ceil(CHUNK).div_ceil(cores) * CHUNK;
                std::thread::scope(|s| {
                    let jobs: Vec<_> = buf[..n]
                        .chunks(share)
                        .map(|part| s.spawn(|| part.chunks(CHUNK).map(pack).collect::<Vec<_>>()))
                        .collect();
                    for j in jobs {
                        ready.extend(j.join().expect("compression"));
                    }
                });
                at += n as u64;
            }
            let (data, packed) = ready.pop_front().expect("filled above");
            table.push((out.at - start) as u32 | u32::from(packed) << 31);
            out.put(&data)?;
        }
        let end = out.at;
        let head = Out::head(start, "sectors", end - start - SECTION as u64);
        out.f.seek(SeekFrom::Start(start))?;
        out.f.write_all(&head)?;
        out.f.seek(SeekFrom::Start(end))?;

        let mut t = (table.len() as u32).to_le_bytes().to_vec();
        t.extend([0; 4]);
        t.extend(start.to_le_bytes());
        t.extend([0; 4]);
        let mut t = summed(t);
        t.extend(summed(table.iter().flat_map(|e| e.to_le_bytes()).collect()));
        out.section("table", &t)?;
        out.section("table2", &t)?;

        if (at < size || !ready.is_empty()) && out.at + MARGIN >= split {
            out.section("next", &[])?;
            let n = files.len() + 1;
            let path =
                segment_path(dest, n).context("too many files; choose a larger file size")?;
            let old = std::mem::replace(&mut out, Out::new(&path, n)?);
            files.push(path);
            old.close()?;
            out.section("data", &vol)?;
        }
    }
    if !bad.is_empty() {
        let mut e = (bad.len() as u32).to_le_bytes().to_vec();
        e.extend([0; 512]);
        let mut e = summed(e);
        e.extend(summed(
            bad.iter()
                .flat_map(|b| [(b.0 / SECTOR) as u32, (b.1 / SECTOR) as u32])
                .flat_map(u32::to_le_bytes)
                .collect(),
        ));
        out.section("error2", &e)?;
    }
    let (md5, sha1) = (md5.finalize(), sha1.finalize());
    let mut d = md5.to_vec();
    d.extend(sha1);
    d.extend([0; 40]);
    out.section("digest", &summed(d))?;
    let mut h = md5.to_vec();
    h.extend([0; 16]);
    out.section("hash", &summed(h))?;
    out.section("done", &[])?;
    out.close()?;
    progress(size, bad.iter().map(|b| b.1).sum());
    Ok(Some(Created {
        files: files.clone(),
        size,
        md5: hex(&md5),
        sha1: hex(&sha1),
        bad,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MediaError, MemSource};

    /// Noise in the first half, so some chunks do not compress.
    fn sample(n: usize) -> Vec<u8> {
        let mut x = 7u32;
        (0..n)
            .map(|i| {
                x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
                if i < n / 2 {
                    (x >> 16) as u8
                } else {
                    (i / 1000) as u8
                }
            })
            .collect()
    }

    #[test]
    fn makes_split_images_that_verify() {
        let data = sample(9 << 20 | 512);
        let src = MemSource {
            name: "m".into(),
            data: data.clone(),
        };
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("x.E01");
        let info = EwfInfo {
            case_number: "42\tb".into(),
            examiner: "Zoë".into(),
            ..Default::default()
        };
        let c = create(&src, &p, &info, 2 * MARGIN, |_, _| true)
            .unwrap()
            .unwrap();
        assert!(c.files.len() > 2, "{:?}", c.files);
        let back = crate::FileSource::open(&p).unwrap();
        assert_eq!(back.read_vec(0, data.len()).unwrap(), data);
        let e = back.evidence().unwrap();
        assert_eq!((&*e.info.case_number, &*e.info.examiner), ("42 b", "Zoë"));
        let v = e.verify(|_, _| {});
        assert_eq!(v.matches, Some(true));
        assert_eq!((v.md5, v.sha1), (c.md5, c.sha1));
        // Never over an existing image.
        assert!(create(&src, &p, &info, SPLIT, |_, _| true).is_err());
        assert!(p.exists());
    }

    struct Flaky(MemSource);
    impl BlockSource for Flaky {
        fn size(&self) -> u64 {
            self.0.size()
        }
        fn read_at(&self, o: u64, b: &mut [u8]) -> crate::Result<()> {
            if o < 41472 && o + b.len() as u64 > 40960 {
                return Err(MediaError::Io {
                    offset: o,
                    source: std::io::Error::other("bad"),
                });
            }
            self.0.read_at(o, b)
        }
        fn describe(&self) -> String {
            "flaky".into()
        }
    }

    #[test]
    fn unreadable_sectors_are_listed_and_stopping_cleans_up() {
        let data = sample(100 << 10);
        let src = Flaky(MemSource {
            name: "m".into(),
            data: data.clone(),
        });
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("x.E01");
        let info = EwfInfo::default();
        assert!(create(&src, &p, &info, SPLIT, |_, _| false)
            .unwrap()
            .is_none());
        assert!(!p.exists());
        let c = create(&src, &p, &info, SPLIT, |_, _| true)
            .unwrap()
            .unwrap();
        assert_eq!(c.bad, [(40960, 512)]);
        let back = crate::FileSource::open(&p).unwrap();
        let got = back.read_vec(0, data.len()).unwrap();
        assert_eq!(got[..40960], data[..40960]);
        assert_eq!(got[40960..41472], [0; 512]);
        assert_eq!(got[41472..], data[41472..]);
    }

    #[test]
    fn dates() {
        assert_eq!(date(0), [1970, 1, 1, 0, 0, 0]);
        assert_eq!(date(1_709_210_096), [2024, 2, 29, 12, 34, 56]);
    }
}
