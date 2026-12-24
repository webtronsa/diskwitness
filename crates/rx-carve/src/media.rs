//! Sound, video and pictures that the older modules do not cover.

use crate::kind::{Kind, Reader, GB, MB};
use crate::more::{be16, be32, get, le16, le32, le64};
use crate::Carver;
use rx_media::BlockSource;

pub(crate) fn all() -> Vec<Box<dyn Carver>> {
    let kinds = [
        // Sound
        Kind {
            name: "FLAC",
            ext: "flac",
            max: 4 * GB,
            skip: 0,
            heads: &[b"fLaC\0\0\0\x22", b"fLaC\x80\0\0\x22"],
            find: |s, o| flac(s, o).map(|f| f.end),
            kind: None,
        },
        Kind {
            name: "AAC sound",
            ext: "aac",
            max: 2 * GB,
            skip: 0,
            heads: &[b"\xFF\xF1", b"\xFF\xF9"],
            find: aac,
            kind: None,
        },
        Kind {
            name: "AMR voice recordings",
            ext: "amr",
            max: GB,
            skip: 0,
            heads: &[b"#!AMR\n", b"#!AMR-WB\n"],
            find: amr,
            kind: Some(|s, o, _| (get(s, o, 6)?[5] == b'-').then_some("awb")),
        },
        Kind {
            name: "MIDI music",
            ext: "mid",
            max: 64 * MB,
            skip: 0,
            heads: &[b"MThd\0\0\0\x06"],
            find: midi,
            kind: None,
        },
        Kind {
            name: "AIFF sound",
            ext: "aif",
            max: 4 * GB,
            skip: 0,
            heads: &[b"FORM"],
            find: |s, o| {
                let h = get(s, o, 16)?;
                (matches!(&h[8..12], b"AIFF" | b"AIFC")
                    && h[12..16].iter().all(|c| c.is_ascii_graphic() || *c == b' '))
                .then(|| 8 + be32(&h, 4))
            },
            kind: None,
        },
        Kind {
            name: "Monkey's Audio (APE)",
            ext: "ape",
            max: 4 * GB,
            skip: 0,
            heads: &[b"MAC "],
            find: ape,
            kind: None,
        },
        Kind {
            name: "WavPack sound",
            ext: "wv",
            max: 4 * GB,
            skip: 0,
            heads: &[b"wvpk"],
            find: wavpack,
            kind: None,
        },
        Kind {
            name: "Apple Core Audio (CAF)",
            ext: "caf",
            max: 64 * GB,
            skip: 0,
            heads: &[b"caff\0\x01"],
            find: caf,
            kind: None,
        },
        Kind {
            name: "Long recordings (RF64 WAV)",
            ext: "wav",
            max: 1 << 40,
            skip: 0,
            heads: &[
                b"RF64\xFF\xFF\xFF\xFFWAVEds64",
                b"BW64\xFF\xFF\xFF\xFFWAVEds64",
            ],
            find: |s, o| le64(&get(s, o, 28)?, 20).checked_add(8).filter(|n| *n > 80),
            kind: None,
        },
        // Video
        Kind {
            name: "Flash video",
            ext: "flv",
            max: 64 * GB,
            skip: 0,
            heads: &[b"FLV\x01"],
            find: flv,
            kind: None,
        },
        Kind {
            name: "MPEG transport stream (TS)",
            ext: "ts",
            max: 256 * GB,
            skip: 0,
            heads: &[b"\x47\x40\0", b"\x47\x40\x11"],
            find: |s, o| packets(s, o, 188, 0),
            kind: None,
        },
        Kind {
            name: "AVCHD and Blu-ray video (M2TS/MTS)",
            ext: "m2ts",
            max: 256 * GB,
            skip: 4,
            heads: &[b"\x47\x40\0", b"\x47\x40\x11"],
            find: |s, o| packets(s, o, 192, 4),
            kind: None,
        },
        Kind {
            name: "MPEG and DVD video (MPG/VOB)",
            ext: "mpg",
            max: 64 * GB,
            skip: 0,
            heads: &[b"\0\0\x01\xBA"],
            find: mpeg,
            kind: Some(|s, o, _| {
                // Only discs have these navigation packets.
                let b = s.read_vec(o, 4096).ok()?;
                memchr::memmem::find(&b, b"\0\0\x01\xBF\x03\xD4").map(|_| "vob")
            }),
        },
        Kind {
            name: "RealMedia",
            ext: "rm",
            max: 16 * GB,
            skip: 0,
            heads: &[b".RMF\0\0\0"],
            find: real,
            kind: None,
        },
        Kind {
            name: "Broadcast video (MXF)",
            ext: "mxf",
            max: 1 << 40,
            skip: 0,
            heads: &[b"\x06\x0E\x2B\x34\x02\x05\x01\x01\x0D\x01\x02\x01\x01\x02"],
            find: mxf,
            kind: None,
        },
        // Pictures
        Kind {
            name: "JPEG2000 pictures (JP2/J2K)",
            ext: "jp2",
            max: 4 * GB,
            skip: 0,
            heads: &[b"\0\0\0\x0CjP  \r\n\x87\n", b"\xFF\x4F\xFF\x51"],
            find: |s, o| {
                if get(s, o, 1)?[0] == 0 {
                    boxes(
                        s,
                        o,
                        &[
                            b"jP  ", b"ftyp", b"jp2h", b"jp2c", b"jp2i", b"uuid", b"xml ", b"uinf",
                            b"rreq",
                        ],
                        b"jp2c",
                    )
                } else {
                    codestream(&mut Reader::new(s, o), 0)
                }
            },
            kind: Some(|s, o, _| (get(s, o, 1)?[0] != 0).then_some("j2k")),
        },
        Kind {
            name: "JPEG-XL pictures",
            ext: "jxl",
            max: GB,
            skip: 0,
            heads: &[b"\0\0\0\x0CJXL \r\n\x87\n"],
            find: |s, o| {
                boxes(
                    s,
                    o,
                    &[
                        b"JXL ", b"ftyp", b"jxll", b"jxli", b"jxlc", b"jxlp", b"Exif", b"xml ",
                        b"jumb", b"brob", b"jbrd", b"jhgm",
                    ],
                    b"jxl",
                )
            },
            kind: None,
        },
        Kind {
            name: "PostScript and EPS",
            ext: "ps",
            max: GB,
            skip: 0,
            heads: &[b"%!PS-Adobe-", b"\xC5\xD0\xD3\xC6"],
            find: postscript,
            kind: Some(|s, o, _| {
                let b = s.read_vec(o, 32).ok()?;
                let first = b.split(|c| matches!(c, b'\r' | b'\n')).next()?;
                (b[0] == 0xC5 || memchr::memmem::find(first, b"EPSF").is_some()).then_some("eps")
            }),
        },
    ];
    kinds
        .into_iter()
        .map(|k| Box::new(k) as Box<dyn Carver>)
        .collect()
}

