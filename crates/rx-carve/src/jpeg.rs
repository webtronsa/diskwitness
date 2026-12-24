//! Decoding of JPEG picture data far enough to tell whether it is whole:
//! every code, the number of blocks and the average colour of each. The
//! format has no checksum, so this is the only proof there is.

use crate::quality::{Quality, Verdict};
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

/// Codes of one Huffman table, by their first 16 bits: length and value.
struct Huff(Vec<u16>);

impl Huff {
    fn new(counts: &[u8], values: &[u8]) -> Option<Self> {
        let mut t = vec![0u16; 1 << 16];
        let (mut code, mut k) = (0usize, 0);
        for (i, &n) in counts.iter().enumerate() {
            let len = i + 1;
            for _ in 0..n {
                if code >= 1 << len {
                    return None;
                }
                let at = code << (16 - len);
                let v = *values.get(k)?;
                t[at..at + (1 << (16 - len))].fill((len as u16) << 8 | v as u16);
                k += 1;
                code += 1;
            }
            code <<= 1;
        }
        Some(Self(t))
    }
}

/// Reads bits of picture data, going on in a second piece when the first ends.
struct Bits<'a> {
    cur: &'a [u8],
    pos: usize,
    next: Option<(&'a [u8], usize)>,
    second: bool,
    acc: u64,
    n: u32,
    /// Where each of the last eight bytes came from.
    from: [(usize, bool); 8],
    loaded: usize,
    /// The marker that ended the data, and where it is.
    marker: Option<(u8, usize, bool)>,
    ended: bool,
}

impl<'a> Bits<'a> {
    fn new(cur: &'a [u8], pos: usize, bit: u8, next: Option<(&'a [u8], usize)>) -> Self {
        let mut b = Self {
            cur,
            pos,
            next,
            second: false,
            acc: 0,
            n: 0,
            from: [(0, false); 8],
            loaded: 0,
            marker: None,
            ended: false,
        };
        b.fill();
        b.take((bit as u32).min(b.n));
        b
    }

    fn byte(&mut self) -> Option<(u8, usize, bool)> {
        loop {
            if let Some(&b) = self.cur.get(self.pos) {
                self.pos += 1;
                return Some((b, self.pos - 1, self.second));
            }
            (self.cur, self.pos) = self.next.take()?;
            self.second = true;
        }
    }

    fn fill(&mut self) {
        while self.n <= 56 && self.marker.is_none() && !self.ended {
            let Some((b, at, second)) = self.byte() else {
                self.ended = true;
                return;
            };
            if b == 0xFF {
                loop {
                    match self.byte() {
                        None => {
                            self.ended = true;
                            return;
                        }
                        Some((0, ..)) => break,
                        Some((0xFF, ..)) => {}
                        Some((m, ..)) => {
                            self.marker = Some((m, at, second));
                            return;
                        }
                    }
                }
            }
            self.acc |= (b as u64) << (56 - self.n);
            self.n += 8;
            self.from[self.loaded & 7] = (at, second);
            self.loaded += 1;
        }
    }

    fn take(&mut self, n: u32) {
        if n > 0 {
            self.acc <<= n;
            self.n -= n;
        }
    }

    fn code(&mut self, h: &Huff) -> Option<u8> {
        if self.n < 16 {
            self.fill();
        }
        let e = h.0[(self.acc >> 48) as usize];
        let len = (e >> 8) as u32;
        if len == 0 || len > self.n {
            return None;
        }
        self.take(len);
        Some(e as u8)
    }

    fn value(&mut self, size: u32) -> Option<i32> {
        if size == 0 {
            return Some(0);
        }
        if self.n < size {
            self.fill();
            if self.n < size {
                return None;
            }
        }
        let v = (self.acc >> (64 - size)) as i32;
        self.take(size);
        Some(if v < 1 << (size - 1) {
            v - (1 << size) + 1
        } else {
            v
        })
    }

    /// Where the next bit is: byte, whether in the second piece, and bit.
    fn place(&mut self) -> Option<(usize, bool, u8)> {
        if self.n == 0 {
            self.fill();
        }
        if self.n == 0 {
            return self.marker.map(|m| (m.1, m.2, 0));
        }
        let back = self.n.div_ceil(8) as usize;
        let (at, second) = self.from[(self.loaded - back) & 7];
        Some((at, second, ((8 - self.n % 8) % 8) as u8))
    }

    /// At the end mark, with nothing left but filling.
    fn finished(&mut self) -> bool {
        self.fill();
        self.n < 8
            && self.marker.is_some_and(|m| m.0 == 0xD9)
            && (self.n == 0 || self.acc >> (64 - self.n) == (1 << self.n) - 1)
    }

    /// Pass restart marker number `k`.
    fn restart(&mut self, k: u32) -> bool {
        self.fill();
        if self.n >= 8 || self.marker.map(|m| m.0) != Some(0xD0 + (k % 8) as u8) {
            return false;
        }
        self.marker = None;
        self.acc = 0;
        self.n = 0;
        true
    }
}

