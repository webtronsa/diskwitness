//! Microsoft Tape Format 1.00a, written by NTBackup (.bkf), Backup Exec and
//! SQL Server: descriptor blocks, each followed by streams of data.

use crate::stream::Stream;
use crate::{epoch, le16, le32, le64, lzs, Entry, Kind, Sink, MAX_BLOCK};
use anyhow::Result;

const HEADER: usize = 52;
const STREAM: usize = 22;
const KNOWN: [&[u8; 4]; 10] = [
    b"TAPE", b"SSET", b"VOLB", b"DIRB", b"FILE", b"CFIL", b"ESPB", b"ESET", b"EOTM", b"SFMB",
];
const LARGEST: u64 = 1 << 44;

fn xor(b: &[u8]) -> u16 {
    b.as_chunks::<2>().0.iter().fold(0, |x, w| x ^ le16(w, 0))
}

/// Does a descriptor block start here?
pub fn is_block(b: &[u8]) -> bool {
    if b.len() < HEADER {
        return false;
    }
    let known = KNOWN.iter().any(|k| b.starts_with(*k));
    let sum = le16(b, 50);
    if xor(&b[..50]) == sum {
        return known || sum != 0 && b[..4].iter().all(u8::is_ascii_uppercase);
    }
    // Some programs leave the checksum out.
    known && sum == 0 && b[30..36] == [0; 6] && b[40..44] == [0; 4] && b[48] <= 2
}

struct Head {
    id: [u8; 4],
    format: u16,
    len: u64,
    method: u16,
}

const CONTINUED: u16 = 1;
const ENCRYPTED: u16 = 1 << 3;
const COMPRESSED: u16 = 1 << 4;
const CHECKED: u16 = 1 << 5;

fn stream_head(b: &[u8]) -> Option<Head> {
    let ok = b.len() >= STREAM
        && b[..4].iter().all(u8::is_ascii_alphanumeric)
        && xor(&b[..20]) == le16(b, 20);
    ok.then(|| Head {
        id: [b[0], b[1], b[2], b[3]],
        format: le16(b, 6),
        len: le64(b, 8),
        method: le16(b, 18),
    })
}

/// A string that the block points to at `at`.
fn string(b: &[u8], at: usize) -> String {
    let (len, from) = (le16(b, at) as usize, le16(b, at + 2) as usize);
    let s = b.get(from..from + len).unwrap_or_default();
    decode(s, b.get(48) == Some(&1))
}

fn decode(b: &[u8], one_byte: bool) -> String {
    if one_byte {
        return b.iter().map(|c| *c as char).collect();
    }
    let wide: Vec<u16> = b.as_chunks::<2>().0.iter().map(|w| le16(w, 0)).collect();
    String::from_utf16_lossy(&wide)
}

/// Folder names end in NUL where Windows has a backslash.
fn folder(s: &str) -> String {
    let parts: Vec<&str> = s
        .split(['\0', '\\', '/'])
        .filter(|p| !p.is_empty())
        .collect();
    parts.join("/")
}

/// Five bytes: 14 bits year, 4 month, 5 day, 5 hour, 6 minute, 6 second.
fn date(b: &[u8], at: usize) -> Option<i64> {
    let b = b.get(at..at + 5)?;
    let v = b.iter().fold(0i64, |v, c| v << 8 | *c as i64);
    let part = |shift: u32, bits: u32| v >> shift & ((1 << bits) - 1);
    epoch(
        part(26, 14),
        part(22, 4),
        part(17, 5),
        part(12, 5),
        part(6, 6),
        part(0, 6),
    )
}

/// A file whose data is being read; it may go on on the next tape.
struct Current {
    name: String,
    id: u32,
    want: bool,
    done: u64,
    size: Option<u64>,
    problem: Option<&'static str>,
    sum: u32,
}

impl Current {
    fn put(&mut self, at: u64, b: &[u8], sink: &mut dyn Sink) -> Result<()> {
        if !self.want {
            return Ok(());
        }
        if at.saturating_add(b.len() as u64) > LARGEST {
            self.problem = Some("damaged: impossible size");
            return Ok(());
        }
        sink.write(at, b)
    }

    fn append(&mut self, b: &[u8], sink: &mut dyn Sink) -> Result<()> {
        for (i, c) in b.iter().enumerate() {
            self.sum ^= (*c as u32) << (8 * ((self.done + i as u64) % 4));
        }
        self.put(self.done, b, sink)?;
        self.done += b.len() as u64;
        Ok(())
    }
}

