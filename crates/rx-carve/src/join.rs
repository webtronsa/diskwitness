//! Files in two pieces. A drive puts a new file into whatever room it has,
//! so a file may start in one place and go on in another. For JPEG, PNG and
//! ZIP-based files the structure can prove where the first piece ends and
//! the second begins; a joined file is returned only then, and only if no
//! other pair of pieces passes the same checks. Anything else that starts
//! well is returned as far as it goes, and called damaged.

use crate::quality::{be32, check_bytes, complete, damaged, le16, le32, zip, zip_list};
use crate::quality::{Entry, Quality, Verdict};
use crate::unpack::Unpacker;
use crate::{classify, default_carvers, jpeg, Hit};
use memchr::memmem;
use rx_media::{BlockSource, MemSource};
use serde::Serialize;
use std::cell::Cell;

const SECTOR: usize = 512;
/// Sizes of the pieces a drive hands out. The large one is far more common
/// and is tried first.
const STEPS: [usize; 2] = [4096, SECTOR];

/// A joined JPEG must be this unlikely to be wrong.
const MOST_WRONG: f64 = 0.001;

/// A place where a file starts whose structure is broken.
#[derive(Debug, Clone)]
pub struct Broken {
    pub offset: u64,
    pub format: &'static str,
    /// Set if a file of full length was found there, but damaged.
    pub hit: Option<(Hit, Quality)>,
}

impl Broken {
    /// Whether files of this format can be put together again.
    pub fn joinable(format: &str) -> bool {
        matches!(kind(format), "JPEG" | "PNG" | "ZIP")
    }
}

#[derive(Debug, Clone)]
pub struct JoinOptions {
    /// How far from its start to look for the rest of a file, each way.
    pub reach: u64,
    pub cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

impl Default for JoinOptions {
    fn default() -> Self {
        Self {
            reach: 64 << 20,
            cancel: None,
        }
    }
}

/// Part of the drive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Range {
    pub offset: u64,
    pub length: u64,
}

#[derive(Debug)]
pub struct Piece {
    pub format: &'static str,
    pub ext: &'static str,
    /// Where the contents came from, in order. Two for a joined file.
    pub ranges: Vec<Range>,
    pub data: Vec<u8>,
    pub quality: Quality,
}

fn kind(format: &str) -> &str {
    format.split(' ').next().unwrap_or("")
}

/// Part of the drive in memory.
struct Window<'a> {
    src: &'a dyn BlockSource,
    base: u64,
    buf: Vec<u8>,
}

impl Window<'_> {
    /// Hold `from..to`, keeping what is already here. Unreadable places
    /// become zeros, which no check takes for good data by mistake.
    fn hold(&mut self, from: u64, to: u64) {
        let end = self.base + self.buf.len() as u64;
        if from >= self.base && from < end {
            self.buf.drain(..(from - self.base) as usize);
        } else {
            self.buf.clear();
        }
        self.base = from;
        self.buf
            .truncate(to.saturating_sub(from).min(usize::MAX as u64) as usize);
        let mut at = from + self.buf.len() as u64;
        while at < to {
            let n = (to - at).min(1 << 20) as usize;
            match self.src.read_full(at, n) {
                Ok(b) => self.buf.extend(b),
                Err(_) => {
                    for o in (0..n).step_by(4096) {
                        let m = (n - o).min(4096);
                        let b = self.src.read_full(at + o as u64, m);
                        self.buf.extend(b.unwrap_or_else(|_| vec![0; m]));
                    }
                }
            }
            at += n as u64;
        }
    }
}

/// The search for one file: it starts at `h` in `buf`.
struct Area<'a> {
    buf: &'a [u8],
    h: usize,
    /// Its first piece ends here at the latest.
    limit: usize,
    /// For every sector, whether it belongs to a whole file already.
    taken: &'a [bool],
    /// Why a join was not made although something was found.
    note: Cell<&'static str>,
}

/// The first piece is `h..a`, the second `s..end`.
struct Found {
    a: usize,
    s: usize,
    end: usize,
    data: Vec<u8>,
    reason: String,
}