struct Component {
    id: u8,
    h: u32,
    v: u32,
    q: usize,
    dc: usize,
    ac: usize,
}

#[derive(Default)]
struct Head {
    w: u32,
    h: u32,
    parts: Vec<Component>,
    dc: [Option<Huff>; 4],
    ac: [Option<Huff>; 4],
    q: [i32; 4],
    every: u32,
    tables: u32,
    /// The parts in the current scan.
    scan: Vec<usize>,
    /// Why the picture data cannot be decoded here.
    odd: Option<&'static str>,
}

enum Next {
    Scan(usize),
    End(usize),
}

/// What went wrong and where.
type Fault = (String, usize);

struct Part<'a> {
    dc: &'a Huff,
    ac: &'a Huff,
    blocks: u32,
    /// Blocks side by side.
    wide: u32,
    q: i32,
}

/// How the blocks of a scan are laid out.
struct Plan<'a> {
    parts: Vec<Part<'a>>,
    /// Groups of blocks (MCUs) in the scan, and in one row.
    count: u32,
    across: u32,
    every: u32,
}

/// Colours of a group of blocks: brightness at the top left, top right, bottom
/// left and bottom right, then the two averages of colour (Cb, Cr).
type Colour = [i32; 6];

impl Head {
    fn segments(&mut self, d: &[u8], mut p: usize) -> Result<Next, Fault> {
        let cut = |p| ("it stops before its end mark".to_string(), p);
        loop {
            let (Some(&f), Some(&m)) = (d.get(p), d.get(p + 1)) else {
                return Err(cut(p));
            };
            if f != 0xFF {
                return Err(("the header is broken".into(), p));
            }
            match m {
                0xFF => {
                    p += 1;
                    continue;
                }
                0xD9 => return Ok(Next::End(p + 2)),
                0x01 | 0xD0..=0xD7 => {
                    p += 2;
                    continue;
                }
                0x00 | 0xD8 => return Err(("the header is broken".into(), p)),
                _ => {}
            }
            let (Some(&a), Some(&b)) = (d.get(p + 2), d.get(p + 3)) else {
                return Err(cut(p));
            };
            let end = p + 2 + (a as usize * 256 + b as usize);
            let Some(s) = d.get(p + 4..end) else {
                return Err(if end < p + 4 {
                    ("the header is broken".into(), p)
                } else {
                    cut(d.len())
                });
            };
            if self.segment(m, s).is_none() {
                return Err(("the header is broken".into(), p));
            }
            p = end;
            if m == 0xDA {
                return Ok(Next::Scan(p));
            }
        }
    }

