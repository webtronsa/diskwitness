//! A plain verdict on each carved file, from the checks its own format
//! allows. Only a file whose contents were really verified is "complete";
//! one that merely has the right shape is "cannot tell".

use crate::unpack::Unpacker;
use crate::{jpeg, Hit};
use memchr::memmem;
use rx_media::BlockSource;
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Complete,
    Damaged,
    CannotTell,
}

impl std::fmt::Display for Verdict {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(match self {
            Verdict::Complete => "complete",
            Verdict::Damaged => "damaged",
            Verdict::CannotTell => "cannot tell",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Quality {
    pub verdict: Verdict,
    /// Why, in words.
    pub reason: String,
}

pub(crate) fn complete(reason: impl Into<String>) -> Quality {
    Quality {
        verdict: Verdict::Complete,
        reason: reason.into(),
    }
}
pub(crate) fn damaged(reason: impl Into<String>) -> Quality {
    Quality {
        verdict: Verdict::Damaged,
        reason: reason.into(),
    }
}
pub(crate) fn cannot_tell(reason: impl Into<String>) -> Quality {
    Quality {
        verdict: Verdict::CannotTell,
        reason: reason.into(),
    }
}

/// Larger files are not read again to check them.
const MOST: u64 = 256 << 20;
/// Nor is more than this unpacked from one file.
const MOST_OUT: u64 = 1 << 29;

pub(crate) fn le16(b: &[u8], o: usize) -> usize {
    b.get(o..o + 2)
        .map_or(0, |s| u16::from_le_bytes([s[0], s[1]]) as usize)
}
pub(crate) fn le32(b: &[u8], o: usize) -> u32 {
    b.get(o..o + 4)
        .map_or(0, |s| u32::from_le_bytes(s.try_into().unwrap()))
}
pub(crate) fn be32(b: &[u8], o: usize) -> u32 {
    le32(b, o).swap_bytes()
}

/// Judge a file found by [`crate::scan`].
pub fn check(src: &dyn BlockSource, hit: &Hit) -> Quality {
    let kind = hit.format.split(' ').next().unwrap_or("");
    if kind == "ISO-BMFF" {
        return movie(src, hit.offset, hit.len);
    }
    if kind == "FLAC" {
        return match crate::media::flac(src, hit.offset) {
            Some(f) if f.whole => complete(format!(
                "all {} pieces of sound match their checksums",
                f.frames
            )),
            Some(f) if f.frames > 0 => damaged(format!(
                "the sound breaks off after {} good pieces",
                f.frames
            )),
            _ => cannot_tell("it says nothing about its sound"),
        };
    }
    if kind == "gzip" {
        // Its length is only found by unpacking all of it.
        return complete("what it holds unpacks and matches its checksum");
    }
    if kind == "TAR" {
        let last = src.read_vec(hit.offset + hit.len.saturating_sub(512), 512);
        return if last.is_ok_and(|b| b.iter().all(|b| *b == 0)) {
            cannot_tell("it is whole in shape, but its files have no checksums")
        } else {
            damaged("it breaks off; the files before that point can be unpacked")
        };
    }
    if !matches!(
        kind,
        "JPEG" | "PNG" | "GIF" | "ZIP" | "PDF" | "7-Zip" | "Ogg"
    ) {
        return cannot_tell(
            "its start is right and gives this length, but nothing in it was checked further",
        );
    }
    if hit.len > MOST {
        return cannot_tell("its shape is right, but it is too large to check every part");
    }
    match src.read_vec(hit.offset, hit.len as usize) {
        Ok(d) if d.len() as u64 == hit.len => check_bytes(hit.format, &d),
        _ => damaged("part of it could not be read from the drive"),
    }
}

/// Judge a whole file in memory. `format` is the name its carver gives.
pub fn check_bytes(format: &str, d: &[u8]) -> Quality {
    match format.split(' ').next().unwrap_or("") {
        "JPEG" => {
            let look = jpeg::check(d);
            match look.end {
                Some(e) if e != d.len() => damaged("it does not end at its end mark"),
                _ => look.quality,
            }
        }
        "PNG" => png(d),
        "GIF" => gif(d).unwrap_or_else(|| damaged("it stops before its end")),
        "ZIP" => zip(d).quality,
        "PDF" => pdf(d),
        "7-Zip" => seven(d),
        "Ogg" => ogg(d),
        _ => cannot_tell("this kind of file has no check here"),
    }
}

// ---------------------------------------------------------------- PNG

/// Bytes of picture data a PNG with this first chunk unpacks to.
fn png_size(ihdr: &[u8]) -> Option<u64> {
    let (w, h) = (be32(ihdr, 0) as u64, be32(ihdr, 4) as u64);
    let samples = match ihdr.get(9)? {
        0 | 3 => 1,
        2 => 3,
        4 => 2,
        6 => 4,
        _ => return None,
    };
    let bits = samples * *ihdr.get(8)? as u64;
    if w == 0 || h == 0 || w > 1 << 24 || h > 1 << 24 {
        return None;
    }
    let part = |w: u64, h: u64| {
        if w == 0 {
            0
        } else {
            h * (1 + (w * bits).div_ceil(8))
        }
    };
    Some(if *ihdr.get(12)? == 0 {
        part(w, h)
    } else {
        // Seven passes over an 8 by 8 pattern: first column and row, steps.
        [
            (0, 0, 8, 8),
            (4, 0, 8, 8),
            (0, 4, 4, 8),
            (2, 0, 4, 4),
            (0, 2, 2, 4),
            (1, 0, 2, 2),
            (0, 1, 1, 2),
        ]
        .iter()
        .map(|(x, y, dx, dy)| {
            part(
                (w + dx - 1).saturating_sub(*x) / dx,
                (h + dy - 1).saturating_sub(*y) / dy,
            )
        })
        .sum()
    })
}

fn png(d: &[u8]) -> Quality {
    let mut p = 8;
    let mut want = None;
    let mut data = Unpacker::zlib();
    let mut whole = true;
    loop {
        let len = be32(d, p) as usize;
        let Some(body) = d.get(p + 4..).and_then(|r| r.get(..len + 4)) else {
            return damaged(format!("it stops inside the part at byte {p}"));
        };
        if d.len() < p + 12 + len || crc32fast::hash(body) != be32(d, p + 8 + len) {
            return damaged(format!("the checksum of the part at byte {p} is wrong"));
        }
        match &body[..4] {
            b"IHDR" => want = png_size(&body[4..]),
            b"IDAT" if whole && !data.done => {
                if data.feed(&body[4..], MOST_OUT).is_err() {
                    if data.out > MOST_OUT {
                        whole = false;
                    } else {
                        return damaged("the checksums are right, but the picture does not unpack");
                    }
                }
            }
            b"IEND" => break,
            _ => {}
        }
        p += 12 + len;
    }
    if !whole {
        return cannot_tell("every checksum matches, but the picture is too large to unpack here");
    }
    match want {
        None => damaged("its size and colours make no sense"),
        Some(n) if data.done && data.out == n => {
            complete("every checksum matches and the picture unpacks to its exact size")
        }
        Some(_) => damaged("the picture unpacks to the wrong size"),
    }
}

// ---------------------------------------------------------------- GIF

/// Count the pixels each picture unpacks to. GIF has no checksum.
fn gif(d: &[u8]) -> Option<Quality> {
    // Pass a chain of data blocks, keeping what is in them.
    let chain = |mut p: usize| {
        let mut data = Vec::new();
        loop {
            let n = *d.get(p)? as usize;
            data.extend_from_slice(d.get(p + 1..p + 1 + n)?);
            p += 1 + n;
            if n == 0 {
                return Some((p, data));
            }
        }
    };
    let palette = |flags: u8| {
        if flags & 0x80 != 0 {
            3 << ((flags & 7) + 1)
        } else {
            0
        }
    };
    let mut p = 13 + palette(*d.get(10)?);
    let mut pictures = 0;
    loop {
        match *d.get(p)? {
            0x3B if pictures == 0 => return Some(damaged("it holds no picture")),
            0x3B => {
                return Some(complete(format!(
                    "{pictures} picture(s) unpack to exactly the right size"
                )))
            }
            0x21 => p = chain(p + 2)?.0,
            0x2C => {
                let want = le16(d, p + 5) * le16(d, p + 7);
                p += 10 + palette(*d.get(p + 9)?);
                let bits = *d.get(p)? as u32;
                let (next, data) = chain(p + 1)?;
                p = next;
                if !(1..=11).contains(&bits) || pixels(&data, bits, want) != Some(want) {
                    return Some(damaged(format!(
                        "picture {} in it does not unpack to the right size",
                        pictures + 1
                    )));
                }
                pictures += 1;
            }
            _ => return Some(damaged(format!("the part at byte {p} is broken"))),
        }
    }
}

/// Pixels in LZW data, or None if a code makes no sense.
fn pixels(d: &[u8], bits: u32, most: usize) -> Option<usize> {
    let clear = 1usize << bits;
    // How many pixels each code stands for.
    let mut len = vec![1usize; clear + 2];
    let (mut width, mut last, mut total) = (bits + 1, None::<usize>, 0);
    let (mut acc, mut have) = (0u32, 0);
    for b in d {
        acc |= (*b as u32) << have;
        have += 8;
        while have >= width {
            let code = (acc & ((1 << width) - 1)) as usize;
            acc >>= width;
            have -= width;
            if code == clear {
                len.truncate(clear + 2);
                width = bits + 1;
                last = None;
                continue;
            }
            if code == clear + 1 {
                return Some(total);
            }
            if let Some(l) = last {
                if len.len() < 4096 {
                    len.push(len[l] + 1);
                    if len.len() == 1 << width && width < 12 {
                        width += 1;
                    }
                }
            }
            total += *len.get(code)?;
            if total > most {
                return None;
            }
            last = Some(code);
        }
    }
    // Some programs leave out the end code.
    (total == most).then_some(total)
}

// ---------------------------------------------------------------- ZIP

pub(crate) struct Entry {
    pub off: usize,
    pub packed: usize,
    pub size: u64,
    pub crc: u32,
    pub method: usize,
    pub locked: bool,
    pub name: Vec<u8>,
}

impl Entry {
    pub fn unpacker(&self) -> Option<Unpacker> {
        match self.method {
            _ if self.locked => None,
            0 => Some(Unpacker::stored()),
            8 => Some(Unpacker::deflate()),
            _ => None,
        }
    }
    /// Whether `u`, fed all the packed bytes, gave the right contents.
    pub fn right(&self, u: &Unpacker) -> bool {
        (u.done || self.method == 0) && u.out == self.size && u.crc() == self.crc
    }
    /// Check the header before the contents; returns its length.
    pub fn header(&self, h: &[u8]) -> Option<usize> {
        let name = le16(h, 26);
        (h.len() >= 30
            && h.starts_with(b"PK\x03\x04")
            && le16(h, 8) == self.method
            && name == self.name.len())
        .then(|| 30 + name + le16(h, 28))
    }
    fn shown(&self) -> String {
        String::from_utf8_lossy(&self.name)
            .chars()
            .filter(|c| !c.is_control())
            .take(80)
            .collect()
    }
}

/// Read the list of contents, which must fill `d` exactly. Sorted by place.
pub(crate) fn zip_list(d: &[u8], count: usize) -> Option<Vec<Entry>> {
    let mut out = Vec::new();
    let mut p = 0;
    for _ in 0..count {
        let e = d.get(p..p + 46)?;
        if !e.starts_with(b"PK\x01\x02") {
            return None;
        }
        let n = le16(e, 28);
        out.push(Entry {
            off: le32(e, 42) as usize,
            packed: le32(e, 20) as usize,
            size: le32(e, 24) as u64,
            crc: le32(e, 16),
            method: le16(e, 10),
            locked: le16(e, 8) & 1 != 0,
            name: d.get(p + 46..p + 46 + n)?.to_vec(),
        });
        p += 46 + n + le16(e, 30) + le16(e, 32);
    }
    out.sort_by_key(|e| e.off);
    (p == d.len() && count > 0).then_some(out)
}

pub(crate) struct ZipLook {
    pub quality: Quality,
    /// The longest run of bytes that no checksum covers.
    pub gap: usize,
}

pub(crate) fn zip(d: &[u8]) -> ZipLook {
    let look = |quality, gap| ZipLook { quality, gap };
    // The end record, followed by a comment of the length it gives.
    let from = d.len().saturating_sub(65557);
    let Some(end) = memmem::rfind_iter(&d[from..], b"PK\x05\x06")
        .map(|i| from + i)
        .find(|i| i + 22 <= d.len() && i + 22 + le16(d, i + 20) == d.len())
    else {
        return look(damaged("its end record is missing"), 0);
    };
    let (size, off) = (le32(d, end + 12) as usize, le32(d, end + 16) as usize);
    if off == 0xFFFF_FFFF {
        return look(cannot_tell("very large archives are not checked"), 0);
    }
    let list = d.get(off..end).filter(|l| l.len() == size);
    let Some(list) = list.and_then(|l| zip_list(l, le16(d, end + 10))) else {
        return look(damaged("its list of contents is broken"), 0);
    };
    let (mut last, mut gap, mut out, mut skipped) = (0, 0, 0u64, 0);
    for e in &list {
        let wrong = |why: &str| look(damaged(format!("“{}” inside it {why}", e.shown())), 0);
        let head = d.get(e.off..off).and_then(|h| Some((h, e.header(h)?)));
        let Some((h, start)) = head else {
            return wrong("is not where the list says");
        };
        if h.get(30..30 + e.name.len()) != Some(&e.name[..]) {
            return wrong("has another name than in the list");
        }
        if e.off < last {
            return wrong("overlaps the one before it");
        }
        let Some(data) = h.get(start..).and_then(|r| r.get(..e.packed)) else {
            return wrong("is cut short");
        };
        gap = gap.max(e.off - last).max(start - 30 - e.name.len());
        last = e.off + start + e.packed;
        let Some(mut u) = e.unpacker().filter(|_| out + e.size <= MOST_OUT) else {
            skipped += 1;
            continue;
        };
        let used = u.feed(data, e.size);
        out += u.out;
        if used != Ok(data.len()) || !e.right(&u) {
            return wrong("does not match its checksum");
        }
    }
    gap = gap.max(off.saturating_sub(last));
    let n = list.len();
    look(
        if skipped > 0 {
            cannot_tell(format!(
                "{} of {n} files inside match their checksums; the rest are locked, or packed in a way not read here",
                n - skipped
            ))
        } else {
            complete(format!("all {n} files inside match their checksums"))
        },
        gap,
    )
}

// ---------------------------------------------------------------- PDF

fn number(d: &[u8]) -> Option<(usize, usize)> {
    let skip = d.iter().take_while(|c| c.is_ascii_whitespace()).count();
    let n = d[skip..].iter().take_while(|c| c.is_ascii_digit()).count();
    let v = std::str::from_utf8(&d[skip..skip + n]).ok()?.parse().ok()?;
    Some((v, skip + n))
}

/// Whether object `id` starts at `at`.
fn is_object(d: &[u8], at: usize, id: Option<usize>) -> bool {
    let Some(d) = d.get(at..d.len().min(at.saturating_add(40))) else {
        return false;
    };
    let Some((n, a)) = number(d) else {
        return false;
    };
    let Some((_, b)) = number(&d[a..]) else {
        return false;
    };
    let rest = d[a + b..].trim_ascii_start();
    rest.starts_with(b"obj") && id.is_none_or(|id| id == n)
}

fn pdf(d: &[u8]) -> Quality {
    let Some(s) = memmem::rfind(d, b"startxref") else {
        return damaged("the pointer to its index is missing");
    };
    let Some((at, _)) = number(&d[s + 9..]) else {
        return damaged("the pointer to its index is broken");
    };
    let mut objects = 0;
    if d.get(at..).is_some_and(|x| x.starts_with(b"xref")) {
        // Sections of "first count", then 20 bytes for each object.
        let mut p = at + 4;
        while let Some((first, a)) = number(&d[p..]) {
            let Some((count, b)) = number(&d[p + a..]) else {
                return damaged("its index is broken");
            };
            p += a + b;
            p += d[p..]
                .iter()
                .take_while(|c| c.is_ascii_whitespace())
                .count();
            for i in 0..count {
                let Some(e) = d.get(p..p + 20) else {
                    return damaged("its index is cut short");
                };
                let Some((off, _)) = number(&e[..10]) else {
                    return damaged("its index is broken");
                };
                if e[17] == b'n' {
                    if !is_object(d, off, Some(first.saturating_add(i))) {
                        return damaged(format!(
                            "object {} is not where the index says",
                            first.saturating_add(i)
                        ));
                    }
                    objects += 1;
                }
                p += 20;
            }
        }
    } else if !is_object(d, at, None) {
        return damaged("its index is not where the file says");
    }
    if memmem::find(d, b"/Encrypt").is_some() {
        return cannot_tell(
            "its index is right, but it is locked, so its contents were not checked",
        );
    }
    // Text and pictures are packed streams with checksums of their own.
    let (mut p, mut good, mut other, mut out) = (0, 0, 0, 0u64);
    while let Some(i) = memmem::find(&d[p..], b"stream") {
        let at = p + i;
        p = at + 6;
        let skip = match d.get(p..p + 2) {
            Some(b"\r\n") => 2,
            Some([b'\n', _]) => 1,
            _ => continue,
        };
        if !d[..at].trim_ascii_end().ends_with(b">>") {
            continue;
        }
        let from = at.saturating_sub(4096);
        let dict = &d[from..at];
        let dict = &dict[memmem::rfind(dict, b" obj").unwrap_or(0)..];
        let start = p + skip;
        let Some(len) = memmem::find(&d[start..], b"endstream") else {
            return damaged(format!("the stream at byte {at} has no end"));
        };
        let body = &d[start..start + len];
        p = start + len + 9;
        let has = |n: &[u8]| memmem::find(dict, n).is_some();
        let alone = memmem::find_iter(dict, b"Decode").count()
            - memmem::find_iter(dict, b"DecodeParms").count()
            == 1;
        if has(b"/FlateDecode") && (alone || has(b"[/FlateDecode") || has(b"[ /FlateDecode")) {
            let mut u = Unpacker::zlib();
            if out > MOST_OUT {
                other += 1;
                continue;
            }
            let r = u.feed(body, MOST_OUT);
            out += u.out;
            if u.out > MOST_OUT {
                other += 1;
            } else if r.is_err() || !u.done {
                return damaged(format!(
                    "the stream at byte {at} does not match its checksum"
                ));
            } else {
                good += 1;
            }
        } else if has(b"/DCTDecode") && alone {
            match jpeg::check(body).quality.verdict {
                Verdict::Damaged => {
                    return damaged(format!("the picture at byte {at} does not decode"))
                }
                Verdict::Complete => good += 1,
                Verdict::CannotTell => other += 1,
            }
        } else {
            other += 1;
        }
    }
    if other + good == 0 {
        cannot_tell("its index is right, but nothing in it has a checksum")
    } else if other > 0 {
        cannot_tell(format!(
            "its index is right and {good} streams check out, but {other} have nothing to check them by"
        ))
    } else if objects > 0 {
        complete(format!(
            "all {objects} objects are where the index says and all {good} streams unpack"
        ))
    } else {
        complete(format!(
            "its index is where the file says and all {good} streams unpack"
        ))
    }
}

// ---------------------------------------------------------------- 7-Zip, Ogg

fn seven(d: &[u8]) -> Quality {
    let at = |o| le32(d, o) as u64 | (le32(d, o + 4) as u64) << 32;
    let range = (at(12).checked_add(32)).and_then(|s| Some((s, s.checked_add(at(20))?)));
    let list = range.and_then(|(s, e)| d.get(usize::try_from(s).ok()?..usize::try_from(e).ok()?));
    match list {
        Some(l) if crc32fast::hash(l) == le32(d, 28) => cannot_tell(
            "the list at its end matches its checksum, but the packed contents were not checked",
        ),
        _ => damaged("the list at its end does not match its checksum"),
    }
}

fn ogg(d: &[u8]) -> Quality {
    let mut table = [0u32; 256];
    for (i, t) in table.iter_mut().enumerate() {
        *t = (0..8).fold((i as u32) << 24, |c, _| {
            (c << 1) ^ if c >> 31 != 0 { 0x04C1_1DB7 } else { 0 }
        });
    }
    let (mut p, mut pages) = (0, 0);
    while p < d.len() {
        let page = (|| {
            let h = d.get(p..p + 27).filter(|h| h.starts_with(b"OggS"))?;
            let n = h[26] as usize;
            let body: usize = d.get(p + 27..p + 27 + n)?.iter().map(|b| *b as usize).sum();
            d.get(p..p + 27 + n + body)
        })();
        let Some(page) = page else {
            return damaged(format!("the page at byte {p} is cut short"));
        };
        let crc = page.iter().enumerate().fold(0u32, |c, (i, b)| {
            let b = if (22..26).contains(&i) { 0 } else { *b };
            (c << 8) ^ table[((c >> 24) as u8 ^ b) as usize]
        });
        if crc != le32(page, 22) {
            return damaged(format!("the checksum of the page at byte {p} is wrong"));
        }
        p += page.len();
        pages += 1;
    }
    complete(format!("all {pages} pages match their checksums"))
}

// ---------------------------------------------------------------- MP4 and MOV

/// Boxes of `d` as kind and contents; None if they do not fill it.
fn boxes(d: &[u8]) -> Option<Vec<(&[u8], &[u8])>> {
    let mut out = Vec::new();
    let mut p = 0;
    // QuickTime may end a list with four zero bytes.
    while p + 8 <= d.len() {
        let n = be32(d, p) as usize;
        if n < 8 {
            return None;
        }
        out.push((&d[p + 4..p + 8], d.get(p + 8..p.checked_add(n)?)?));
        p += n;
    }
    Some(out)
}

fn inside<'a>(d: &'a [u8], path: &[&[u8]]) -> Option<&'a [u8]> {
    path.iter().try_fold(d, |d, kind| {
        boxes(d)?.into_iter().find(|b| b.0 == *kind).map(|b| b.1)
    })
}

/// Follow the index: every sample must lie inside the file's data, and every
/// frame of H.264 or H.265 video must be made of parts that add up.
fn movie(src: &dyn BlockSource, off: u64, len: u64) -> Quality {
    let mut p = 0;
    let (mut index, mut data) = (None, Vec::new());
    while p < len && data.len() < 100 {
        let Ok(h) = src.read_full(off + p, 8) else {
            break;
        };
        let mut n = be32(&h, 0) as u64;
        if n == 1 {
            n = src
                .read_full(off + p + 8, 8)
                .map_or(0, |b| (be32(&b, 0) as u64) << 32 | be32(&b, 4) as u64);
        }
        if n < 8 || n > len - p {
            return damaged(format!("the part at byte {p} runs past the end"));
        }
        match &h[4..8] {
            b"moov" if n <= 64 << 20 => index = src.read_full(off + p + 8, n as usize - 8).ok(),
            b"mdat" => data.push((p, p + n)),
            b"moof" | b"meta" if index.is_none() => {
                return cannot_tell("its parts are in order, but this kind has no checksums")
            }
            _ => {}
        }
        p += n;
    }
    let Some(index) = index else {
        return damaged("its index is missing");
    };
    let Some(tracks) = boxes(&index) else {
        return damaged("its index is broken");
    };
    let (mut frames, mut read, mut samples) = (0u64, 0u64, 0u64);
    for (_, track) in tracks.iter().filter(|b| b.0 == b"trak") {
        let Some(table) = inside(track, &[b"mdia", b"minf", b"stbl"]).and_then(boxes) else {
            return damaged("its index is broken");
        };
        let get = |k: &[u8]| table.iter().find(|b| b.0 == k).map_or(&[][..], |b| b.1);
        let (sizes, runs) = (get(b"stsz"), get(b"stsc"));
        let wide = get(b"stco").is_empty();
        let chunks = if wide { get(b"co64") } else { get(b"stco") };
        // The kind of video, and how many bytes give the length of a part.
        let kind = get(b"stsd");
        let unit = [(&b"avcC"[..], 4), (b"hvcC", 21)]
            .iter()
            .find_map(|(n, o)| Some((kind.get(memmem::find(kind, n)? + 4 + o)? & 3) as usize + 1))
            .filter(|_| {
                [&b"avc1"[..], b"avc3", b"hvc1", b"hev1"].contains(&kind.get(12..16).unwrap_or(&[]))
            });
        let (same, count) = (be32(sizes, 4) as u64, be32(sizes, 8) as u64);
        let places = be32(chunks, 4) as u64 * if wide { 8 } else { 4 };
        if same == 0 && count * 4 + 12 > sizes.len() as u64 || places > chunks.len() as u64 {
            return damaged("its index is broken");
        }
        // Raw sound may be listed as millions of samples of one size.
        if same != 0 {
            continue;
        }
        let mut sample = 0;
        let mut run = 0;
        for c in 0..be32(chunks, 4) as usize {
            while run + 1 < be32(runs, 4) as usize
                && be32(runs, 8 + (run + 1) * 12) as usize <= c + 1
            {
                run += 1;
            }
            let mut at = if wide {
                (be32(chunks, 8 + c * 8) as u64) << 32 | be32(chunks, 12 + c * 8) as u64
            } else {
                be32(chunks, 8 + c * 4) as u64
            };
            for _ in 0..be32(runs, 12 + run * 12) {
                if sample == count {
                    break;
                }
                let n = be32(sizes, 12 + sample as usize * 4) as u64;
                sample += 1;
                samples += 1;
                let end = at.saturating_add(n);
                if !data.iter().any(|d| at >= d.0 + 8 && end <= d.1) {
                    return damaged("its index points outside the file's data");
                }
                if let Some(unit) = unit.filter(|_| read < MOST && n < 64 << 20) {
                    read += n;
                    let Ok(b) = src.read_full(off + at, n as usize) else {
                        return damaged("part of it could not be read from the drive");
                    };
                    let mut q = 0;
                    while q < b.len() {
                        let part = b.get(q..q + unit).map_or(usize::MAX, |s| {
                            s.iter().fold(0, |v, b| v << 8 | *b as usize)
                        });
                        q = q.saturating_add(unit).saturating_add(part);
                    }
                    if q != b.len() {
                        return damaged(format!(
                            "video frame {} is broken, near byte {at}",
                            frames + 1
                        ));
                    }
                    frames += 1;
                }
                at = end;
            }
        }
        if sample < count {
            return damaged("its index is broken");
        }
    }
    cannot_tell(if frames > 0 {
        format!("its index is whole and all {frames} video frames start and end where it says, but this kind has no checksums")
    } else {
        format!("its index is whole and all {samples} samples lie in the file, but this kind has no checksums")
    })
}
