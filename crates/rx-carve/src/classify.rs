//! What kind of data a block holds, judged from the block alone. Every
//! answer rests on a rule that can be stated in words, and is given with it.

use crate::unpack::Unpacker;
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// One byte repeated, usually zero.
    Blank,
    /// A JPEG, PNG, ZIP or PDF file begins here.
    Start,
    Text,
    Utf16,
    JpegData,
    Deflate,
    Video,
    /// As even as random numbers: encrypted, or compressed in some other way.
    Dense,
    Other,
}

impl std::fmt::Display for Kind {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(match self {
            Kind::Blank => "nothing (one byte repeated)",
            Kind::Start => "the start of a file",
            Kind::Text => "text",
            Kind::Utf16 => "text (UTF-16)",
            Kind::JpegData => "JPEG picture data",
            Kind::Deflate => "compressed data (deflate, as in ZIP, PNG and PDF)",
            Kind::Video => "video",
            Kind::Dense => "encrypted or compressed data",
            Kind::Other => "other data",
        })
    }
}

/// Judge a block, best of 4 KB or more. Also returns the reason.
pub fn classify(b: &[u8]) -> (Kind, String) {
    let Some(&first) = b.first() else {
        return (Kind::Blank, "it is empty".into());
    };
    if b.iter().all(|x| *x == first) {
        return (Kind::Blank, format!("every byte is {first:02X}"));
    }
    for (mark, name) in [
        (&b"\xFF\xD8\xFF"[..], "JPEG"),
        (b"\x89PNG\r\n\x1a\n", "PNG"),
        (b"PK\x03\x04", "ZIP"),
        (b"%PDF-", "PDF"),
    ] {
        if b.starts_with(mark) {
            return (Kind::Start, format!("it begins as a {name} file does"));
        }
    }
    // The end of a file is often followed by zeros; judge what is before.
    let used = b.len() - b.iter().rev().take_while(|x| **x == 0).count();
    let even = b.len() / 2 * 2;
    if let Some(r) = utf16(&b[..used.next_multiple_of(2).min(even)]) {
        return (Kind::Utf16, r);
    }
    let b = &b[..used];
    if let Some(r) = text(b) {
        return (Kind::Text, r);
    }
    if let Some(r) = transport(b) {
        return (Kind::Video, r);
    }
    let bits = entropy(b);
    if bits < 5.0 {
        return (
            Kind::Other,
            format!("bytes are uneven ({bits:.1} bits each)"),
        );
    }
    if let Some(r) = jpeg_data(b) {
        return (Kind::JpegData, r);
    }
    if let Some(r) = start_codes(b) {
        return (Kind::Video, r);
    }
    // A block of n random bytes has a little less than 8 bits in each.
    // Compressed data with long tables or few symbols has a little less still.
    let dense = bits > (7.9 - 220.0 / b.len() as f64).min(7.5);
    // Packed text made of few symbols can be this uneven.
    if bits > 6.0 {
        if let Some(at) = deflate_block(b) {
            return (
                Kind::Deflate,
                format!(
                    "a deflate block with whole code tables starts at byte {}",
                    at / 8
                ),
            );
        }
    }
    if dense && b.len() >= 512 {
        return (
            Kind::Dense,
            format!("bytes are nearly as even as random numbers ({bits:.2} bits each)"),
        );
    }
    (
        Kind::Other,
        format!("no rule fits ({bits:.1} bits in each byte)"),
    )
}

/// Judges blocks that follow each other. Only the start of a deflate block can
/// be known by itself, so what comes after one is unpacked to see it go on.
#[derive(Default)]
pub struct Follower {
    /// The unpacking, how many bits it is out of step, and the last byte.
    going: Option<(Unpacker, usize, u8)>,
}

impl Follower {
    pub fn judge(&mut self, b: &[u8]) -> (Kind, String) {
        let (kind, why) = classify(b);
        if !matches!(kind, Kind::Dense | Kind::Other | Kind::Deflate) {
            self.going = None;
            return (kind, why);
        }
        if self.unpack(b) {
            return (
                Kind::Deflate,
                "it goes on with the deflate data before it".into(),
            );
        }
        if let Some(at) = (kind == Kind::Deflate).then(|| deflate_block(b)).flatten() {
            self.going = Some((Unpacker::deflate(), at % 8, b[at / 8]));
            self.unpack(&b[at / 8 + 1..]);
        }
        (kind, why)
    }