#[derive(Default)]
pub struct Reader {
    align: u64,
    set: u16,
    /// Seconds to add to the times in this set to get UTC.
    zone: i64,
    volume: String,
    folder: String,
    folder_id: u32,
    current: Option<Current>,
    /// The data of the current file was cut off by the end of the tape.
    cut: bool,
    sql: bool,
}

impl Reader {
    pub fn end(&mut self, sink: &mut dyn Sink) -> Result<()> {
        let Some(c) = self.current.take() else {
            return Ok(());
        };
        let problem = if std::mem::take(&mut self.cut) {
            Some("the end is missing")
        } else {
            c.problem
        };
        sink.finish(c.size, problem)
    }

    /// Read a whole tape. A file cut off at its end is kept open.
    pub fn read(&mut self, s: &mut Stream, sink: &mut dyn Sink) -> Result<()> {
        self.align = 512;
        let mut lost = false;
        loop {
            let b = s.peek(HEADER)?;
            if b.len() < HEADER {
                break;
            }
            if !is_block(b) {
                if !lost && b.iter().any(|c| *c != 0) {
                    lost = true;
                    let at = s.at;
                    sink.note(format!(
                        "MTF: damage at byte {at}; looking for the next file"
                    ));
                }
                let step = self.align.min(512);
                let step = step - s.since_mark() % step;
                s.skip(step)?;
                continue;
            }
            lost = false;
            let first = le16(b, 8) as usize;
            let start = s.at;
            // Without streams there may be no offset; then all of it counts.
            let size = if first < HEADER { 512 } else { first };
            let b = s.peek(size)?.to_vec();
            self.block(&b, start, s, sink)?;
            s.skip((first as u64).saturating_sub(s.at - start))?;
            if first >= HEADER {
                self.streams(&b, start, s, sink)?;
            } else {
                s.skip(self.align)?;
            }
            if !self.cut {
                self.end(sink)?;
            }
            let over = s.since_mark() % self.align;
            if over > 0 {
                s.skip(self.align - over)?;
            }
        }
        Ok(())
    }

    /// Take in what a descriptor block says.
    fn block(&mut self, b: &[u8], start: u64, s: &mut Stream, sink: &mut dyn Sink) -> Result<()> {
        let again = le32(b, 4) & 1 != 0;
        match &b[..4] {
            b"TAPE" => {
                let align = le16(b, 84);
                if align.is_power_of_two() && align >= 256 {
                    self.align = align as u64;
                }
                sink.note(format!(
                    "MTF: tape {} \"{}\", written by {}",
                    le16(b, 60),
                    string(b, 68).trim_end_matches('\0'),
                    string(b, 80).trim_end_matches('\0'),
                ));
            }
            b"SSET" => {
                self.set = le16(b, 62);
                self.zone = match b.get(95).map(|z| *z as i8) {
                    Some(z @ -48..=48) => -(z as i64) * 900,
                    _ => 0,
                };
                self.volume.clear();
                self.folder.clear();
                if !again {
                    sink.note(format!(
                        "MTF: backup set {} \"{}\"",
                        self.set,
                        string(b, 64).trim_end_matches('\0')
                    ));
                }
            }
            b"VOLB" => {
                self.volume = folder(&string(b, 56)).replace(':', "");
                self.folder.clear();
            }
            b"DIRB" => {
                self.folder = folder(&string(b, 80));
                self.folder_id = le32(b, 76);
                // A long name comes in a stream of its own.
                if le32(b, 52) & 1 << 17 != 0 {
                    if let Some(n) = self.name_stream(b, start, b"PNAM", s)? {
                        self.folder = folder(&n);
                    }
                }
                if !again && !self.folder.is_empty() {
                    let e = Entry {
                        path: self.path(self.folder_id, ""),
                        kind: Kind::Folder,
                        size: 0,
                        modified: date(b, 56).map(|t| t + self.zone),
                        link: None,
                        format: "mtf",
                        older: None,
                    };
                    sink.start(&e)?;
                    sink.finish(None, None)?;
                }
            }
            b"FILE" => {
                let mut name = string(b, 84);
                if le32(b, 52) & 1 << 17 != 0 {
                    name = self.name_stream(b, start, b"FNAM", s)?.unwrap_or(name);
                }
                let name = name.trim_end_matches('\0').to_string();
                let id = le32(b, 80);
                if again && self.cut {
                    if let Some(c) = &self.current {
                        if c.name == name && c.id == id {
                            return Ok(());
                        }
                    }
                }
                self.end(sink)?;
                let e = Entry {
                    path: self.path(le32(b, 76), &name),
                    kind: Kind::File,
                    size: le64(b, 12),
                    modified: date(b, 56).map(|t| t + self.zone),
                    link: None,
                    format: "mtf",
                    older: None,
                };
                let corrupt = le32(b, 52) & 1 << 18 != 0;
                self.current = Some(Current {
                    name,
                    id,
                    want: sink.start(&e)?,
                    done: 0,
                    size: None,
                    problem: if again {
                        Some("its beginning is on an earlier tape")
                    } else if corrupt {
                        Some("the backup program could not read all of it")
                    } else {
                        None
                    },
                    sum: 0,
                });
            }
            b"MSCI" | b"MSDA" | b"MSTL" if !self.sql => {
                self.sql = true;
                sink.note(
                    "MTF: this is an SQL Server backup; restore a copy of it with SQL Server"
                        .into(),
                );
            }
            _ => {}
        }
        Ok(())
    }