// ---------------------------------------------------------------- FLAC

/// How a FLAC file ends.
pub(crate) struct Flac {
    pub end: u64,
    /// Every frame matched its checksum, up to the last sample.
    pub whole: bool,
    pub frames: u64,
}

/// Bits of a slice, highest first.
struct Bits<'a> {
    b: &'a [u8],
    p: usize,
}
impl Bits<'_> {
    fn take(&mut self, n: usize) -> Option<u64> {
        let mut v = 0;
        for _ in 0..n {
            let c = *self.b.get(self.p >> 3)?;
            v = v << 1 | (c >> (7 - (self.p & 7)) & 1) as u64;
            self.p += 1;
        }
        Some(v)
    }
    fn pass(&mut self, n: usize) -> Option<()> {
        self.p = self.p.checked_add(n)?;
        (self.p <= self.b.len() * 8).then_some(())
    }
    /// Zeros up to the next one, which is passed too.
    fn zeros(&mut self) -> Option<usize> {
        let mut n = 0;
        loop {
            let left = 8 - (self.p & 7);
            let c = *self.b.get(self.p >> 3)? << (8 - left);
            let z = c.leading_zeros() as usize;
            if z < left {
                self.p += z + 1;
                return Some(n + z);
            }
            self.p += left;
            n += left;
        }
    }
}

