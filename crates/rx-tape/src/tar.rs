//! tar archives: old Unix, ustar, GNU and pax, with sparse files and archives
//! that go on over several tapes.

use crate::stream::Stream;
use crate::{Entry, Kind, Sink};
use anyhow::Result;

/// Longest names and pax records accepted.
const LONGEST: u64 = 16 << 20;
/// Most pieces of a sparse file.
const PIECES: usize = 4 << 20;
/// No file is larger than this (16 TiB).
const LARGEST: u64 = 1 << 44;

/// A tar number: octal text, or binary for large values.
fn number(b: &[u8]) -> Option<u64> {
    if b.first()? & 0x80 != 0 {
        let first = (b[0] & 0x7f) as u64;
        return b[1..]
            .iter()
            .try_fold(first, |n, &c| (n < 1 << 55).then_some(n << 8 | c as u64));
    }
    let text = b.iter().skip_while(|c| **c == b' ');
    text.take_while(|c| **c != 0 && **c != b' ')
        .try_fold(0u64, |n, c| match c {
            b'0'..=b'7' if n < 1 << 60 => Some(n << 3 | (c - b'0') as u64),
            _ => None,
        })
}

fn text(b: &[u8]) -> String {
    let n = b.iter().position(|c| *c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..n]).into_owned()
}

/// Is this 512-byte block a tar header? `strict` leaves out the oldest kind.
pub fn is_header(b: &[u8], strict: bool) -> bool {
    let Some(b) = b.get(..512) else {
        return false;
    };
    if b[0] == 0 && b[345] == 0 || strict && &b[257..262] != b"ustar" {
        return false;
    }
    let Some(want) = number(&b[148..156]) else {
        return false;
    };
    let blank = |i: usize| (148..156).contains(&i);
    let sum = |f: &dyn Fn(u8) -> i64| -> i64 {
        (0..512)
            .map(|i| f(if blank(i) { b' ' } else { b[i] }))
            .sum()
    };
    let want = want as i64;
    // Some old programs added the bytes up as signed numbers.
    want == sum(&|c| c as i64) || want == sum(&|c| c as i8 as i64)
}

/// Extra facts given ahead of a header.
#[derive(Default, Clone)]
struct Extra {
    path: Option<String>,
    link: Option<String>,
    size: Option<u64>,
    modified: Option<i64>,
    sparse_name: Option<String>,
    /// Size of a sparse file with its holes.
    real: Option<u64>,
    /// The list of pieces is at the start of the data.
    map_in_data: bool,
    map: Vec<(u64, u64)>,
    /// This archive starts in the middle of a file: name and place in it.
    volume_name: Option<String>,
    volume_at: Option<u64>,
}

impl Extra {
    fn add(&mut self, data: &[u8]) {
        let mut b = data;
        while let Some(space) = b.iter().take(20).position(|c| *c == b' ') {
            let len = std::str::from_utf8(&b[..space]).ok();
            let Some(len) = len.and_then(|l| l.parse::<usize>().ok()) else {
                return;
            };
            let Some(record) = b.get(space + 1..len) else {
                return;
            };
            let record = record.strip_suffix(b"\n").unwrap_or(record);
            if let Some(eq) = record.iter().position(|c| *c == b'=') {
                let key = String::from_utf8_lossy(&record[..eq]);
                self.set(&key, &String::from_utf8_lossy(&record[eq + 1..]));
            }
            b = &b[len..];
        }
    }

    fn set(&mut self, key: &str, v: &str) {
        let n = || v.parse::<u64>().ok();
        match key {
            "path" => self.path = Some(v.into()),
            "linkpath" => self.link = Some(v.into()),
            "size" => self.size = n(),
            "mtime" => {
                self.modified = v.split('.').next().and_then(|s| s.parse().ok());
            }
            "GNU.sparse.name" => self.sparse_name = Some(v.into()),
            "GNU.sparse.realsize" | "GNU.sparse.size" => self.real = n(),
            "GNU.sparse.major" => self.map_in_data = v == "1",
            "GNU.sparse.offset" if self.map.len() < PIECES => {
                self.map.push((n().unwrap_or(0), 0));
            }
            "GNU.sparse.numbytes" => {
                if let Some(m) = self.map.last_mut() {
                    m.1 = n().unwrap_or(0);
                }
            }
            "GNU.sparse.map" => {
                let all: Vec<u64> = v.split(',').map_while(|n| n.parse().ok()).collect();
                self.map = all
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|p| (p[0], p[1]))
                    .collect();
            }
            "GNU.volume.filename" => self.volume_name = Some(v.into()),
            "GNU.volume.offset" => self.volume_at = n(),
            _ => {}
        }
    }
}

/// The file being read; it may go on on the next tape.
struct Current {
    path: String,
    /// Bytes stored for it, and how many of them are done.
    size: u64,
    done: u64,
    want: bool,
    damaged: bool,
    /// Where stored bytes belong in a sparse file, and the piece in use.
    map: Option<Vec<(u64, u64)>>,
    piece: usize,
    used: u64,
    real: Option<u64>,
}