    fn path(&self, folder: u32, name: &str) -> String {
        let mut p = format!("set {}", self.set);
        let inside = if folder == self.folder_id {
            self.folder.clone()
        } else {
            // Its folder's block was lost.
            format!("lost folder {folder}")
        };
        for part in [self.volume.as_str(), &inside, name] {
            if !part.is_empty() {
                p.push('/');
                p.push_str(part);
            }
        }
        p
    }

    /// A name kept in the first stream after a block.
    fn name_stream(
        &self,
        b: &[u8],
        start: u64,
        id: &[u8; 4],
        s: &mut Stream,
    ) -> Result<Option<String>> {
        let first = (le16(b, 8) as u64).max(HEADER as u64);
        s.skip(first.saturating_sub(s.at - start))?;
        let Some(h) = stream_head(s.peek(STREAM)?) else {
            return Ok(None);
        };
        if h.id != *id || h.len > 1 << 20 {
            return Ok(None);
        }
        let d = s.peek(STREAM + h.len as usize)?;
        Ok(d.get(STREAM..).map(|d| decode(d, b[48] == 1)))
    }

    /// Read the streams that follow a block.
    fn streams(&mut self, b: &[u8], start: u64, s: &mut Stream, sink: &mut dyn Sink) -> Result<()> {
        let is_file = b.starts_with(b"FILE");
        let mut resumed = std::mem::take(&mut self.cut) && is_file;
        if !is_file && self.current.is_some() {
            // The rest of the file is still to come.
            self.cut = true;
        }
        let mut checked = false;
        let mut extra: Vec<(String, Vec<u8>)> = Vec::new();
        loop {
            let Some(h) = stream_head(s.peek(STREAM)?) else {
                break;
            };
            let at = s.at;
            s.skip(STREAM as u64)?;
            if h.id == *b"SPAD" {
                // A wild length here must not hide everything after it.
                if h.len <= 1 << 20 {
                    s.skip(h.len)?;
                }
                break;
            }
            let mut whole = true;
            let from = s.at;
            match (&h.id, &mut self.current) {
                (b"STAN", Some(c)) if is_file => {
                    if resumed && h.format & CONTINUED != 0 {
                        let over = s.since_mark() % self.align;
                        if over > 0 {
                            s.skip(self.align - over)?;
                        }
                    }
                    resumed = false;
                    checked = h.format & CHECKED != 0 && h.format & COMPRESSED == 0;
                    if h.format & ENCRYPTED != 0 {
                        c.problem = Some("encrypted by the backup program; not read");
                        whole = copy(s, h.len, self.align, &mut |_| Ok(()))?;
                    } else if h.format & COMPRESSED != 0 {
                        whole = unpack(s, &h, c, sink)?;
                    } else {
                        whole = copy(s, h.len, self.align, &mut |b| c.append(b, sink))?;
                    }
                }
                (b"SPAR", Some(c)) if is_file && h.len >= 8 => {
                    let mut to = le64(s.peek(8)?, 0);
                    s.skip(8)?;
                    whole = copy(s, h.len - 8, self.align, &mut |b| {
                        c.put(to, b, sink)?;
                        to = to.saturating_add(b.len() as u64);
                        Ok(())
                    })?;
                    c.size = Some(le64(b, 12)).filter(|n| *n <= LARGEST);
                }
                (b"ADAT", Some(_)) if is_file && h.len >= 4 && h.len <= MAX_BLOCK as u64 => {
                    let d = s.peek(h.len as usize)?.to_vec();
                    let n = le32(&d, 0) as usize;
                    if let Some(name) = d.get(4..).and_then(|d| d.get(..n)) {
                        let name = decode(name, false);
                        let name = name.trim_end_matches('\0');
                        let name = name.trim_start_matches(':').replace(":$DATA", "");
                        extra.push((name, d[4 + n..].to_vec()));
                    }
                    whole = s.skip(h.len)?;
                }
                (b"CSUM", Some(c)) if checked && h.len == 4 => {
                    checked = false;
                    if le32(s.peek(4)?, 0) != c.sum && c.problem.is_none() {
                        c.problem = Some("damaged: its checksum does not match");
                    }
                    s.skip(4)?;
                }
                _ => whole = copy(s, h.len, self.align, &mut |_| Ok(()))?,
            }
            if let Some(c) = &mut self.current {
                if is_file && s.damaged(at, s.at) {
                    c.problem = Some("damaged: unreadable parts were filled with zeros");
                }
            }
            if !whole {
                self.cut |= is_file && h.id == *b"STAN";
                break;
            }
            s.skip((4 - (s.at - start) % 4) % 4)?;
            if s.at == from && s.peek(1)?.is_empty() {
                break;
            }
        }
        if !extra.is_empty() && !self.cut {
            // Other streams of the file, saved next to it.
            let of = self.path(le32(b, 76), self.current.as_ref().map_or("", |c| &c.name));
            self.end(sink)?;
            for (name, d) in extra {
                let want = sink.start(&Entry {
                    path: format!("{of}:{name}"),
                    kind: Kind::File,
                    size: d.len() as u64,
                    modified: None,
                    link: None,
                    format: "mtf",
                    older: None,
                })?;
                if want {
                    sink.write(0, &d)?;
                }
                sink.finish(None, None)?;
            }
        }
        Ok(())
    }
}