fn crc16(b: &[u8]) -> u16 {
    static TABLE: [u16; 256] = {
        let mut t = [0u16; 256];
        let mut i = 0;
        while i < 256 {
            let mut c = (i as u16) << 8;
            let mut k = 0;
            while k < 8 {
                c = if c & 0x8000 != 0 {
                    c << 1 ^ 0x8005
                } else {
                    c << 1
                };
                k += 1;
            }
            t[i] = c;
            i += 1;
        }
        t
    };
    b.iter()
        .fold(0, |c, x| c << 8 ^ TABLE[(c >> 8) as usize ^ *x as usize])
}

fn crc8(b: &[u8]) -> u8 {
    b.iter().fold(0, |c, x| {
        (0..8).fold(
            c ^ x,
            |c, _| if c & 0x80 != 0 { c << 1 ^ 7 } else { c << 1 },
        )
    })
}

/// Length in bytes and in samples of the frame at the start of `b`. The
/// packed sound is passed over, not decoded, and the checksums are verified.
fn flac_frame(b: &[u8], channels: u64, bits: u64) -> Option<(usize, u64)> {
    if b.len() < 16 || b[0] != 0xFF || b[1] & 0xFE != 0xF8 || b[3] & 1 != 0 {
        return None;
    }
    let mut p = 4 + match b[4].leading_ones() {
        0 => 1,
        n @ 2..=7 => n as usize,
        _ => return None,
    };
    let samples = match b[2] >> 4 {
        1 => 192,
        n @ 2..=5 => 576 << (n - 2),
        6 => {
            p += 1;
            b[p - 1] as u64 + 1
        }
        7 => {
            p += 2;
            be16(b, p - 2) + 1
        }
        n @ 8.. => 256 << (n - 8),
        _ => return None,
    };
    p += match b[2] & 15 {
        12 => 1,
        13 | 14 => 2,
        15 => return None,
        _ => 0,
    };
    if crc8(b.get(..p)?) != *b.get(p)? {
        return None;
    }
    p += 1;
    let layout = (b[3] >> 4) as u64;
    let count = match layout {
        0..=7 => layout + 1,
        8..=10 => 2,
        _ => return None,
    };
    if count != channels {
        return None;
    }
    let bits = match b[3] >> 1 & 7 {
        0 => bits,
        1 => 8,
        2 => 12,
        4 => 16,
        5 => 20,
        6 => 24,
        7 => 32,
        _ => return None,
    };
    let mut r = Bits { b, p: p * 8 };
    for c in 0..count {
        // The difference of two channels needs one bit more.
        let side = matches!((layout, c), (8 | 10, 1) | (9, 0)) as u64;
        let mut width = bits + side;
        if r.take(1)? != 0 {
            return None;
        }
        let kind = r.take(6)?;
        if r.take(1)? == 1 {
            width = width.checked_sub(r.zeros()? as u64 + 1)?;
        }
        let order = match kind {
            0 => {
                r.pass(width as usize)?;
                continue;
            }
            1 => {
                r.pass((width * samples) as usize)?;
                continue;
            }
            8..=12 => kind - 8,
            32.. => kind - 31,
            _ => return None,
        };
        r.pass((width * order) as usize)?;
        if kind >= 32 {
            let precision = r.take(4)? + 1;
            if precision == 16 {
                return None;
            }
            r.pass(5 + (precision * order) as usize)?;
        }
        let size = match r.take(2)? {
            0 => 4,
            1 => 5,
            _ => return None,
        };
        let parts = 1u64 << r.take(4)?;
        if samples % parts != 0 || samples / parts < order {
            return None;
        }
        for i in 0..parts {
            let n = samples / parts - if i == 0 { order } else { 0 };
            let k = r.take(size)? as usize;
            if k == (1 << size) - 1 {
                let raw = r.take(5)? as usize;
                r.pass(raw * n as usize)?;
            } else {
                for _ in 0..n {
                    r.zeros()?;
                    r.pass(k)?;
                }
            }
        }
    }
    let end = r.p.div_ceil(8);
    let sum = b.get(end..end + 2)?;
    (crc16(&b[..end]) as u64 == be16(sum, 0)).then_some((end + 2, samples))
}