impl Area<'_> {
    fn free(&self, s: usize, end: usize) -> bool {
        end <= self.buf.len()
            && !self.taken[s / SECTOR..end.div_ceil(SECTOR)]
                .iter()
                .any(|t| *t)
    }

    /// Put two pieces together, if they are possible ones.
    fn build(&self, a: usize, s: usize, end: usize) -> Option<Vec<u8>> {
        let apart = s >= a || end <= self.h;
        (a > self.h && a <= self.limit && s < end && s != a && apart && self.free(s, end))
            .then(|| [&self.buf[self.h..a], &self.buf[s..end]].concat())
    }

    /// `n` bytes at `off` in the file that these pieces make.
    fn peek(&self, a: usize, s: usize, off: usize, n: usize) -> Option<Vec<u8>> {
        (self.h + off..self.h + off + n)
            .map(|p| self.buf.get(if p < a { p } else { p - a + s }).copied())
            .collect()
    }

    fn find(&self, format: &str) -> Option<Found> {
        let search = match kind(format) {
            "JPEG" => Self::jpeg,
            "PNG" => Self::png,
            "ZIP" => Self::zip,
            _ => return None,
        };
        for step in STEPS {
            let Some(mut found) = search(self, step) else {
                self.note
                    .set("; the search for its rest was too large to finish");
                return None;
            };
            if let Some(f) = found.pop() {
                // More than one answer is no answer, though the same bytes
                // may be found in several ways.
                if found.iter().all(|x| x.data == f.data) {
                    return Some(f);
                }
                self.note.set("; more than one piece fits as its rest");
                return None;
            }
        }
        if self.note.get().is_empty() {
            self.note.set("; no piece within reach fits as its rest");
        }
        None
    }

    // ------------------------------------------------------------ JPEG
    fn jpeg(&self, step: usize) -> Option<Vec<Found>> {
        let free = |s: usize| !self.taken[s / SECTOR];
        let (splits, near) = jpeg::splits(self.buf, self.h, self.limit, step, &free)?;
        let mut out = Vec::new();
        for j in splits {
            let Some(data) = self.build(j.a, j.s, j.end) else {
                continue;
            };
            let look = jpeg::check(&data);
            if look.quality.verdict != Verdict::Complete || look.end != Some(data.len()) {
                continue;
            }
            // Without a checksum the proof is one of numbers: how many wrong
            // pieces are expected to have the exact count of blocks, times
            // the share of those whose colours would run on as well.
            let chance = near.max(1) as f64 / jpeg::NEAR as f64;
            let share = jpeg::seamless(&data, j.group);
            if share.is_none_or(|s| s * chance > MOST_WRONG) {
                self.note.set("; a piece that may be its rest was found, but could not be proven to belong to it");
            } else {
                out.push(Found {
                    a: j.a,
                    s: j.s,
                    end: j.end,
                    data,
                    reason: format!(
                        "{}, the colours run on across the join, and no other pair of pieces fits",
                        look.quality.reason
                    ),
                });
            }
        }
        Some(out)
    }

    // ------------------------------------------------------------ PNG

    /// Follow whole parts from `p` to the end of the picture. The error is
    /// the first broken part.
    fn parts(&self, mut p: usize, limit: usize) -> Result<usize, usize> {
        let b = &self.buf[..limit];
        loop {
            let len = be32(b, p) as usize;
            let Some(body) = b.get(p + 4..p + 8 + len) else {
                return Err(p);
            };
            if b.len() < p + 12 + len || crc32fast::hash(body) != be32(b, p + 8 + len) {
                return Err(p);
            }
            p += 12 + len;
            if body.starts_with(b"IEND") {
                return Ok(p);
            }
        }
    }

    fn png(&self, step: usize) -> Option<Vec<Found>> {
        let mut out = Vec::new();
        let h = self.h;
        // The join is inside the first broken part.
        let p = match self.parts(h + 8, self.limit) {
            Err(p) if p > h + 8 => p,
            _ => return Some(out),
        };
        let mut try_rest = |a: usize, s: usize, rest: usize| {
            let Ok(end) = self.parts(rest, self.buf.len()) else {
                return;
            };
            if let Some(data) = self.build(a, s, end) {
                let q = check_bytes("PNG", &data);
                if q.verdict == Verdict::Complete {
                    out.push(Found {
                        a,
                        s,
                        end,
                        data,
                        reason: q.reason,
                    });
                }
            }
        };
        let grid = h % step;
        let seconds: Vec<usize> = (grid..self.buf.len())
            .step_by(step)
            .filter(|s| !self.taken[s / SECTOR] && (*s >= p || *s < h))
            .collect();
        let len = be32(self.buf, p) as usize;
        let sum_at = p + 8 + len;
        let last = self.limit.min(sum_at.saturating_add(3));
        let mut fast = Vec::new();
        for a in (h + (p - h).max(1).next_multiple_of(step)..=last).step_by(step) {
            if a > p + 8 && a <= sum_at {
                fast.push(a);
                continue;
            }
            // The join cuts through the length, kind or checksum.
            for &s in &seconds {
                let Some(head) = self.peek(a, s, p - h, 8) else {
                    continue;
                };
                let n = be32(&head, 0) as usize;
                if n > self.buf.len() || !head[4..].iter().all(u8::is_ascii_alphabetic) {
                    continue;
                }
                let cut = a.min(p + 8 + n);
                let Some(end) = (p + 12 + n).checked_sub(a).map(|r| s + r) else {
                    continue;
                };
                if end > self.buf.len() {
                    continue;
                }
                let mut crc = crc32fast::Hasher::new();
                crc.update(&self.buf[(p + 4).min(cut)..cut]);
                if p + 8 + n > a {
                    let skip = (p + 4).saturating_sub(a);
                    crc.update(&self.buf[s + skip..s + p + 8 + n - a]);
                }
                let want = self.peek(a, s, p + 8 + n - h, 4);
                if want.is_some_and(|w| be32(&w, 0) == crc.finalize()) {
                    try_rest(a, s, end);
                }
            }
        }
        let mut named = self.buf[p + 4..].iter().take(4);
        if fast.is_empty() || !named.all(u8::is_ascii_alphabetic) {
            return Some(out);
        }
        // Checksums of everything up to each place where a second piece may
        // start, and to each place where it may end, give the checksum of
        // any stretch between the two at once.
        if fast.len() as u64 * seconds.len() as u64 > 1 << 30 {
            return (!out.is_empty()).then_some(out);
        }
        let shift = (sum_at - h) % step;
        let (mut starts, mut ends) = (Vec::new(), Vec::new());
        let mut c = crc::more(0, &self.buf[..grid]);
        for block in self.buf[grid..].chunks(step) {
            let (x, y) = block.split_at(shift.min(block.len()));
            starts.push(c);
            c = crc::more(c, x);
            ends.push(c);
            c = crc::more(c, y);
        }
        for a in fast {
            let first = !crc32fast::hash(&self.buf[p + 4..a]);
            let rest = sum_at - a;
            let table = crc::Shift::new(rest);
            for &s in &seconds {
                let e = s + rest;
                if e + 4 > self.buf.len() {
                    break;
                }
                let sum = table.by(first ^ starts[s / step]) ^ ends[(e - grid) / step];
                if !sum == be32(self.buf, e) {
                    try_rest(a, s, e + 4);
                }
            }
        }
        Some(out)
    }

    // ------------------------------------------------------------ ZIP
    fn zip(&self, step: usize) -> Option<Vec<Found>> {
        let (buf, h) = (self.buf, self.h);
        let mut out: Vec<Found> = Vec::new();
        let mut left = (buf.len() as u64 * 64).clamp(1 << 24, 1 << 29);
        for at in memmem::find_iter(buf, b"PK\x05\x06") {
            // The end record says how long the file is up to there. The rest
            // is what lies between the pieces.
            let (count, size) = (le16(buf, at + 10), le32(buf, at + 12) as usize);
            let off = le32(buf, at + 16) as usize;
            let end = at + 22 + le16(buf, at + 20);
            let gap = at as i64 - (h + off + size) as i64;
            if gap == 0 || gap % step as i64 != 0 || size < count * 46 || end > buf.len() {
                continue;
            }
            if gap < 0 && end > h || size > at {
                continue;
            }
            let second = |a: usize| usize::try_from(a as i64 + gap).ok();
            let mut accept = |a: usize| {
                let data = second(a).and_then(|s| self.build(a, s, end))?;
                let look = zip(&data);
                (look.quality.verdict == Verdict::Complete && look.gap < SECTOR).then(|| {
                    out.push(Found {
                        a,
                        s: a.wrapping_add_signed(gap as isize),
                        end,
                        data,
                        reason: look.quality.reason,
                    })
                })
            };
            let cut = |from: usize, to: usize| {
                (h + from.max(1).next_multiple_of(step)..=(h + to).min(self.limit)).step_by(step)
            };
            let Some(list) = zip_list(&buf[at - size..at], count) else {
                // The join may be inside the list itself.
                if buf.get(h + off..h + off + 4) == Some(b"PK\x01\x02") {
                    for a in cut(off, off + size) {
                        left = left.checked_sub((off + size) as u64)?;
                        accept(a);
                    }
                }
                continue;
            };
            let name = &list[0].name;
            if list[0].off != 0 || buf.get(h + 30..h + 30 + name.len()) != Some(&name[..]) {
                continue;
            }
            // Read straight on until a file inside does not check out.
            let mut from = 0;
            let mut broken = None;
            for (i, e) in list.iter().enumerate() {
                left = left.checked_sub(e.size + e.packed as u64)?;
                match self.straight(e) {
                    Some(n) => from = n,
                    None => {
                        broken = Some(i);
                        break;
                    }
                }
            }
            let Some(i) = broken else {
                for a in cut(from, off) {
                    left = left.checked_sub((off + size) as u64)?;
                    accept(a);
                }
                continue;
            };
            let e = &list[i];
            let to = list.get(i + 1).map_or(off, |n| n.off);
            // The part of its contents before the join, unpacked once.
            let mut before: Option<(Unpacker, usize)> = None;
            // The same for contents that are not packed, as sums: up to the
            // join, up to the second piece, and all of the second reading.
            let mut plain: Option<(u32, u32, u32, usize)> = None;
            for a in cut(from, to) {
                let Some(s) = second(a) else {
                    continue;
                };
                let Some(start) = self
                    .peek(a, s, e.off, 30)
                    .and_then(|b| e.header(&b))
                    .map(|n| h + e.off + n)
                else {
                    continue;
                };
                let last = start + e.packed;
                let Some(mut u) = e.unpacker() else {
                    break;
                };
                let mut tail = a;
                if a > start {
                    if a >= last {
                        // Only what follows the contents is in question.
                        accept(a);
                        continue;
                    }
                    if e.method == 0 {
                        let (x, y) = (s, last - a + s);
                        let Some(from) = (start + s).checked_sub(a) else {
                            continue;
                        };
                        if y > buf.len() || e.size != e.packed as u64 {
                            break;
                        }
                        let (c, p, all, done) =
                            plain.unwrap_or_else(|| (!0, 0, crc::more(0, &buf[from..y]), start));
                        let c = crc::more(c, &buf[done..a]);
                        let p = crc::more(p, &buf[done + s - a..x]);
                        plain = Some((c, p, all, a));
                        if !(crc::along(c ^ p, y - x) ^ all) == e.crc {
                            left = left.checked_sub((off + size) as u64)?;
                            accept(a);
                        }
                        continue;
                    }
                    let (mut b, done) = before.take().unwrap_or((u, start));
                    let fed = b.feed(&buf[done..a], e.size);
                    left = left.checked_sub((a - done) as u64)?;
                    if fed != Ok(a - done) {
                        break;
                    }
                    u = b.clone();
                    before = Some((b, a));
                } else {
                    tail = start;
                }
                let (x, y) = (tail - a + s, last - a + s);
                let Some(rest) = buf.get(x..y) else {
                    continue;
                };
                let had = u.out;
                let fed = u.feed(rest, e.size);
                let used = fed.unwrap_or_else(|n| n) as u64 + u.out - had;
                left = left.checked_sub(used)?;
                if fed == Ok(rest.len()) && e.right(&u) {
                    left = left.checked_sub((off + size) as u64)?;
                    accept(a);
                }
            }
        }
        Some(out)
    }

    /// Check a file inside a ZIP as if there were no second piece; returns
    /// where it ends.
    fn straight(&self, e: &Entry) -> Option<usize> {
        let b = &self.buf[self.h..self.limit];
        let head = b.get(e.off..)?;
        let start = e.off + e.header(head)?;
        if b.get(e.off + 30..e.off + 30 + e.name.len())? != &e.name[..] {
            return None;
        }
        let data = b.get(start..start + e.packed)?;
        let mut u = e.unpacker()?;
        (u.feed(data, e.size) == Ok(data.len()) && e.right(&u)).then_some(start + e.packed)
    }

    // ------------------------------------------------------------ the first piece alone

    /// As much as is certainly good of a file whose rest is not found.
    fn start(&self, format: &str) -> Option<(usize, String)> {
        let d = &self.buf[self.h..self.limit];
        let (mut good, why) = match kind(format) {
            "JPEG" => {
                let look = jpeg::check(d);
                (look.groups >= 16).then_some((look.good, look.quality.reason))?
            }
            "PNG" => {
                let p = self.parts(self.h + 8, self.limit).err()? - self.h;
                // Some of the broken part may still unpack.
                let mut u = Unpacker::zlib();
                let (mut q, mut good) = (8, 8);
                loop {
                    let len = be32(d, q) as usize;
                    let body = d.get(q + 4..)?;
                    let body = &body[..body.len().min(len + 4)];
                    if body.starts_with(b"IDAT") {
                        let fed = u.feed(&body[4..], 1 << 30);
                        good = q + 8 + fed.unwrap_or_else(|n| n);
                        if fed.is_err() {
                            break;
                        }
                    } else if q < p {
                        good = q + 12 + len;
                    }
                    if q >= p {
                        break;
                    }
                    q += 12 + len;
                }
                if u.out < 1024 {
                    return None;
                }
                (good, format!("the checksum of the part at byte {p} is wrong, and the picture stops making sense near byte {good}"))
            }
            "ZIP" => {
                let (mut p, mut n) = (0, 0);
                while let Some(next) = inner(d, p) {
                    p = next;
                    n += 1;
                }
                if n == 0 {
                    return None;
                }
                (
                    p,
                    format!("the first {n} files inside unpack, but the rest and the list of contents are missing"),
                )
            }
            _ => return None,
        };
        good = good.min(d.len());
        good -= d[..good].iter().rev().take_while(|x| **x == 0).count();
        // What the drive holds where the file should go on.
        let next = (self.h + good).next_multiple_of(4096);
        let after = self.buf.get(next..next + 4096).map(classify::classify);
        let after = after.map_or(String::new(), |k| {
            format!("; after it the drive holds {}", k.0)
        });
        Some((good, why + &after))
    }
}