    /// Whether `b` unpacks as what comes next. Afterwards the unpacking is
    /// kept only if it is not at its end.
    fn unpack(&mut self, b: &[u8]) -> bool {
        let Some((mut u, step, mut last)) = self.going.take() else {
            return false;
        };
        let mut even = Vec::with_capacity(b.len());
        for x in b {
            even.push(((last as u16 | (*x as u16) << 8) >> step) as u8);
            last = *x;
        }
        // If it ends early in the block, the block is mostly something else.
        let good = match u.feed(&even, u64::MAX) {
            Ok(used) => !u.done || used * 2 >= b.len(),
            Err(_) => false,
        };
        if good && !u.done {
            self.going = Some((u, step, last));
        }
        good
    }
}

/// Bits of information in each byte, from how often each value occurs.
fn entropy(b: &[u8]) -> f64 {
    let mut n = [0u32; 256];
    for x in b {
        n[*x as usize] += 1;
    }
    let all = b.len() as f64;
    n.iter()
        .filter(|c| **c > 0)
        .map(|c| *c as f64 / all)
        .map(|p| -p * p.log2())
        .sum()
}

fn text(b: &[u8]) -> Option<String> {
    // A letter of several bytes may be cut at either end.
    let skip = b
        .iter()
        .take(3)
        .take_while(|x| (0x80..0xC0).contains(*x))
        .count();
    let b = &b[skip..];
    let good = match std::str::from_utf8(b) {
        Ok(_) => b.len(),
        Err(e) if e.error_len().is_none() => e.valid_up_to(),
        Err(_) => return None,
    };
    let odd = b[..good]
        .iter()
        .filter(|x| **x < 32 && !matches!(**x, 9 | 10 | 12 | 13 | 27))
        .count();
    (good >= 4 && odd == 0).then(|| "every byte belongs to a readable letter".into())
}

fn utf16(b: &[u8]) -> Option<String> {
    if b.len() < 8 {
        return None;
    }
    for (name, low) in [("little", 0), ("big", 1)] {
        let units = b
            .chunks(2)
            .map(|p| if low == 0 { [p[0], p[1]] } else { [p[1], p[0]] });
        let (mut plain, mut all) = (0, 0);
        let mut bad = false;
        for [lo, hi] in units {
            all += 1;
            bad |= hi == 0 && lo < 32 && !matches!(lo, 9 | 10 | 13);
            plain += (hi == 0 && lo >= 9) as usize;
        }
        if !bad && plain * 10 >= all * 7 {
            return Some(format!(
                "{plain} of {all} pairs of bytes are plain letters ({name} end first)"
            ));
        }
    }
    None
}

/// MPEG transport stream: a sync byte every 188 bytes (192 in some cameras).
fn transport(b: &[u8]) -> Option<String> {
    for size in [188, 192] {
        for at in 0..size.min(b.len()) {
            let mut marks = b[at..].iter().step_by(size);
            let n = marks.len();
            if n >= 5 && marks.all(|x| *x == 0x47) {
                return Some(format!("a sync byte every {size} bytes, {n} in a row"));
            }
        }
    }
    None
}

/// Whether bytes FF are only followed by what JPEG allows inside a picture.
fn jpeg_data(b: &[u8]) -> Option<String> {
    let (mut n, mut p) = (0, 0);
    while let Some(i) = memchr::memchr(0xFF, &b[p..]) {
        match b.get(p + i + 1) {
            Some(0x00) => n += 1,
            Some(0xD0..=0xD7) | None => {}
            Some(0xD9) => break,
            _ => return None,
        }
        p = (p + i + 2).min(b.len());
    }
    (n >= 3 && n * 1500 >= b.len())
        .then(|| format!("{n} bytes FF, each followed by the 00 that JPEG puts after it"))
}