impl Current {
    fn put(&mut self, mut b: &[u8], sink: &mut dyn Sink) -> Result<()> {
        let start = self.done;
        self.done += b.len() as u64;
        if !self.want {
            return Ok(());
        }
        let Some(map) = &self.map else {
            return sink.write(start, b);
        };
        while !b.is_empty() {
            let Some(&(at, len)) = map.get(self.piece) else {
                self.damaged = true;
                break;
            };
            let n = (len - self.used).min(b.len() as u64);
            if n == 0 {
                self.piece += 1;
                self.used = 0;
                continue;
            }
            match at.checked_add(self.used) {
                Some(at) if at.saturating_add(n) <= LARGEST => sink.write(at, &b[..n as usize])?,
                _ => self.damaged = true,
            }
            self.used += n;
            b = &b[n as usize..];
        }
        Ok(())
    }

    fn end(self, sink: &mut dyn Sink) -> Result<()> {
        let short = self.done < self.size;
        let damage = if short {
            Some("the end is missing")
        } else if self.damaged {
            Some("damaged: unreadable parts were filled with zeros")
        } else {
            None
        };
        sink.finish(self.real.filter(|r| *r <= LARGEST), damage)
    }
}

#[derive(Default)]
pub struct Reader {
    current: Option<Current>,
    /// The last tape file did not have the end of its archive.
    unfinished: bool,
}

impl Reader {
    /// Should the next tape go on with the same archive?
    pub fn waiting(&self) -> bool {
        self.unfinished
    }

    pub fn end(&mut self, sink: &mut dyn Sink) -> Result<()> {
        self.current.take().map_or(Ok(()), |c| c.end(sink))
    }

    /// Read one tape file. A file cut off at its end is kept open.
    pub fn read(&mut self, s: &mut Stream, folder: &str, sink: &mut dyn Sink) -> Result<()> {
        let mut global = Extra::default();
        let mut extra: Option<Extra> = None;
        let (mut long_name, mut long_link) = (None, None);
        let (mut zeros, mut lost) = (0, false);
        loop {
            let start = s.at;
            let b = s.peek(512)?;
            if b.len() < 512 {
                break;
            }
            if b.iter().all(|c| *c == 0) {
                zeros += 1;
                s.skip(512)?;
                continue;
            }
            if !is_header(b, false) {
                // After the end of the archive anything may follow.
                if !lost && zeros < 2 {
                    sink.note(format!(
                        "tar: damage at byte {start}; looking for the next file"
                    ));
                }
                lost = true;
                s.skip(512)?;
                continue;
            }
            (zeros, lost) = (0, false);
            let h: Vec<u8> = b.to_vec();
            s.skip(512)?;
            let mut size = number(&h[124..136]).unwrap_or(0);
            let kind = h[156];
            match kind {
                b'x' | b'X' | b'g' | b'L' | b'K' => {
                    if size > LONGEST {
                        sink.note(format!("tar: impossible name length at byte {start}"));
                        continue;
                    }
                    let d = s.peek(size as usize)?.to_vec();
                    s.skip(size.next_multiple_of(512))?;
                    match kind {
                        b'g' => global.add(&d),
                        b'L' => long_name = Some(text(&d)),
                        b'K' => long_link = Some(text(&d)),
                        _ => extra.get_or_insert_with(|| global.clone()).add(&d),
                    }
                    continue;
                }
                b'V' | b'N' | b'I' | b'A' => {
                    if kind == b'V' {
                        sink.note(format!("tar: volume \"{}\"", text(&h[..100])));
                    }
                    s.skip(size.min(LARGEST).next_multiple_of(512))?;
                    continue;
                }
                _ => {}
            }
            let mut x = extra.take().unwrap_or_else(|| global.clone());
            size = x.size.unwrap_or(size);
            let mut name = text(&h[..100]);
            if &h[257..263] == b"ustar\0" && h[345] != 0 && kind != b'M' {
                name = format!("{}/{name}", text(&h[345..500]));
            }
            let name = long_name.take().unwrap_or(name);
            let name = x.sparse_name.take().or(x.path.take()).unwrap_or(name);
            let link = long_link.take().unwrap_or_else(|| text(&h[157..257]));
            let link = x.link.take().unwrap_or(link);

            // The rest of a file that began on the tape before.
            let rest = match (kind, x.volume_at) {
                (b'M', _) => Some((name.clone(), number(&h[369..381]).unwrap_or(0))),
                (_, Some(at)) => Some((x.volume_name.take().unwrap_or(name.clone()), at)),
                _ => None,
            };
            (global.volume_at, global.volume_name) = (None, None);
            if let Some((name, at)) = &rest {
                if let Some(c) = &self.current {
                    let stored = c.path.strip_prefix(folder).unwrap_or(&c.path);
                    // Old headers cut long names off.
                    let same = stored == name || name.len() >= 99 && stored.starts_with(name);
                    if same && c.done == *at && c.size.saturating_sub(c.done) == size {
                        self.data(s, size, sink)?;
                        continue;
                    }
                }
            }
            self.end(sink)?;

            let what = match kind {
                b'1' => Kind::Hardlink,
                b'2' => Kind::Symlink,
                b'3' | b'4' | b'6' => Kind::Other,
                b'5' | b'D' => Kind::Folder,
                b'0' | 0 if name.ends_with('/') => Kind::Folder,
                _ => Kind::File,
            };
            // Links seldom come with data, although the size is often given.
            let mut what = what;
            if what == Kind::Hardlink && size > 0 {
                let b = s.peek(512)?;
                if b.len() < 512 || b.iter().all(|c| *c == 0) || is_header(b, false) {
                    size = 0;
                } else {
                    what = Kind::File;
                }
            } else if matches!(what, Kind::Symlink | Kind::Other)
                || what == Kind::Folder && kind != b'D'
            {
                size = 0;
            }

            let mut map = (!x.map.is_empty()).then_some(x.map);
            let mut real = x.real;
            let mut pads = 0;
            if kind == b'S' {
                let mut m = Vec::new();
                pieces(&h[386..482], &mut m);
                real = number(&h[483..495]);
                let mut more = h[482] != 0;
                while more {
                    let b = s.peek(512)?;
                    if b.len() < 512 || m.len() >= PIECES {
                        break;
                    }
                    more = b[504] != 0;
                    pieces(&b[..504], &mut m);
                    s.skip(512)?;
                }
                map = Some(m);
            } else if x.map_in_data {
                let (m, used) = map_from_data(s, size)?;
                pads = used;
                map = Some(m);
            }
            let is_link = matches!(what, Kind::Hardlink | Kind::Symlink);
            let link = is_link.then(|| match what {
                Kind::Hardlink => format!("{folder}{link}"),
                _ => link,
            });
            let whole = real.unwrap_or(size);
            let mtime = number(&h[136..148]).and_then(|t| i64::try_from(t).ok());
            let path = format!("{folder}{name}");
            let is_file = what == Kind::File;
            let want = sink.start(&Entry {
                path: path.clone(),
                kind: what,
                size: if is_file { whole } else { 0 },
                modified: x.modified.or(mtime),
                link,
                format: "tar",
                older: None,
            })?;
            if !is_file {
                s.skip(size.min(LARGEST).next_multiple_of(512))?;
                sink.finish(None, None)?;
                continue;
            }
            let first = rest.map_or(0, |r| r.1);
            self.current = Some(Current {
                path,
                size: size.saturating_add(first),
                done: first.min(LARGEST),
                want,
                damaged: first > 0 || s.damaged(start, s.at),
                map,
                piece: 0,
                used: 0,
                real,
            });
            if let Some(c) = &mut self.current {
                c.done += pads;
            }
            if first > 0 {
                sink.note(format!("{name}: its beginning is on an earlier tape"));
            }
            self.data(s, size.saturating_sub(pads), sink)?;
        }
        self.unfinished = zeros < 2;
        Ok(())
    }

