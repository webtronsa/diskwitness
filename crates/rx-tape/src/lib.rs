//! Backup tapes, read only: from a drive, or from an image of the tape.
//!
//! A tape is a row of blocks of any size, with marks in between that end each
//! "tape file". A [`Reel`] gives those blocks; `tar`, `mtf` and `ltfs` find the
//! files in them and hand them to a [`Sink`].

mod drive;
mod image;
mod ltfs;
mod lzs;
mod mtf;
mod save;
mod stream;
mod tar;
mod xml;

pub use save::{clean, Save};

use anyhow::{bail, Context, Result};
use serde::Serialize;
use std::io::Write;
use std::path::{Path, PathBuf};
use stream::Stream;

/// The largest block any tape drive writes.
pub const MAX_BLOCK: usize = 16 << 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Object {
    Data(Vec<u8>),
    /// The end of a tape file.
    Mark,
    /// A block that could not be read properly, with what was read of it.
    Bad(Vec<u8>),
    End,
}

/// A tape, or an image of one.
pub trait Reel {
    fn name(&self) -> String;
    fn partitions(&mut self) -> u32 {
        1
    }
    /// Go to a block. Marks count as blocks, as they do on the drive.
    fn seek(&mut self, partition: u32, block: u64) -> Result<()>;
    /// The number of the block that comes next.
    fn block(&self) -> u64;
    fn read(&mut self) -> Result<Object>;
    /// Go past the next mark; false if there is none.
    fn to_mark(&mut self) -> Result<bool>;
    /// Things the user should know, such as damage.
    fn notes(&mut self) -> Vec<String> {
        Vec::new()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    File,
    Folder,
    Symlink,
    Hardlink,
    /// Devices and pipes: listed, never created.
    Other,
}

#[derive(Debug, Clone, Serialize)]
pub struct Entry {
    /// As stored on the tape, with `/` between folders. Not safe to use as it is.
    pub path: String,
    pub kind: Kind,
    pub size: u64,
    /// Seconds since 1970.
    pub modified: Option<i64>,
    /// Where a link points.
    pub link: Option<String>,
    pub format: &'static str,
    /// Deleted or replaced later: the last LTFS index that still had it.
    pub older: Option<u64>,
}

/// Receives what is found. Every `start` is followed by one `finish`.
pub trait Sink {
    /// False if the contents are not wanted.
    fn start(&mut self, e: &Entry) -> Result<bool>;
    fn write(&mut self, at: u64, data: &[u8]) -> Result<()>;
    /// `size` is given when the file is longer than what was written.
    fn finish(&mut self, size: Option<u64>, damage: Option<&str>) -> Result<()>;
    fn note(&mut self, text: String);
}

#[derive(Debug, Clone, Default)]
pub struct Options {
    /// Include files that were deleted or replaced later (LTFS).
    pub older: bool,
}

/// Open a drive or an image. `block_size` is for plain images, which do not say.
pub fn open(path: &Path, block_size: usize) -> Result<Vec<Box<dyn Reel>>> {
    if drive::is_drive(path) {
        return Ok(vec![drive::open(path)?]);
    }
    let mut all = vec![image::open(path, block_size)?];
    for n in 1..4 {
        let p = partition_name(path, n);
        if p.is_file() {
            all.push(image::open(&p, block_size)?);
        }
    }
    Ok(all)
}

/// Image formats have no partitions, so each further one gets its own file.
fn partition_name(first: &Path, n: u32) -> PathBuf {
    first.with_extension(format!("p{n}.tap"))
}

/// Find the files on one or more tapes. Tapes of one set go in order.
pub fn read(reels: &mut [Box<dyn Reel>], opt: &Options, sink: &mut dyn Sink) -> Result<()> {
    let done = ltfs::read(reels, opt, sink)?;
    let mut tar = tar::Reader::default();
    let mut mtf = mtf::Reader::default();
    let mut archives = 0;
    for (i, reel) in reels.iter_mut().enumerate() {
        if done.contains(&i) {
            continue;
        }
        for partition in 0..reel.partitions() {
            if let Err(e) = reel.seek(partition, 0) {
                sink.note(format!("{}: {e:#}", reel.name()));
                continue;
            }
            let mut number = 0;
            loop {
                let mut s = Stream::new(reel.as_mut());
                number += 1;
                if !s.peek(1)?.is_empty() {
                    let (what, skip) = probe(s.peek(1 << 20)?);
                    if skip > 0 {
                        sink.note(format!(
                            "tape file {number}: the first {skip} bytes are damaged or unknown"
                        ));
                        s.skip(skip as u64)?;
                    }
                    match what {
                        What::Tar => {
                            if !tar.waiting() {
                                archives += 1;
                            }
                            let folder = match archives {
                                0 | 1 => String::new(),
                                n => format!("archive {n}/"),
                            };
                            tar.read(&mut s, &folder, sink)?;
                        }
                        What::Mtf => {
                            s.across_marks();
                            mtf.read(&mut s, sink)?;
                        }
                        What::Unknown => raw(&mut s, number, sink)?,
                    }
                    s.skip(u64::MAX)?;
                }
                let bad = s.bad;
                let end = s.at_end();
                if bad > 0 {
                    sink.note(format!(
                        "tape file {number}: {bad} block(s) could not be read"
                    ));
                }
                if end {
                    break;
                }
            }
        }
    }
    tar.end(sink)?;
    mtf.end(sink)?;
    for r in reels {
        for n in r.notes() {
            sink.note(format!("{}: {n}", r.name()));
        }
    }
    Ok(())
}

enum What {
    Tar,
    Mtf,
    Unknown,
}

/// What a tape file holds, and where that starts.
fn probe(b: &[u8]) -> (What, usize) {
    let packed: [&[u8]; 5] = [
        b"\x1f\x8b",
        b"BZh",
        b"\xfd7zXZ",
        b"PK\x03\x04",
        b"\x28\xb5\x2f\xfd",
    ];
    if packed.iter().any(|m| b.starts_with(m)) {
        return (What::Unknown, 0);
    }
    let mut at = 0;
    while let Some(b) = b.get(at..).filter(|b| b.len() >= 52) {
        if mtf::is_block(b) {
            return (What::Mtf, at);
        }
        if tar::is_header(b, at > 0) {
            return (What::Tar, at);
        }
        at += 512;
    }
    (What::Unknown, 0)
}

/// A tape file in no format known here is still worth keeping whole.
fn raw(s: &mut Stream, number: u32, sink: &mut dyn Sink) -> Result<()> {
    let want = sink.start(&Entry {
        path: format!("tape file {number}.bin"),
        kind: Kind::File,
        size: 0,
        modified: None,
        link: None,
        format: "unknown",
        older: None,
    })?;
    let mut at = 0;
    loop {
        let b = s.peek(1 << 16)?;
        if b.is_empty() {
            break;
        }
        if want {
            sink.write(at, b)?;
        }
        let n = b.len() as u64;
        at += n;
        s.skip(n)?;
    }
    let bad = s.damaged(0, s.at);
    sink.finish(
        Some(at),
        bad.then_some("unreadable blocks were filled with zeros"),
    )
}

/// What [`copy`] did.
#[derive(Debug, Default, Serialize)]
pub struct Copied {
    pub source: String,
    pub files: Vec<PathBuf>,
    pub blocks: u64,
    pub bytes: u64,
    /// Partition and block number of what could not be read.
    pub unreadable: Vec<(u32, u64)>,
    pub notes: Vec<String>,
}

/// Copy a tape to a .tap image, going on past unreadable blocks. They are
/// marked as such in the image and listed in `<dest>.map.json`.
pub fn copy(
    reel: &mut dyn Reel,
    dest: &Path,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<Copied> {
    let mut c = Copied {
        source: reel.name(),
        ..Copied::default()
    };
    for partition in 0..reel.partitions() {
        let path = match partition {
            0 => dest.to_path_buf(),
            n => partition_name(dest, n),
        };
        let file = std::fs::File::create_new(&path)
            .with_context(|| format!("creating {} (it must not exist yet)", path.display()))?;
        c.files.push(path);
        let mut w = std::io::BufWriter::with_capacity(1 << 20, file);
        reel.seek(partition, 0)?;
        loop {
            let block = reel.block();
            let (head, data) = match reel.read()? {
                Object::End => break,
                Object::Mark => {
                    w.write_all(&[0; 4])?;
                    continue;
                }
                Object::Data(d) if d.is_empty() => continue,
                Object::Data(d) => (d.len() as u32, d),
                Object::Bad(d) => {
                    if c.unreadable.len() < 1_000_000 {
                        c.unreadable.push((partition, block));
                    }
                    (d.len() as u32 | 0x8000_0000, d)
                }
            };
            if data.len() > MAX_BLOCK {
                bail!("a block is larger than any tape block can be");
            }
            w.write_all(&head.to_le_bytes())?;
            w.write_all(&data)?;
            if data.len() % 2 == 1 {
                w.write_all(&[0])?;
            }
            w.write_all(&head.to_le_bytes())?;
            c.blocks += 1;
            c.bytes += data.len() as u64;
            progress(c.blocks, c.bytes);
        }
        w.write_all(&[0xff; 4])?;
        w.flush()?;
    }
    c.notes = reel.notes();
    let mut map = dest.as_os_str().to_owned();
    map.push(".map.json");
    std::fs::write(map, serde_json::to_vec_pretty(&c)?)?;
    Ok(c)
}

/// Seconds since 1970.
fn epoch(y: i64, mo: i64, d: i64, h: i64, mi: i64, s: i64) -> Option<i64> {
    if !(1..=9999).contains(&y) || !(1..=12).contains(&mo) || !(1..=31).contains(&d) {
        return None;
    }
    let y = if mo <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let year = y.rem_euclid(400);
    let day = (153 * ((mo + 9) % 12) + 2) / 5 + d - 1;
    let days = era * 146_097 + year * 365 + year / 4 - year / 100 + day - 719_468;
    Some(days * 86_400 + h * 3600 + mi * 60 + s)
}

fn le16(b: &[u8], at: usize) -> u16 {
    b.get(at..at + 2)
        .map_or(0, |b| u16::from_le_bytes([b[0], b[1]]))
}

fn le32(b: &[u8], at: usize) -> u32 {
    le16(b, at) as u32 | (le16(b, at + 2) as u32) << 16
}

fn le64(b: &[u8], at: usize) -> u64 {
    le32(b, at) as u64 | (le32(b, at + 4) as u64) << 32
}

#[cfg(test)]
mod tests;