/// Unpack the file inside a ZIP that starts at `p`, without the list;
/// returns where it ends.
fn inner(d: &[u8], p: usize) -> Option<usize> {
    let h = d.get(p..p + 30)?;
    let (flags, method) = (le16(h, 6), le16(h, 8));
    if !h.starts_with(b"PK\x03\x04") || flags & 1 != 0 || !matches!(method, 0 | 8) {
        return None;
    }
    let start = p + 30 + le16(h, 26) + le16(h, 28);
    let after = flags & 8 != 0;
    let mut u = if method == 0 {
        Unpacker::stored()
    } else {
        Unpacker::deflate()
    };
    let data = if after {
        // Its length follows it, so it must have an end mark of its own.
        if method == 0 {
            return None;
        }
        d.get(start..)?
    } else {
        d.get(start..start + le32(h, 18) as usize)?
    };
    let n = u.feed(data, 1 << 30).ok()?;
    if !after {
        return (u.crc() == le32(h, 14)).then_some(start + n);
    }
    // The checksum, usually with a mark before it, then the two lengths.
    let e = start + n;
    let mark = if d.get(e..e + 4)? == b"PK\x07\x08" {
        4
    } else {
        0
    };
    (u.done && u.crc() == le32(d, e + mark)).then_some(e + mark + 12)
}