/// Pass on `len` bytes; false if the tape ended first. The mark for the end of
/// a tape can stand in the middle of a file, where a block would start.
fn copy(
    s: &mut Stream,
    len: u64,
    align: u64,
    to: &mut dyn FnMut(&[u8]) -> Result<()>,
) -> Result<bool> {
    const PART: usize = 1 << 16;
    let mut left = len;
    while left > 0 {
        let first = ((align - s.since_mark() % align) % align) as usize;
        let b = s.peek(PART + HEADER)?;
        if b.is_empty() {
            return Ok(false);
        }
        let mut n = left.min(b.len().min(PART) as u64) as usize;
        let mut end = false;
        for i in (first..n).step_by(align as usize) {
            if b[i..].starts_with(b"EOTM") && is_block(&b[i..]) {
                let e = &b[i..];
                if le64(e, 20) == 0 && le32(e, 36) == 0 {
                    (n, end) = (i, true);
                    break;
                }
            }
        }
        to(&b[..n])?;
        s.skip(n as u64)?;
        left -= n as u64;
        if end {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Data compressed by the backup program: frames of LZS.
fn unpack(s: &mut Stream, h: &Head, c: &mut Current, sink: &mut dyn Sink) -> Result<bool> {
    const FRAME: usize = 24;
    const LZS221: u16 = 0x0abe;
    let mut left = h.len;
    while left >= FRAME as u64 {
        let f = s.peek(FRAME)?;
        if f.len() < FRAME {
            return Ok(false);
        }
        let (full, packed) = (le32(f, 12) as usize, le32(f, 16) as usize);
        let ok = f.starts_with(b"FH") && xor(&f[..22]) == le16(f, 22);
        if !ok || full > MAX_BLOCK || packed > MAX_BLOCK || (packed + FRAME) as u64 > left {
            c.problem = Some("damaged: its compressed data cannot be read");
            break;
        }
        let d = s.peek(FRAME + packed)?;
        if d.len() < FRAME + packed {
            return Ok(false);
        }
        let d = &d[FRAME..];
        if packed == full {
            c.append(d, sink)?;
        } else if h.method != 0 && h.method != LZS221 {
            c.problem = Some("compressed in a way that is not supported");
            break;
        } else if let Some(d) = lzs::unpack(d, full) {
            c.append(&d, sink)?;
        } else {
            c.problem = Some("damaged: some compressed data was filled with zeros");
            c.append(&vec![0; full], sink)?;
        }
        s.skip((FRAME + packed) as u64)?;
        left -= (FRAME + packed) as u64;
    }
    copy(s, left, 512, &mut |_| Ok(()))
}