    fn segment(&mut self, m: u8, mut s: &[u8]) -> Option<()> {
        let two = |s: &[u8], o: usize| Some(*s.get(o)? as u32 * 256 + *s.get(o + 1)? as u32);
        match m {
            0xDB => {
                while !s.is_empty() {
                    let (wide, t) = (s[0] >> 4 != 0, s[0] as usize & 15);
                    let first = if wide { two(s, 1)? } else { *s.get(1)? as u32 };
                    *self.q.get_mut(t)? = first as i32;
                    s = s.get(if wide { 129 } else { 65 }..)?;
                }
            }
            0xC4 => {
                while !s.is_empty() {
                    // No picture needs more; damaged ones may claim thousands.
                    self.tables += 1;
                    let counts = s.get(1..17).filter(|_| self.tables <= 256)?;
                    let n: usize = counts.iter().map(|c| *c as usize).sum();
                    let table = Huff::new(counts, s.get(17..17 + n)?)?;
                    let set = if s[0] >> 4 == 0 {
                        &mut self.dc
                    } else {
                        &mut self.ac
                    };
                    *set.get_mut(s[0] as usize & 15)? = Some(table);
                    s = &s[17 + n..];
                }
            }
            0xDD => self.every = two(s, 0)?,
            0xCC => self.odd = Some("a rare kind of JPEG (arithmetic coding)"),
            0xC0..=0xCF => {
                self.h = two(s, 1)?;
                self.w = two(s, 3)?;
                self.odd = match m {
                    0xC0 | 0xC1 if s[0] != 8 => Some("a JPEG with 12-bit colour"),
                    0xC0 | 0xC1 if self.h == 0 => Some("a JPEG that gives its height at the end"),
                    0xC0 | 0xC1 => None,
                    0xC2 => Some("a progressive JPEG"),
                    _ => Some("a rare kind of JPEG"),
                };
                self.parts.clear();
                for i in 0..*s.get(5)? as usize {
                    let c = s.get(6 + i * 3..9 + i * 3)?;
                    let (h, v) = ((c[1] >> 4) as u32, (c[1] & 15) as u32);
                    if !(1..=4).contains(&h) || !(1..=4).contains(&v) || c[2] > 3 || i > 3 {
                        return None;
                    }
                    self.parts.push(Component {
                        id: c[0],
                        h,
                        v,
                        q: c[2] as usize,
                        dc: 0,
                        ac: 0,
                    });
                }
            }
            0xDA => {
                self.scan.clear();
                let n = *s.first()? as usize;
                if n == 0 || n > self.parts.len() || s.len() < 4 + n * 2 {
                    return None;
                }
                for c in s[1..].chunks(2).take(n) {
                    let i = self.parts.iter().position(|p| p.id == c[0])?;
                    self.parts[i].dc = (c[1] >> 4) as usize;
                    self.parts[i].ac = (c[1] & 15) as usize;
                    self.scan.push(i);
                }
            }
            _ => {}
        }
        Some(())
    }

    fn plan(&self) -> Option<Plan<'_>> {
        let hmax = self.parts.iter().map(|c| c.h).max()?;
        let vmax = self.parts.iter().map(|c| c.v).max()?;
        let alone = self.scan.len() == 1;
        let mut parts = Vec::new();
        for &i in &self.scan {
            let c = &self.parts[i];
            parts.push(Part {
                dc: self.dc.get(c.dc)?.as_ref()?,
                ac: self.ac.get(c.ac)?.as_ref()?,
                blocks: if alone { 1 } else { c.h * c.v },
                wide: if alone { 1 } else { c.h },
                q: self.q[c.q].max(1),
            });
        }
        let (across, down) = if alone {
            let c = &self.parts[self.scan[0]];
            (
                (self.w * c.h).div_ceil(hmax).div_ceil(8),
                (self.h * c.v).div_ceil(vmax).div_ceil(8),
            )
        } else {
            (self.w.div_ceil(8 * hmax), self.h.div_ceil(8 * vmax))
        };
        (across * down > 0).then_some(Plan {
            parts,
            count: across * down,
            across,
            every: self.every,
        })
    }
}