mod crc {
    //! CRC-32 as sums: the checksum of two stretches together is that of the
    //! first, moved along by the length of the second, plus the second's.

    /// Go on from `c` over `d`, without the usual turning over of bits.
    pub fn more(c: u32, d: &[u8]) -> u32 {
        let mut h = crc32fast::Hasher::new_with_initial(!c);
        h.update(d);
        !h.finalize()
    }

    /// Multiply two polynomials; the highest bit is the lowest power.
    fn times(a: u32, mut b: u32) -> u32 {
        let mut p = 0;
        for i in (0..32).rev() {
            if a >> i & 1 != 0 {
                p ^= b;
            }
            b = (b >> 1) ^ if b & 1 != 0 { 0xEDB8_8320 } else { 0 };
        }
        p
    }

    /// The power of x that stands for `bytes` zero bytes.
    fn power(bytes: usize) -> u32 {
        let (mut by, mut x, mut n) = (1 << 31, 1 << 30, bytes as u64 * 8);
        while n > 0 {
            if n & 1 != 0 {
                by = times(by, x);
            }
            x = times(x, x);
            n >>= 1;
        }
        by
    }

    /// Move `c` along by `bytes`, once.
    pub fn along(c: u32, bytes: usize) -> u32 {
        times(power(bytes), c)
    }