pub(crate) fn flac(src: &dyn BlockSource, off: u64) -> Option<Flac> {
    let mut r = Reader::new(src, off);
    let info = r.full(8, 34)?.to_vec();
    let (least, most) = (be16(&info, 0), be16(&info, 2));
    let packed = be32(&info, 10) << 32 | be32(&info, 14);
    let (channels, bits) = ((packed >> 41 & 7) + 1, (packed >> 36 & 31) + 1);
    let total = packed & 0xF_FFFF_FFFF;
    if least < 16 || most < least || packed >> 44 == 0 || bits < 4 {
        return None;
    }
    // Titles, cover pictures and the like.
    let mut p = 4;
    loop {
        let h = r.full(p, 4)?;
        let (kind, n) = (h[0], be32(h, 0) & 0xFF_FFFF);
        if kind & 0x7F == 0x7F {
            return None;
        }
        p += 4 + n;
        if kind & 0x80 != 0 {
            break;
        }
    }
    let (mut frames, mut done) = (0, 0);
    // No frame takes more than its sound would unpacked, and a little.
    let largest = (most * channels * (bits + 1) / 8 + 1024) as usize;
    while total == 0 || done < total {
        let Some((n, samples)) = flac_frame(r.peek(p, largest), channels, bits) else {
            break;
        };
        p += n as u64;
        done += samples;
        frames += 1;
    }
    (frames > 0 || total == 0 && p > 42).then_some(Flac {
        end: p,
        whole: frames > 0 && (total == 0 || done == total),
        frames,
    })
}

// ---------------------------------------------------------------- other sound

fn aac(src: &dyn BlockSource, off: u64) -> Option<u64> {
    let mut r = Reader::new(src, off);
    let first = r.full(0, 4)?.to_vec();
    if first[2] >> 2 & 15 > 12 {
        return None;
    }
    let (mut p, mut frames) = (0, 0);
    while let Some(h) = r.full(p, 7) {
        let same = h[..3] == first[..3] && h[3] & 0xC0 == first[3] & 0xC0;
        let n = (h[3] as u64 & 3) << 11 | (h[4] as u64) << 3 | h[5] as u64 >> 5;
        if !same || n < 8 || p + n > r.left {
            break;
        }
        p += n;
        frames += 1;
    }
    // About a second of sound; its short header proves little by itself.
    (frames >= 40).then(|| r.after_tags(p))
}

fn amr(src: &dyn BlockSource, off: u64) -> Option<u64> {
    let mut r = Reader::new(src, off);
    let wide = r.full(0, 6)?[5] == b'-';
    let sizes: [u64; 16] = if wide {
        [17, 23, 32, 36, 40, 46, 50, 58, 60, 5, 0, 0, 0, 0, 0, 0]
    } else {
        [12, 13, 15, 17, 19, 20, 26, 31, 5, 0, 0, 0, 0, 0, 0, 0]
    };
    let start = if wide { 9 } else { 6 };
    let mut p = start;
    while let Some(&[h]) = r.full(p, 1).and_then(|b| b.first_chunk::<1>()) {
        let kind = (h >> 3 & 15) as usize;
        // Bits that are always clear, and one that says the sound is good.
        if h & 0x87 != 4 || sizes[kind] == 0 && kind < 14 || p + 1 + sizes[kind] > r.left {
            break;
        }
        p += 1 + sizes[kind];
    }
    (p > start + 64).then_some(p)
}