    /// Copy `size` bytes to the current file; close it if that was all.
    fn data(&mut self, s: &mut Stream, size: u64, sink: &mut dyn Sink) -> Result<()> {
        let Some(mut c) = self.current.take() else {
            return Ok(());
        };
        let start = s.at;
        let mut left = size;
        while left > 0 {
            let b = s.peek(left.min(1 << 16) as usize)?;
            if b.is_empty() {
                break;
            }
            let n = b.len() as u64;
            c.put(b, sink)?;
            s.skip(n)?;
            left -= n;
        }
        c.damaged |= s.damaged(start, s.at);
        if left > 0 {
            self.current = Some(c);
            return Ok(());
        }
        s.skip(size.next_multiple_of(512) - size)?;
        c.end(sink)
    }
}

/// Pieces of a sparse file in the old GNU way.
fn pieces(b: &[u8], out: &mut Vec<(u64, u64)>) {
    for p in b.as_chunks::<24>().0 {
        if p[0] == 0 {
            break;
        }
        if let (Some(at), Some(len)) = (number(&p[..12]), number(&p[12..])) {
            out.push((at, len));
        }
    }
}

/// Pieces of a sparse file listed in front of its data, and their length.
fn map_from_data(s: &mut Stream, size: u64) -> Result<(Vec<(u64, u64)>, u64)> {
    let mut numbers: Vec<u64> = Vec::new();
    let (mut used, mut n) = (0, 0u64);
    while used < size {
        let b = s.peek(512)?;
        if b.len() < 512 {
            break;
        }
        let mut done = false;
        for c in b {
            match c {
                b'0'..=b'9' => n = n.saturating_mul(10).saturating_add((c - b'0') as u64),
                b'\n' => {
                    numbers.push(n);
                    n = 0;
                    let pairs = numbers[0].min(PIECES as u64) as usize;
                    if numbers.len() > pairs * 2 {
                        done = true;
                        break;
                    }
                }
                _ => {
                    done = true;
                    break;
                }
            }
        }
        s.skip(512)?;
        used += 512;
        if done {
            break;
        }
    }
    let list = numbers.get(1..).unwrap_or_default();
    Ok((
        list.as_chunks::<2>()
            .0
            .iter()
            .map(|p| (p[0], p[1]))
            .collect(),
        used,
    ))
}