    /// Moves a checksum along by a fixed number of bytes.
    pub struct Shift([[u32; 256]; 4]);

    impl Shift {
        pub fn new(bytes: usize) -> Self {
            let by = power(bytes);
            let mut t = [[0; 256]; 4];
            for (k, t) in t.iter_mut().enumerate() {
                for (i, v) in t.iter_mut().enumerate() {
                    *v = times(by, (i as u32) << (8 * k));
                }
            }
            Self(t)
        }
        pub fn by(&self, c: u32) -> u32 {
            let [a, b, d, e] = c.to_le_bytes().map(usize::from);
            self.0[0][a] ^ self.0[1][b] ^ self.0[2][d] ^ self.0[3][e]
        }
    }

    #[cfg(test)]
    #[test]
    fn moves_along() {
        let d: Vec<u8> = (0..5000u32).map(|i| ((i * i) >> 3) as u8).collect();
        for cut in [0, 1, 700, 4999, 5000] {
            let (a, b) = d.split_at(cut);
            let both = Shift::new(b.len()).by(more(0, a)) ^ more(0, b);
            assert_eq!(both, more(0, &d));
            assert_eq!(along(more(0, a), b.len()) ^ more(0, b), more(0, &d));
        }
        assert_eq!(!more(!0, &d), crc32fast::hash(&d));
    }
}