impl Plan<'_> {
    /// Decode one group of blocks. With `sums`, the running averages are kept
    /// and must stay within what a picture can hold.
    fn group(&self, b: &mut Bits, mut sums: Option<&mut [i32; 4]>) -> Option<Colour> {
        let mut out = [0; 6];
        for (i, part) in self.parts.iter().enumerate() {
            let mut total = 0;
            for n in 0..part.blocks {
                let size = b.code(part.dc)?;
                if size > 11 {
                    return None;
                }
                let diff = b.value(size as u32)?;
                if let Some(s) = sums.as_deref_mut() {
                    s[i] += diff;
                    let v = s[i] * part.q;
                    if v.abs() > 1100 + 2 * part.q {
                        return None;
                    }
                    total += v;
                    if i == 0 {
                        let last = part.blocks - 1;
                        for (k, at) in [0, part.wide - 1, last + 1 - part.wide, last]
                            .iter()
                            .enumerate()
                        {
                            if n == *at {
                                out[k] = v;
                            }
                        }
                    }
                }
                let mut k = 1;
                while k < 64 {
                    let c = b.code(part.ac)?;
                    let (run, size) = (c >> 4, c & 15);
                    match (run, size) {
                        (0, 0) => break,
                        (15, 0) => k += 16,
                        (_, 0) | (_, 11..) => return None,
                        _ => {
                            k += run as u32;
                            b.value(size as u32)?;
                            if k > 63 {
                                return None;
                            }
                            k += 1;
                            continue;
                        }
                    }
                    if k > 63 {
                        return None;
                    }
                }
            }
            if i == 1 || i == 2 {
                out[i + 3] = total / part.blocks as i32;
            }
        }
        Some(out)
    }

    /// Decode the whole scan at `start`; `each` gets the colour of every
    /// group. Returns where the marker after it is.
    fn decode(
        &self,
        d: &[u8],
        start: usize,
        mut each: impl FnMut(Colour),
    ) -> Result<usize, (u32, usize)> {
        let mut b = Bits::new(d, start, 0, None);
        let mut sums = [0; 4];
        for i in 0..self.count {
            if self.every > 0 && i > 0 && i.is_multiple_of(self.every) {
                if !b.restart(i / self.every - 1) {
                    return Err((i, b.pos));
                }
                sums = [0; 4];
            }
            match self.group(&mut b, Some(&mut sums)) {
                Some(c) => each(c),
                None => return Err((i, b.pos)),
            }
        }
        b.fill();
        match b.marker {
            Some(m) if b.n < 8 => Ok(m.1),
            _ => Err((self.count, b.pos)),
        }
    }
}

pub(crate) struct Look {
    pub quality: Quality,
    /// Bytes from the start that are known to be good.
    pub good: usize,
    /// Groups of blocks that decode, in the scan that failed.
    pub groups: u32,
    /// Where the end mark was.
    pub end: Option<usize>,
}

/// Judge a JPEG that starts at the start of `d`.
pub(crate) fn check(d: &[u8]) -> Look {
    let look = |verdict, reason: String, good, groups, end| Look {
        quality: Quality { verdict, reason },
        good,
        groups,
        end,
    };
    let bad = |(why, at): Fault, groups| look(Verdict::Damaged, why, at, groups, None);
    let mut head = Head::default();
    let (mut p, mut scans, mut total) = (2, 0, 0);
    loop {
        let start = match head.segments(d, p) {
            Err(f) => return bad(f, total),
            Ok(Next::Scan(s)) => s,
            Ok(Next::End(_)) if scans == 0 => return bad(("it holds no picture".into(), p), 0),
            Ok(Next::End(e)) => {
                return match head.odd {
                    Some(odd) => look(
                        Verdict::CannotTell,
                        format!("{odd}: its parts are in order up to the end mark, but the picture data were not decoded"),
                        e,
                        0,
                        Some(e),
                    ),
                    None => look(
                        Verdict::Complete,
                        format!("all {total} blocks of the picture decode, exactly as many as its size needs"),
                        e,
                        total,
                        Some(e),
                    ),
                }
            }
        };
        scans += 1;
        if head.odd.is_some() {
            // To the next marker that is not part of the picture data.
            let mut q = start;
            p = loop {
                let Some(i) = d.get(q..).and_then(|r| memchr::memchr(0xFF, r)) else {
                    return bad(("it stops before its end mark".into(), d.len()), 0);
                };
                match d.get(q + i + 1) {
                    Some(0x00 | 0xD0..=0xD7) => q += i + 2,
                    Some(0xFF) => q += i + 1,
                    _ => break q + i,
                }
            };
            continue;
        }
        let Some(plan) = head.plan() else {
            return bad(("a table it needs is missing".into(), start), 0);
        };
        match plan.decode(d, start, |_| {}) {
            Ok(m) => p = m,
            Err((n, at)) => {
                let why = if at >= d.len() {
                    format!("the picture data stop after {n} of {} blocks", plan.count)
                } else if n == plan.count {
                    format!("all {n} blocks decode, but more data follow where the end should be, so some are not its own")
                } else {
                    format!(
                        "the picture data stop making sense near byte {at}, after {n} of {} blocks",
                        plan.count
                    )
                };
                return bad((why, at), n);
            }
        }
        total = total.max(plan.count);
    }
}