fn midi(src: &dyn BlockSource, off: u64) -> Option<u64> {
    let mut r = Reader::new(src, off);
    let h = r.full(0, 14)?;
    let (format, tracks) = (be16(h, 8), be16(h, 10));
    if format > 2 || tracks == 0 || tracks > 1024 {
        return None;
    }
    let mut p = 14;
    for _ in 0..tracks {
        let h = r.full(p, 8)?;
        if !h.starts_with(b"MTrk") {
            return None;
        }
        p += 8 + be32(h, 4);
    }
    Some(p)
}

fn ape(src: &dyn BlockSource, off: u64) -> Option<u64> {
    let mut r = Reader::new(src, off);
    let h = r.full(0, 52)?;
    // Older versions do not say how long their sound is.
    if !(3980..5000).contains(&le16(h, 4)) || !(52..512).contains(&le32(h, 8)) {
        return None;
    }
    let sum: u64 = [8, 12, 16, 20, 24, 32].map(|o| le32(h, o)).iter().sum();
    let end = sum + (le32(h, 28) << 32);
    (end < 4 * GB).then(|| r.after_tags(end))
}

fn wavpack(src: &dyn BlockSource, off: u64) -> Option<u64> {
    let mut r = Reader::new(src, off);
    let mut p = 0;
    let mut total = None;
    while let Some(h) = r.full(p, 32) {
        let (size, version) = (le32(h, 4), le16(h, 8));
        if !h.starts_with(b"wvpk")
            || !(0x402..=0x410).contains(&version)
            || !(24..=4 * MB).contains(&size)
        {
            break;
        }
        let (index, samples, flags) = (le32(h, 16), le32(h, 20), le32(h, 24));
        let all = *total.get_or_insert(le32(h, 12));
        p += 8 + size;
        // The last block of several channels closes the sound.
        if flags & 0x1000 != 0 && samples > 0 && all != 0xFFFF_FFFF && index + samples >= all {
            break;
        }
    }
    // What came with the original file may follow, in blocks without sound.
    while let Some(h) = r.full(p, 32) {
        if !h.starts_with(b"wvpk") || le32(h, 20) != 0 || le32(h, 4) > 4 * MB {
            break;
        }
        p += 8 + le32(h, 4);
    }
    (p > 32).then(|| r.after_tags(p))
}

fn caf(src: &dyn BlockSource, off: u64) -> Option<u64> {
    let mut r = Reader::new(src, off);
    let (mut p, mut sound) = (8, false);
    if !r.full(8, 4)?.starts_with(b"desc") {
        return None;
    }
    while let Some(h) = r.full(p, 12) {
        let known: &[&[u8]] = &[
            b"desc", b"data", b"pakt", b"kuki", b"chan", b"free", b"info", b"uuid", b"mark",
            b"regn", b"midi", b"strg", b"umid", b"peak", b"ovvw", b"edct", b"inst",
        ];
        if !known.contains(&&h[..4]) {
            break;
        }
        sound |= h.starts_with(b"data");
        let n = be32(h, 4) << 32 | be32(h, 8);
        p = p.checked_add(12)?.checked_add(n)?;
        if p > r.left {
            return None;
        }
    }
    sound.then_some(p)
}

// ---------------------------------------------------------------- video