/// H.264, H.265 and MPEG-2 video mark each part with 00 00 01.
fn start_codes(b: &[u8]) -> Option<String> {
    let n = memchr::memmem::find_iter(b, b"\0\0\x01")
        .filter(|i| b.get(i + 3).is_some_and(|x| *x != 0))
        .count();
    (n >= 3).then(|| format!("{n} video start codes (00 00 01)"))
}

/// Read `n` bits at `*p`, lowest first.
fn bits(b: &[u8], p: &mut usize, n: usize) -> Option<usize> {
    let at = *p / 8;
    let v = *b.get(at)? as usize
        | (*b.get(at + 1).unwrap_or(&0) as usize) << 8
        | (*b.get(at + 2).unwrap_or(&0) as usize) << 16;
    *p += n;
    (*p <= b.len() * 8).then_some(v >> (*p - n - at * 8) & ((1 << n) - 1))
}

/// Find a deflate block with its own code tables. Such tables must use up
/// exactly all the codes there are, which hardly ever happens by chance.
/// Returns its place in bits.
fn deflate_block(b: &[u8]) -> Option<usize> {
    (0..b.len() * 8).find(|at| tables(b, *at).is_some())
}

fn tables(b: &[u8], mut p: usize) -> Option<()> {
    const ORDER: [usize; 19] = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];
    let head = bits(b, &mut p, 13)?;
    let (kind, codes, places, n) = (
        head >> 1 & 3,
        (head >> 3 & 31) + 257,
        (head >> 8 & 31) + 1,
        bits(b, &mut p, 4)? + 4,
    );
    if kind != 2 || codes > 286 || places > 30 {
        return None;
    }
    let mut short = [0usize; 19];
    for o in &ORDER[..n] {
        short[*o] = bits(b, &mut p, 3)?;
    }
    // Share of all possible codes that these lengths use.
    let share =
        |l: &[usize]| -> usize { l.iter().filter(|x| **x > 0).map(|x| 1 << (15 - x)).sum() };
    if share(&short) != 1 << 15 {
        return None;
    }
    let mut lens = Vec::with_capacity(codes + places);
    while lens.len() < codes + places {
        // Codes come highest bit first.
        let (mut code, mut first, mut len) = (0, 0, 0);
        let sym = loop {
            len += 1;
            if len > 7 {
                return None;
            }
            code = code << 1 | bits(b, &mut p, 1)?;
            first <<= 1;
            let here = short.iter().filter(|x| **x == len).count();
            if code < first + here {
                break short
                    .iter()
                    .enumerate()
                    .filter(|x| *x.1 == len)
                    .nth(code - first)?
                    .0;
            }
            first += here;
        };
        let (value, times) = match sym {
            16 => (*lens.last()?, 3 + bits(b, &mut p, 2)?),
            17 => (0, 3 + bits(b, &mut p, 3)?),
            18 => (0, 11 + bits(b, &mut p, 7)?),
            n => (n, 1),
        };
        lens.extend(std::iter::repeat_n(value, times));
    }
    let (literal, place) = lens.split_at(codes);
    let used = place.iter().filter(|x| **x > 0).count();
    (lens.len() == codes + places
        && literal[256] > 0
        && share(literal) == 1 << 15
        && (used <= 1 || share(place) == 1 << 15))
        .then_some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind(b: &[u8]) -> Kind {
        classify(b).0
    }

    #[test]
    fn tells_kinds_apart() {
        let words: String = (0..4000).map(|i| format!("line {}\n", i * i)).collect();
        let wide: Vec<u8> = words.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let packed = miniz_oxide::deflate::compress_to_vec(words.as_bytes(), 6);
        let mut x = 1u32;
        let noise: Vec<u8> = (0..4096)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                (x >> 8) as u8
            })
            .collect();
        assert_eq!(kind(&[0; 4096]), Kind::Blank);
        assert_eq!(kind(&words.as_bytes()[..4096]), Kind::Text);
        assert_eq!(kind(&wide[..4096]), Kind::Utf16);
        assert_eq!(kind(&packed[..4096]), Kind::Deflate);
        assert_eq!(kind(&noise), Kind::Dense);
        let mut f = Follower::default();
        for b in packed.chunks(4096) {
            assert_eq!(f.judge(b).0, Kind::Deflate);
        }
        assert_eq!(f.judge(&noise).0, Kind::Dense);
    }
}