/// Where a group of blocks starts.
struct Start {
    pos: usize,
    bit: u8,
}

/// A possible join: the first piece ends at `a`, the second is `s..end`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Split {
    pub a: usize,
    pub s: usize,
    pub end: usize,
    /// The first group of blocks that lies wholly in the second piece.
    pub group: u32,
}

/// A quick hash for places, which are already spread out.
#[derive(Default)]
struct Spread(u64);

impl Hasher for Spread {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, b: &[u8]) {
        for x in b {
            self.write_u64(*x as u64);
        }
    }
    fn write_u64(&mut self, x: u64) {
        self.0 = (self.0 ^ x)
            .wrapping_mul(0x9E37_79B9_7F4A_7C15)
            .rotate_left(29);
    }
}

/// Groups left until the end mark and where that is, if it is ever reached.
type Rest = Option<(u32, usize)>;

/// Decoding from any place to the end mark, remembering every place passed.
/// Codes fall back into step soon after a wrong start, so this costs little
/// more than decoding everything once.
struct Tails<'a> {
    buf: &'a [u8],
    plan: &'a Plan<'a>,
    /// By place: byte times eight, plus bit.
    seen: HashMap<u64, Rest, BuildHasherDefault<Spread>>,
    /// For every sector, whether it may be part of the second piece.
    open: &'a [bool],
    left: u32,
}

impl Tails<'_> {
    fn rest(&mut self, pos: usize, bit: u8) -> Rest {
        let mut b = Bits::new(self.buf, pos, bit, None);
        let mut path = Vec::new();
        let mut found = loop {
            let Some((pos, _, bit)) = b.place() else {
                break None;
            };
            let place = pos as u64 * 8 + bit as u64;
            if let Some(v) = self.seen.get(&place) {
                break *v;
            }
            if b.finished() {
                break Some((0, b.pos));
            }
            if self.left == 0 || !self.open[pos / 512] {
                break None;
            }
            self.left -= 1;
            path.push(place);
            if self.plan.group(&mut b, None).is_none() {
                break None;
            }
        };
        for k in path.into_iter().rev() {
            found = found.map(|(n, e)| (n + 1, e));
            self.seen.insert(k, found);
        }
        found
    }
}

/// How far out a count of blocks may be to be a near miss, both ways together.
pub(crate) const NEAR: u32 = 64;