fn flv(src: &dyn BlockSource, off: u64) -> Option<u64> {
    let mut r = Reader::new(src, off);
    let h = r.full(0, 13)?;
    if h[4] & 0xFA != 0 || be32(h, 5) != 9 || be32(h, 9) != 0 {
        return None;
    }
    let mut p = 13;
    while let Some(h) = r.full(p, 11) {
        let n = be32(h, 0) & 0xFF_FFFF;
        if !matches!(h[0] & 0x1F, 8 | 9 | 18) || h[8..11] != [0; 3] {
            break;
        }
        match r.full(p + 11 + n, 4) {
            Some(b) if be32(b, 0) == n + 11 => p += n + 15,
            _ => break,
        }
    }
    (p > 13).then_some(p)
}

/// Packets of one size, each with the same first byte at `skip`.
fn packets(src: &dyn BlockSource, off: u64, size: u64, skip: u64) -> Option<u64> {
    let mut r = Reader::new(src, off);
    let mut p = 0;
    while r.full(p + skip, 1) == Some(&[0x47]) && p + size <= r.left {
        p += size;
    }
    (p >= size * 20).then_some(p)
}

fn mpeg(src: &dyn BlockSource, off: u64) -> Option<u64> {
    let mut r = Reader::new(src, off);
    let (mut p, mut packs) = (0, 0);
    loop {
        let h = r.peek(p, 14).to_vec();
        if h.len() < 4 || h[..3] != [0, 0, 1] {
            break;
        }
        match h[3] {
            0xB9 => return (packs > 0).then_some(p + 4),
            0xBA if h.len() < 14 => break,
            0xBA if h[4] >> 6 == 1 => p += 14 + (h[13] & 7) as u64,
            0xBA if h[4] >> 4 == 2 => p += 12,
            0xBB..=0xFF if h.len() >= 6 && p + 6 + be16(&h, 4) <= r.left => p += 6 + be16(&h, 4),
            _ => break,
        }
        packs += 1;
    }
    // Discs and cameras leave the end mark out.
    (packs >= 20).then_some(p)
}

fn real(src: &dyn BlockSource, off: u64) -> Option<u64> {
    let mut r = Reader::new(src, off);
    let (mut p, mut sound) = (0, false);
    while let Some(h) = r.full(p, 8) {
        let known = matches!(
            &h[..4],
            b".RMF" | b"PROP" | b"MDPR" | b"CONT" | b"DATA" | b"INDX" | b"RMMD" | b"RMJE"
        );
        let n = be32(h, 4);
        if !known || n < 8 {
            break;
        }
        // A second start is another file.
        if h.starts_with(b".RMF") && p > 0 {
            break;
        }
        sound |= h.starts_with(b"DATA");
        p += n;
    }
    sound.then_some(p)
}

fn mxf(src: &dyn BlockSource, off: u64) -> Option<u64> {
    let mut r = Reader::new(src, off);
    let (mut p, mut items) = (0u64, 0);
    while let Some(h) = r.full(p, 25) {
        if !h.starts_with(b"\x06\x0E\x2B\x34") {
            break;
        }
        // Another header is another file.
        if p > 0 && h[4..14] == *b"\x02\x05\x01\x01\x0D\x01\x02\x01\x01\x02" {
            break;
        }
        let (head, n) = match h[16] {
            n @ 0..=0x7F => (17, n as u64),
            n @ 0x81..=0x88 => {
                let k = (n & 15) as usize;
                let v = h[17..17 + k].iter().fold(0u64, |a, c| a << 8 | *c as u64);
                (17 + k as u64, v)
            }
            _ => break,
        };
        p = p.checked_add(head)?.checked_add(n)?;
        if p > r.left {
            return None;
        }
        items += 1;
    }
    (items > 5).then_some(p)
}

// ---------------------------------------------------------------- pictures