/// Try to put each broken file together again, in order of place. `taken` are
/// the parts of the drive that belong to whole files. `on_file` is given each
/// file that was joined and proven, and the good start of the others.
pub fn rejoin(
    src: &dyn BlockSource,
    mut broken: Vec<Broken>,
    taken: &[Range],
    opts: &JoinOptions,
    mut on_file: impl FnMut(Piece),
    mut progress: impl FnMut(usize, usize),
) {
    let stopped = || {
        opts.cancel
            .as_ref()
            .is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed))
    };
    let mut taken: Vec<(u64, u64)> = taken
        .iter()
        .map(|r| (r.offset, r.offset + r.length))
        .collect();
    // Checksums prove more than colours do, so JPEG comes last and has less
    // left to go wrong with.
    broken.sort_by_key(|b| (kind(b.format) == "JPEG", b.offset));
    let mut window = Window {
        src,
        base: 0,
        buf: Vec::new(),
    };
    let reach = opts.reach.next_multiple_of(4096);
    let total = broken.len();
    let mut rest = Vec::new();
    // Joined JPEG files wait until all are known: two that claim the same
    // place cannot both be right.
    let mut claims: Vec<(Broken, Piece)> = Vec::new();
    for (i, b) in broken.into_iter().enumerate() {
        if stopped() {
            rest.push((b, "; the search for its rest was stopped"));
            continue;
        }
        progress(i, total);
        if taken.iter().any(|t| b.offset >= t.0 && b.offset < t.1) {
            continue;
        }
        let found = with_area(&mut window, &b, reach, &taken, |area| {
            Some((area.find(b.format), area.h, area.note.get()))
        });
        let (f, h) = match found {
            Some((Some(f), h, _)) => (f, h),
            Some((None, _, note)) => {
                rest.push((b, note));
                continue;
            }
            None => {
                rest.push((b, ""));
                continue;
            }
        };
        let at = |p: usize, n: usize| Range {
            offset: window.base + p as u64,
            length: n as u64,
        };
        let mem = MemSource {
            name: String::new(),
            data: f.data,
        };
        let len = mem.data.len() as u64;
        let ext = default_carvers()
            .iter()
            .find(|c| c.name() == b.format)
            .map_or("bin", |c| c.ext_of(&mem, 0, len));
        let piece = Piece {
            format: b.format,
            ext,
            ranges: vec![at(h, f.a - h), at(f.s, f.end - f.s)],
            data: mem.data,
            quality: complete(format!("joined from two pieces: {}", f.reason)),
        };
        if kind(b.format) == "JPEG" {
            claims.push((b, piece));
        } else {
            taken.extend(piece.ranges.iter().map(|r| (r.offset, r.offset + r.length)));
            on_file(piece);
        }
    }
    let overlap = |a: &Piece, b: &Piece| {
        a.ranges.iter().any(|x| {
            b.ranges
                .iter()
                .any(|y| x.offset < y.offset + y.length && y.offset < x.offset + x.length)
        })
    };
    let clash: Vec<bool> = claims
        .iter()
        .enumerate()
        .map(|(i, a)| {
            claims
                .iter()
                .enumerate()
                .any(|(j, b)| i != j && overlap(&a.1, &b.1))
        })
        .collect();
    for ((b, piece), clash) in claims.into_iter().zip(clash) {
        if clash {
            rest.push((b, "; its rest was also claimed by another file"));
        } else {
            taken.extend(piece.ranges.iter().map(|r| (r.offset, r.offset + r.length)));
            on_file(piece);
        }
    }
    rest.sort_by_key(|b| b.0.offset);
    for (b, note) in rest {
        // Files that were found already are kept after a stop as well.
        if stopped() && b.hit.is_none() {
            continue;
        }
        if taken.iter().any(|t| b.offset >= t.0 && b.offset < t.1) {
            continue;
        }
        if let Some((hit, mut quality)) = b.hit {
            quality.reason += note;
            if let Ok(data) = src.read_vec(hit.offset, hit.len as usize) {
                on_file(Piece {
                    format: hit.format,
                    ext: hit.ext,
                    ranges: vec![Range {
                        offset: hit.offset,
                        length: hit.len,
                    }],
                    data,
                    quality,
                });
            }
            continue;
        }
        let start = with_area(&mut window, &b, reach, &taken, |area| {
            area.start(b.format)
                .map(|(n, why)| (area.buf[area.h..area.h + n].to_vec(), why))
        });
        if let Some((data, why)) = start {
            on_file(Piece {
                format: b.format,
                ext: default_carvers()
                    .iter()
                    .find(|c| c.name() == b.format)
                    .map_or("bin", |c| c.ext()),
                ranges: vec![Range {
                    offset: b.offset,
                    length: data.len() as u64,
                }],
                data,
                quality: damaged(format!("only its start was found: {why}{note}")),
            });
        }
    }
    progress(total, total);
}