/// Find the ways to join a JPEG at `h` in `buf` to a second piece so that it
/// decodes with exactly the right number of blocks. `limit` is where the first
/// piece must have ended; `free` says whether a place may hold a second piece.
/// None when the search was too large to finish. The number is that of near
/// misses, up to [`NEAR`] blocks out: it tells how often pieces that do not
/// belong together come close, and so how often one may fit by chance.
pub(crate) fn splits(
    buf: &[u8],
    h: usize,
    limit: usize,
    step: usize,
    free: &dyn Fn(usize) -> bool,
) -> Option<(Vec<Split>, u32)> {
    const MOST: u32 = 4 << 20;
    let mut out = Vec::new();
    let mut head = Head::default();
    let Ok(Next::Scan(start)) = head.segments(&buf[..limit], h + 2) else {
        return Some((out, 0));
    };
    if head.odd.is_some() || head.scan.len() != head.parts.len() {
        return Some((out, 0));
    }
    let Some(plan) = head.plan().filter(|p| p.count <= MOST) else {
        return Some((out, 0));
    };
    // Empty space decodes as endless flat picture, so it must be kept out.
    let mut open: Vec<bool> = (0..buf.len()).step_by(512).map(free).collect();
    for (block, open) in buf.chunks(4096).zip(open.chunks_mut(8)) {
        if block.iter().all(|b| *b == block[0]) {
            open.fill(false);
        }
    }
    let limit = open[start / 512..]
        .iter()
        .position(|o| !o)
        .map_or(limit, |n| limit.min((start / 512 + n) * 512));
    if limit <= start {
        return Some((out, 0));
    }
    // What decodes when read straight on. The first piece ends within it.
    let mut starts = Vec::new();
    let mut b = Bits::new(&buf[..limit], start, 0, None);
    let mut sums = [0; 4];
    for i in 0..plan.count {
        let Some((pos, _, bit)) = b.place() else {
            break;
        };
        starts.push(Start { pos, bit });
        if plan.every > 0 && i > 0 && i.is_multiple_of(plan.every) {
            if !b.restart(i / plan.every - 1) {
                break;
            }
            sums = [0; 4];
        }
        if plan.group(&mut b, Some(&mut sums)).is_none() {
            break;
        }
    }
    let last = (b.pos.min(limit) - h) / step;
    let first = ((start - h) / step + 1).max(last.saturating_sub(2047));

    // Picture data hold no byte FF without a 00 or a restart mark after it.
    let likely = |s: usize| {
        let d = &buf[s..(s + 4096).min(buf.len())];
        let mut p = 0;
        while let Some(i) = memchr::memchr(0xFF, &d[p..]) {
            match d.get(p + i + 1) {
                None | Some(0xD9) => return true,
                Some(0x00) => p += i + 2,
                Some(0xFF) => p += i + 1,
                Some(0xD0..=0xD7) if plan.every > 0 => p += i + 2,
                _ => return false,
            }
        }
        d.iter().any(|b| *b != d[0])
    };
    let seconds: Vec<usize> = (h % step..buf.len())
        .step_by(step)
        .filter(|s| open[s / 512] && likely(*s))
        .collect();
    let mut tails = Tails {
        buf,
        plan: &plan,
        seen: HashMap::default(),
        open: &open,
        left: MOST,
    };
    // With restart marks, how many come after each place before the end mark.
    let mut marks = Vec::new();
    if plan.every > 0 {
        let mut p = 0;
        while let Some(i) = memchr::memchr(0xFF, &buf[p..]) {
            let at = p + i;
            p = (at + 2).min(buf.len());
            match buf.get(at + 1) {
                Some(0x00) => {}
                Some(0xFF) => p = at + 1,
                Some(m) => marks.push((at, *m)),
                None => break,
            }
        }
    }
    // The index in `marks` of the first that is no restart mark, from each on.
    let mut ends = vec![marks.len(); marks.len() + 1];
    for i in (0..marks.len()).rev() {
        ends[i] = if matches!(marks[i].1, 0xD0..=0xD7) {
            ends[i + 1]
        } else {
            i
        };
    }
    let after = |s: usize| {
        let i = marks.partition_point(|m| m.0 < s);
        let e = ends[i];
        (marks.get(e)?.1 == 0xD9).then_some((e - i) as u32)
    };
    let mut near = 0;
    let mut left = 4 * MOST;
    for k in first..=last {
        let a = h + k * step;
        let i0 = starts.partition_point(|s| s.pos < a);
        let Some(from) = i0.checked_sub(1).map(|i| &starts[i]) else {
            continue;
        };
        for &s in seconds.iter().filter(|s| **s > a || **s < h) {
            if left == 0 || tails.left == 0 {
                return None;
            }
            left -= 1;
            let rows = |n: u32| n.checked_div(plan.every);
            if let (Some(all), Some(done)) = (rows(plan.count - 1), rows(i0 as u32 - 1)) {
                // The count of restart marks must fit before anything else.
                let need = all - done;
                match after(s) {
                    Some(n) if n == need || n == need + 1 => near += 1,
                    _ => continue,
                }
            }
            let mut b = Bits::new(&buf[..a], from.pos, from.bit, Some((buf, s)));
            let mut i = i0 as u32 - 1;
            let mut group = None;
            while let Some((pos, second, bit)) = b.place() {
                if second && group.is_none() {
                    group = Some(i);
                }
                if b.finished() {
                    if i == plan.count {
                        out.push(Split {
                            a,
                            s,
                            end: b.pos,
                            group: group.unwrap_or(i),
                        });
                    }
                    break;
                }
                if i >= plan.count {
                    break;
                }
                if second && plan.every == 0 {
                    if let Some((n, end)) = tails.rest(pos, bit) {
                        let off = (i + n).abs_diff(plan.count);
                        near += (off > 0 && off <= NEAR / 2) as u32;
                        if off == 0 {
                            out.push(Split {
                                a,
                                s,
                                end,
                                group: i,
                            });
                        }
                    }
                    break;
                }
                if left == 0 || tails.left == 0 {
                    return None;
                }
                left -= 1;
                if plan.every > 0
                    && i > 0
                    && i.is_multiple_of(plan.every)
                    && !b.restart(i / plan.every - 1)
                {
                    break;
                }
                if plan.group(&mut b, None).is_none() {
                    break;
                }
                i += 1;
            }
        }
        if out.len() > 100 {
            return None;
        }
    }
    (tails.left > 0).then_some((out, near))
}