/// A chain of boxes, each with its size and one of the names in `known`. One
/// must start with `main`, and may leave its size out.
fn boxes(src: &dyn BlockSource, off: u64, known: &[&[u8; 4]], main: &[u8]) -> Option<u64> {
    let mut r = Reader::new(src, off);
    let (mut p, mut picture) = (0u64, false);
    while let Some(h) = r.full(p, 8) {
        let name: [u8; 4] = h[4..8].try_into().unwrap();
        if !known.iter().any(|k| **k == name) || p > 0 && known[0] == &name {
            break;
        }
        picture |= name.starts_with(main);
        let n = match be32(h, 0) {
            0 if &name == b"jp2c" => return codestream(&mut r, p + 8),
            0 => return None,
            1 => {
                let b = r.full(p + 8, 8)?;
                be32(b, 0) << 32 | be32(b, 4)
            }
            n => n,
        };
        if n < 8 {
            return None;
        }
        p = p.checked_add(n).filter(|p| *p <= r.left)?;
    }
    picture.then_some(p)
}

/// The end of a JPEG 2000 picture that starts at `p`.
fn codestream(r: &mut Reader, mut p: u64) -> Option<u64> {
    if r.full(p, 2)? != b"\xFF\x4F" {
        return None;
    }
    p += 2;
    for _ in 0..1_000_000 {
        let h = r.peek(p, 12);
        if h.len() < 2 || h[0] != 0xFF {
            return None;
        }
        match h[1] {
            0xD9 => return Some(p + 2),
            // A tile says how long it is, or runs to the end mark.
            0x90 if h.len() == 12 && be32(h, 6) == 0 => {
                return r.search(p, b"\xFF\xD9", p + GB).map(|e| e + 2);
            }
            0x90 if h.len() == 12 => p += be32(h, 6),
            0x51..=0x64 if h.len() >= 4 => p += 2 + be16(h, 2),
            _ => return None,
        }
    }
    None
}

fn postscript(src: &dyn BlockSource, off: u64) -> Option<u64> {
    let mut r = Reader::new(src, off);
    let h = r.full(0, 30)?;
    if h[0] == 0xC5 {
        // The text, and a preview as WMF or TIFF.
        let part = |o| match le32(h, o + 4) {
            0 => 0,
            n => le32(h, o) + n,
        };
        let end = part(4).max(part(12)).max(part(20));
        return (le32(h, 4) >= 30).then_some(end);
    }
    // Pictures inside bring their own start and end marks, and the programs
    // at the start may speak of the end mark.
    let (mut p, mut depth, mut programs) = (0, 0u32, false);
    loop {
        p = r.search(p, b"%%", GB)?;
        if p > 0 && !matches!(r.peek(p - 1, 1), [b'\r' | b'\n']) {
            p += 2;
            continue;
        }
        let line = r.peek(p, 16);
        if line.starts_with(b"%%BeginProlog") {
            programs = true;
        } else if line.starts_with(b"%%EndProlog") || line.starts_with(b"%%Page:") {
            programs = false;
        } else if line.starts_with(b"%%BeginDocument") {
            depth += 1;
        } else if line.starts_with(b"%%EndDocument") {
            depth = depth.saturating_sub(1);
        } else if line.starts_with(b"%%EOF") && depth == 0 && !programs {
            let end = r.after_breaks(p + 5);
            // Printer files may close with this byte.
            return Some(end + (r.peek(end, 1) == [4]) as u64);
        }
        p += 2;
    }
}

#[cfg(test)]
mod tests {
    use crate::kind::tests::check;