fn with_area<T>(
    window: &mut Window,
    b: &Broken,
    reach: u64,
    taken: &[(u64, u64)],
    f: impl FnOnce(&Area) -> Option<T>,
) -> Option<T> {
    // Whole sectors from the start of the source, whatever the file's place.
    let sector = SECTOR as u64;
    let from = b.offset.saturating_sub(reach) / sector * sector;
    let to = b.offset.saturating_add(reach).min(window.src.size());
    window.hold(from, to);
    let mut map = vec![false; window.buf.len().div_ceil(SECTOR)];
    for (s, e) in taken {
        let (s, e) = ((*s).max(from) - from, (*e).min(to).saturating_sub(from));
        if s < e {
            map[s as usize / SECTOR..(e as usize).div_ceil(SECTOR)].fill(true);
        }
    }
    let h = (b.offset - from) as usize;
    let used = map[h / SECTOR..].iter().position(|t| *t);
    let limit = used.map_or(window.buf.len(), |n| (h / SECTOR + n) * SECTOR);
    if limit < h + 32 {
        return None;
    }
    f(&Area {
        buf: &window.buf,
        h,
        limit,
        taken: &map,
        note: Cell::new(""),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{scan_all, ScanOptions};

    fn noise(seed: u32, n: usize) -> Vec<u8> {
        let mut x = seed;
        (0..n)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                (x >> 9) as u8
            })
            .collect()
    }

    fn png(w: u32, h: u32, part: usize) -> Vec<u8> {
        let mut rows = Vec::new();
        for y in 0..h {
            rows.push(0);
            rows.extend(noise(y + 1, w as usize));
        }
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut add = |kind: &[u8], d: &[u8]| {
            out.extend((d.len() as u32).to_be_bytes());
            let body = [kind, d].concat();
            out.extend(&body);
            out.extend(crc32fast::hash(&body).to_be_bytes());
        };
        let size = [w.to_be_bytes(), h.to_be_bytes()].concat();
        add(b"IHDR", &[&size[..], &[8, 0, 0, 0, 0]].concat());
        for d in miniz_oxide::deflate::compress_to_vec_zlib(&rows, 6).chunks(part) {
            add(b"IDAT", d);
        }
        add(b"IEND", &[]);
        out
    }

    fn archive(files: &[Vec<u8>]) -> Vec<u8> {
        let (mut out, mut list) = (Vec::new(), Vec::new());
        for (i, f) in files.iter().enumerate() {
            let packed = miniz_oxide::deflate::compress_to_vec(f, 6);
            let mut same = vec![20, 0, 0, 0, 8, 0, 0, 0, 0, 0];
            same.extend(crc32fast::hash(f).to_le_bytes());
            same.extend((packed.len() as u32).to_le_bytes());
            same.extend((f.len() as u32).to_le_bytes());
            same.extend([2, 0, 0, 0]);
            let name = [b'a' + i as u8, b'x'];
            list.extend(b"PK\x01\x02\x14\0");
            list.extend(&same);
            list.extend([0; 10]);
            list.extend((out.len() as u32).to_le_bytes());
            list.extend(name);
            out.extend(b"PK\x03\x04");
            out.extend(same);
            out.extend(name);
            out.extend(packed);
        }
        let at = out.len() as u32;
        out.extend(&list);
        out.extend(b"PK\x05\x06\0\0\0\0");
        out.extend([files.len() as u8, 0, files.len() as u8, 0]);
        out.extend((list.len() as u32).to_le_bytes());
        out.extend(at.to_le_bytes());
        out.extend([0, 0]);
        out
    }

    fn run(disk: Vec<u8>) -> Vec<Piece> {
        let src = MemSource {
            name: "t".into(),
            data: disk,
        };
        let mut broken = Vec::new();
        scan_all(
            &src,
            &default_carvers(),
            &ScanOptions::default(),
            |h| panic!("nothing is in one piece, but found {h:?}"),
            |offset, format| {
                if Broken::joinable(format) {
                    broken.push(Broken {
                        offset,
                        format,
                        hit: None,
                    });
                }
            },
            |_| {},
        );
        let mut out = Vec::new();
        rejoin(
            &src,
            broken,
            &[],
            &JoinOptions::default(),
            |p| out.push(p),
            |_, _| {},
        );
        out
    }

    /// `f` cut after `a` bytes, with the second piece after or before.
    fn cut(f: &[u8], a: usize, backward: bool) -> Vec<u8> {
        let pad = |mut v: Vec<u8>| {
            v.resize(v.len().next_multiple_of(4096), 0);
            v
        };
        let (x, y) = (pad(f[..a].to_vec()), pad(f[a..].to_vec()));
        let gap = vec![b'g'; 12288];
        if backward {
            [&gap[..], &y, &gap, &x, &gap].concat()
        } else {
            [&gap[..], &x, &gap, &y, &gap].concat()
        }
    }

    #[test]
    fn joins_two_pieces_everywhere() {
        let docs: Vec<Vec<u8>> = (1..6)
            .map(|i| noise(i, 9000).iter().map(|b| b % 50 + 40).collect())
            .collect();
        for f in [png(90, 300, 2000), png(300, 150, 1 << 20), archive(&docs)] {
            for a in (4096..f.len()).step_by(4096) {
                for backward in [false, true] {
                    let got = run(cut(&f, a, backward));
                    assert_eq!(got.len(), 1, "cut at {a}, {backward}");
                    assert_eq!(got[0].quality.verdict, Verdict::Complete);
                    assert_eq!(got[0].ranges.len(), 2);
                    assert!(got[0].data == f, "wrong join, cut at {a}, {backward}");
                }
            }
        }
    }

    #[test]
    fn keeps_what_was_found_when_stopped() {
        let src = MemSource {
            name: "m".into(),
            data: png(90, 300, 2000),
        };
        let mut hits = Vec::new();
        let carvers = default_carvers();
        crate::scan(
            &src,
            &carvers,
            &Default::default(),
            |h| hits.push(h.clone()),
            |_| {},
        );
        assert_eq!(hits.len(), 1);
        let seen = |hit| Broken {
            offset: 0,
            format: hits[0].format,
            hit,
        };
        let known = Some((hits[0].clone(), damaged("its middle is missing")));
        let opts = JoinOptions {
            cancel: Some(std::sync::Arc::new(true.into())),
            ..Default::default()
        };
        for (b, n) in [(seen(known), 1), (seen(None), 0)] {
            let mut out = Vec::new();
            rejoin(&src, vec![b], &[], &opts, |p| out.push(p), |_, _| {});
            assert_eq!(out.len(), n);
            assert!(out.iter().all(|p| p.quality.reason.contains("stopped")));
        }
    }

    #[test]
    fn never_calls_a_partial_file_whole() {
        for f in [
            png(90, 300, 2000),
            archive(&[noise(7, 9000), noise(8, 9000)]),
        ] {
            // The second piece is there, but part of it was overwritten.
            let mut disk = cut(&f, 8192, false);
            let at = 12288 + 8192 + 12288 + 700;
            disk[at..at + 512].fill(1);
            for p in run(disk) {
                assert_eq!(p.quality.verdict, Verdict::Damaged);
                assert_eq!(p.ranges.len(), 1);
            }
        }
    }
}