/// Whether the colours of a joined picture run on across the join as they do
/// in the rest of it. If so, returns the share of wrong pieces that would have
/// passed too: high in a smooth picture, where this means little.
pub(crate) fn seamless(d: &[u8], group: u32) -> Option<f64> {
    let mut head = Head::default();
    let Ok(Next::Scan(start)) = head.segments(d, 2) else {
        return None;
    };
    let plan = head.plan()?;
    let mut c: Vec<Colour> = Vec::new();
    if plan.decode(d, start, |x| c.push(x)).is_err() {
        return None;
    }
    let (n, across, j) = (c.len(), plan.across as usize, group as usize);
    if j < across || j >= n {
        return None;
    }
    let window = across.min(200).min(n - j);
    if window < 12 {
        return None;
    }
    // How a row that starts at `low`, with `add` to its colours, differs from
    // the one that starts at `up`, where the two touch.
    let differ = |low: usize, up: usize, add: Colour| -> [f64; 3] {
        let mut sum = [0; 3];
        for (l, u) in c[low..low + window].iter().zip(&c[up..up + window]) {
            let off = |k: usize, m: usize| (l[k] + add[k] - u[m]).abs() as i64;
            sum[0] += (off(0, 2) + off(1, 3)) / 2;
            sum[1] += off(4, 4);
            sum[2] += off(5, 5);
        }
        sum.map(|s| s as f64 / window as f64)
    };
    // How much rows usually differ, away from the join.
    let last = n - window;
    let usual: Vec<[f64; 3]> = (across..=last)
        .step_by((n / 2000).max(1))
        .filter(|x| x + window <= j || *x >= j + across + window)
        .map(|x| differ(x, x - across, [0; 6]))
        .collect();
    if usual.len() < 20 {
        return None;
    }
    let mut middle = [0.0f64; 3];
    for (k, m) in middle.iter_mut().enumerate() {
        let mut v: Vec<f64> = usual.iter().map(|u| u[k]).collect();
        v.sort_by(f64::total_cmp);
        *m = v[v.len() / 2] + 1.0;
    }
    let score = |d: [f64; 3]| -> f64 { d.iter().zip(&middle).map(|(d, m)| d / m).sum() };
    let mut scores: Vec<f64> = usual.iter().map(|u| score(*u)).collect();
    scores.sort_by(f64::total_cmp);
    let most = scores[scores.len() * 19 / 20].max(1.5 * plan.parts.len().min(3) as f64);
    if score(differ(j, j - across, [0; 6])) > most {
        return None;
    }
    // Would another piece have passed too? Colours are stored as steps from
    // the group before, so a wrong piece goes on from the last right colour.
    let (mut x, mut tried, mut passed) = (0x2545_F491u32, 0, 0);
    for _ in 0..4000 {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        let p = 1 + x as usize % last;
        if p.abs_diff(j) < across * 2 {
            continue;
        }
        let mut add = [0; 6];
        if plan.every == 0 {
            for (k, a) in add.iter_mut().enumerate() {
                let k = k.max(3);
                *a = c[j - 1][k] - c[p - 1][k];
            }
        }
        tried += 1;
        passed += (score(differ(p, j - across, add)) <= most) as u32;
    }
    (tried >= 500).then_some((passed + 1) as f64 / tried as f64)
}