    #[test]
    fn sound() {
        // One second of silence: constant frames of 4096 samples, one channel.
        let mut f = b"fLaC\x80\0\0\x22\x10\0\x10\0\0\0\0\0\0\0".to_vec();
        let total = 4096 * 3u64;
        f.extend((44100u64 << 44 | 15 << 36 | total).to_be_bytes());
        f.extend([0; 16]);
        for i in 0..3u8 {
            let mut b = vec![0xFF, 0xF8, 0xC9, 0x08, i];
            b.push(super::crc8(&b));
            b.extend([0, 0, 0]);
            b.extend(super::crc16(&b).to_be_bytes());
            f.extend(b);
        }
        check(&f, "flac");
        // Cut short, what is there is still found.
        let h = crate::scan_bytes(&f[..f.len() - 4], 512);
        assert_eq!((h.len(), h[0].len), (1, f.len() as u64 - 11));

        let mut a = b"#!AMR\n".to_vec();
        for i in 0..20 {
            a.push(0x3C);
            a.extend([i; 31]);
        }
        check(&a, "amr");
        let mut m = b"MThd\0\0\0\x06\0\x01\0\x02\0\x60".to_vec();
        for _ in 0..2 {
            m.extend(b"MTrk\0\0\0\x04\0\xFF\x2F\0");
        }
        check(&m, "mid");
        let mut a = b"FORM\0\0\x01\0AIFFCOMM".to_vec();
        a.resize(264, 3);
        check(&a, "aif");
        let mut c = b"caff\0\x01\0\0desc\0\0\0\0\0\0\0\x20".to_vec();
        c.extend([1; 32]);
        c.extend(b"data\0\0\0\0\0\0\0\x40");
        c.extend([9; 64]);
        check(&c, "caf");
        let mut a = vec![];
        for _ in 0..50 {
            a.extend([0xFF, 0xF1, 0x50, 0x80, 0x03, 0x1F, 0xFC]);
            a.extend([0x21; 17]);
        }
        check(&a, "aac");
    }

    #[test]
    fn video() {
        let mut f = b"FLV\x01\x05\0\0\0\x09\0\0\0\0".to_vec();
        for _ in 0..5 {
            f.extend(b"\x09\0\0\x20\0\0\0\0\0\0\0");
            f.extend([7; 32]);
            f.extend(43u32.to_be_bytes());
        }
        check(&f, "flv");
        let mut t = vec![];
        for i in 0..30u8 {
            t.extend([0x47, 0x40, 0, i]);
            t.extend([i; 184]);
        }
        check(&t, "ts");
        let mut t = vec![];
        for i in 0..30u8 {
            t.extend([0, 0, 0, i, 0x47, 0x40, 0, i]);
            t.extend([i; 184]);
        }
        check(&t, "m2ts");
        let mut m = b"\0\0\x01\xBA\x44\0\x04\0\x04\x01\x01\x89\xC3\xF8".to_vec();
        m.extend(b"\0\0\x01\xE0\0\x40");
        m.extend([5; 64]);
        m.extend(b"\0\0\x01\xB9");
        check(&m, "mpg");
        let mut m = b".RMF\0\0\0\x12\0\0\0\0\0\0\0\0\0\x03".to_vec();
        m.extend(b"DATA\0\0\0\x40");
        m.extend([2; 56]);
        check(&m, "rm");
    }

    #[test]
    fn pictures() {
        let mut j = b"\xFF\x4F\xFF\x51\0\x06abcd\xFF\x90\0\x0A\0\0\0\0\0\x20\0\x01".to_vec();
        j.extend(b"\xFF\x93");
        j.resize(10 + 32, 1);
        j.extend(b"\xFF\xD9");
        check(&j, "j2k");
        let mut p = b"\0\0\0\x0CjP  \r\n\x87\n\0\0\0\x14ftypjp2 \0\0\0\0jp2 \0\0\0\0jp2c".to_vec();
        p.extend(&j);
        check(&p, "jp2");
        let mut x =
            b"\0\0\0\x0CJXL \r\n\x87\n\0\0\0\x14ftypjxl \0\0\0\0jxl \0\0\0\x20jxlc".to_vec();
        x.extend([3; 24]);
        check(&x, "jxl");
        check(
            b"%!PS-Adobe-3.0 EPSF-3.0\n%%BeginDocument: a\n%%EOF\n%%EndDocument\nshowpage\n%%EOF\n",
            "eps",
        );
        check(b"%!PS-Adobe-3.0\r\nshowpage\r\n%%EOF\r\n", "ps");
    }
}
