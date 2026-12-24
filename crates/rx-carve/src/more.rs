//! More carvers: camera and layered pictures, older Office files, mail,
//! sound, video and archives. Like the others, each finds the exact length
//! from the format's own structure.

use crate::{Carver, Parse};
use memchr::memmem;
use rx_media::BlockSource;

const MB: u64 = 1 << 20;

pub fn all() -> Vec<Box<dyn Carver>> {
    vec![
        Box::new(Tiff),
        Box::new(Raf),
        Box::new(Psd),
        Box::new(Ole),
        Box::new(Rtf),
        Box::new(Pst),
        Box::new(Rar),
        Box::new(Mp3),
        Box::new(Ogg),
        Box::new(Matroska),
        Box::new(Asf),
        Box::new(Cards),
        Box::new(Evtx),
        Box::new(Hive),
        Box::new(VmDisk),
    ]
}

/// Bytes at `off`, only if all of them are there.
pub(crate) fn get(src: &dyn BlockSource, off: u64, len: usize) -> Option<Vec<u8>> {
    src.read_vec(off, len).ok().filter(|b| b.len() == len)
}
pub(crate) fn le16(b: &[u8], o: usize) -> u64 {
    b.get(o..o + 2)
        .map_or(0, |s| u16::from_le_bytes(s.try_into().unwrap()) as u64)
}
pub(crate) fn le32(b: &[u8], o: usize) -> u64 {
    b.get(o..o + 4)
        .map_or(0, |s| u32::from_le_bytes(s.try_into().unwrap()) as u64)
}
pub(crate) fn le64(b: &[u8], o: usize) -> u64 {
    b.get(o..o + 8)
        .map_or(0, |s| u64::from_le_bytes(s.try_into().unwrap()))
}
pub(crate) fn be32(b: &[u8], o: usize) -> u64 {
    (le32(b, o) as u32).swap_bytes() as u64
}
pub(crate) fn be16(b: &[u8], o: usize) -> u64 {
    (le16(b, o) as u16).swap_bytes() as u64
}
fn within(src: &dyn BlockSource, off: u64, len: u64, max: u64) -> Option<u64> {
    (len > 0 && len <= max && off.checked_add(len)? <= src.size()).then_some(len)
}

macro_rules! carver {
    ($t:ident, $name:literal, $ext:literal, $max:expr, [$($h:expr),+]) => {
        pub struct $t;
        impl $t {
            const MAX: u64 = $max;
        }
        impl Carver for $t {
            fn name(&self) -> &'static str {
                $name
            }
            fn ext(&self) -> &'static str {
                $ext
            }
            fn headers(&self) -> &'static [&'static [u8]] {
                &[$($h),+]
            }
            fn max_len(&self) -> u64 {
                Self::MAX
            }
            fn length(&self, src: &dyn BlockSource, off: u64) -> Option<u64> {
                let len = Self::find(src, off)?;
                within(src, off, len, Self::MAX)
            }
            fn ext_of(&self, src: &dyn BlockSource, off: u64, len: u64) -> &'static str {
                Self::kind(src, off, len).unwrap_or($ext)
            }
        }
    };
}

// ---------------------------------------------------------------- TIFF and camera RAW
carver!(
    Tiff,
    "TIFF and camera RAW (CR2/NEF/ARW/DNG/ORF/RW2/PEF/SRW/3FR/IIQ)",
    "tif",
    1024 * MB,
    [b"II*\0", b"MM\0*", b"IIU\0", b"IIRO", b"IIRS"]
);

struct TiffInfo {
    end: u64,
    picture: bool,
    make: String,
    dng: bool,
    /// The unprocessed values of a camera's sensor.
    sensor: bool,
}

impl Tiff {
    fn walk(src: &dyn BlockSource, off: u64) -> Option<TiffInfo> {
        let h = get(src, off, 8)?;
        let big = h[0] == b'M';
        let n16 = |b: &[u8], o| if big { be16(b, o) } else { le16(b, o) };
        let n32 = |b: &[u8], o| if big { be32(b, o) } else { le32(b, o) };
        let mut info = TiffInfo {
            end: 8,
            picture: false,
            make: String::new(),
            dng: false,
            sensor: false,
        };
        let mut todo = vec![n32(&h, 4)];
        let mut seen = std::collections::HashSet::new();
        while let Some(at) = todo.pop() {
            if at < 8 || !seen.insert(at) || seen.len() > 200 {
                continue;
            }
            let count = n16(&get(src, off + at, 2)?, 0);
            if count == 0 || count > 1000 {
                return None;
            }
            let dir = get(src, off + at + 2, count as usize * 12 + 4)?;
            info.end = info.end.max(at + 6 + count * 12);
            todo.push(n32(&dir, count as usize * 12));
            // Values of a tag, up to a sane number of them.
            let (mut starts, mut sizes, mut jpeg) = (vec![], vec![], (0, 0));
            for e in dir.as_chunks::<12>().0.iter().take(count as usize) {
                let (tag, kind, n) = (n16(e, 0), n16(e, 2), n32(e, 4));
                let unit = match kind {
                    1 | 2 | 6 | 7 => 1,
                    3 | 8 => 2,
                    4 | 9 | 11 | 13 => 4,
                    5 | 10 | 12 => 8,
                    _ => continue,
                };
                let size = n * unit;
                let inline = size <= 4;
                if !inline {
                    let end = n32(e, 8) + size;
                    // Some cameras leave one entry pointing nowhere.
                    if off + end > src.size() || end > Self::MAX {
                        continue;
                    }
                    info.end = info.end.max(end);
                }
                let values = || -> Vec<u64> {
                    if !matches!(kind, 3 | 4 | 13) || n > 1 << 20 {
                        return vec![];
                    }
                    let b = if inline {
                        e[8..].to_vec()
                    } else {
                        get(src, off + n32(e, 8), size as usize).unwrap_or_default()
                    };
                    (0..n as usize)
                        .map(|i| {
                            if kind == 3 {
                                n16(&b, i * 2)
                            } else {
                                n32(&b, i * 4)
                            }
                        })
                        .collect()
                };
                match tag {
                    0x111 | 0x144 => starts = values(),
                    0x117 | 0x145 => sizes = values(),
                    0x201 => jpeg.0 = values().first().copied().unwrap_or(0),
                    0x202 => jpeg.1 = values().first().copied().unwrap_or(0),
                    0x14A | 0x8769 | 0x8825 => todo.extend(values()),
                    0x10F if !inline && n < 200 => {
                        let b = get(src, off + n32(e, 8), n as usize)?;
                        info.make = String::from_utf8_lossy(&b).to_uppercase();
                    }
                    0x106 => info.sensor |= values().first() == Some(&32803),
                    0xC612 => info.dng = true,
                    _ => {}
                }
            }
            for (s, n) in starts.iter().zip(&sizes) {
                info.end = info.end.max(s + n);
                info.picture |= *s >= 8 && *n > 0;
            }
            if jpeg.0 >= 8 && jpeg.1 > 0 {
                info.end = info.end.max(jpeg.0 + jpeg.1);
            }
        }
        Some(info)
    }

    fn find(src: &dyn BlockSource, off: u64) -> Option<u64> {
        // Without a picture it is only the details stored inside a photo.
        Self::walk(src, off).filter(|i| i.picture).map(|i| i.end)
    }

    fn kind(src: &dyn BlockSource, off: u64, _: u64) -> Option<&'static str> {
        let h = get(src, off, 12)?;
        let i = Self::walk(src, off)?;
        Some(match &h[2..4] {
            b"U\0" if i.make.starts_with("LEICA") => "rwl",
            b"U\0" => "rw2",
            b"RO" | b"RS" => "orf",
            _ if &h[8..10] == b"CR" => "cr2",
            _ if i.dng => "dng",
            _ if i.make.starts_with("NIKON") => "nef",
            _ if i.make.starts_with("SONY") => "arw",
            _ if i.make.starts_with("PENTAX") => "pef",
            _ if i.make.starts_with("OLYMPUS") => "orf",
            // These makers' pictures are often plain TIFF as well.
            _ if !i.sensor => return None,
            _ if i.make.starts_with("SAMSUNG") => "srw",
            _ if i.make.starts_with("HASSELBLAD") => "3fr",
            _ if i.make.starts_with("LEICA") => "rwl",
            _ if i.make.starts_with("PHASE ONE") || i.make.starts_with("LEAF") => "iiq",
            _ if i.make.starts_with("KODAK") || i.make.starts_with("EASTMAN KODAK") => "dcr",
            _ if i.make.starts_with("SEIKO EPSON") => "erf",
            _ if i.make.starts_with("MAMIYA") => "mef",
            _ => "tif",
        })
    }
}

carver!(Raf, "Fujifilm RAW", "raf", 1024 * MB, [b"FUJIFILMCCD-RAW "]);
impl Raf {
    fn find(src: &dyn BlockSource, off: u64) -> Option<u64> {
        let h = get(src, off, 108)?;
        let end = |o| be32(&h, o) + be32(&h, o + 4);
        // Photo preview, details and sensor data.
        (be32(&h, 84) >= 108 && be32(&h, 100) > be32(&h, 84))
            .then(|| end(84).max(end(92)).max(end(100)))
    }
    fn kind(_: &dyn BlockSource, _: u64, _: u64) -> Option<&'static str> {
        None
    }
}

carver!(
    Psd,
    "Photoshop (PSD/PSB)",
    "psd",
    4096 * MB,
    [b"8BPS\0\x01", b"8BPS\0\x02"]
);
impl Psd {
    fn find(src: &dyn BlockSource, off: u64) -> Option<u64> {
        let h = get(src, off, 26)?;
        let large = h[5] == 2;
        let (channels, rows, columns) = (be16(&h, 12), be32(&h, 14), be32(&h, 18));
        let depth = be16(&h, 22);
        if !(1..=56).contains(&channels)
            || !matches!(depth, 1 | 8 | 16 | 32)
            || !(1..=300_000).contains(&rows)
            || !(1..=300_000).contains(&columns)
        {
            return None;
        }
        let mut p = 26;
        for part in 0..3 {
            if part == 2 && large {
                let b = get(src, off + p, 8)?;
                p = p.checked_add(8 + (be32(&b, 0) << 32 | be32(&b, 4)))?;
            } else {
                p += 4 + be32(&get(src, off + p, 4)?, 0);
            }
            if p > Self::MAX {
                return None;
            }
        }
        let packing = be16(&get(src, off + p, 2)?, 0);
        p += 2;
        match packing {
            0 => Some(p + channels * rows * (columns * depth).div_ceil(8)),
            1 => {
                let unit = if large { 4 } else { 2 };
                let b = get(src, off + p, (channels * rows * unit) as usize)?;
                let sum: u64 = (0..(channels * rows) as usize)
                    .map(|i| {
                        if large {
                            be32(&b, i * 4)
                        } else {
                            be16(&b, i * 2)
                        }
                    })
                    .sum();
                Some(p + b.len() as u64 + sum)
            }
            _ => None,
        }
    }
    fn kind(src: &dyn BlockSource, off: u64, _: u64) -> Option<&'static str> {
        (get(src, off, 6)?[5] == 2).then_some("psb")
    }
}

// ---------------------------------------------------------------- older Office, Outlook messages, installers
carver!(
    Ole,
    "Office 97-2003 (DOC/XLS/PPT/PUB/MPP), MSG, MSI",
    "ole",
    2048 * MB,
    [b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1"]
);
impl Ole {
    /// Sector size and the table that chains sectors.
    fn table(src: &dyn BlockSource, off: u64) -> Option<(u64, Vec<u8>)> {
        let h = get(src, off, 512)?;
        let shift = le16(&h, 30);
        if le16(&h, 28) != 0xFFFE || !matches!(shift, 9 | 12) {
            return None;
        }
        let sector = 1u64 << shift;
        let count = le32(&h, 44);
        if count == 0 || count * sector > 64 * MB {
            return None;
        }
        let mut list: Vec<u64> = (0..109).map(|i| le32(&h, 76 + i * 4)).collect();
        let (mut next, mut left) = (le32(&h, 68), le32(&h, 72).min(1 << 16));
        while next < 0xFFFF_FFFA && left > 0 {
            let b = get(src, off + (next + 1) * sector, sector as usize)?;
            let n = sector as usize / 4 - 1;
            list.extend((0..n).map(|i| le32(&b, i * 4)));
            next = le32(&b, n * 4);
            left -= 1;
        }
        let mut out = Vec::new();
        for s in list.into_iter().take(count as usize) {
            if s >= 0xFFFF_FFFA {
                return None;
            }
            out.extend(get(src, off + (s + 1) * sector, sector as usize)?);
        }
        Some((sector, out))
    }
    fn find(src: &dyn BlockSource, off: u64) -> Option<u64> {
        let (sector, t) = Self::table(src, off)?;
        let last = t.as_chunks::<4>().0.iter().rposition(|e| *e != [0xFF; 4])? as u64;
        let len = (last + 2) * sector;
        // The last sector may be cut short in the file, and at the end of
        // the drive with it.
        Some(len.min(src.size() - off))
    }
    fn kind(src: &dyn BlockSource, off: u64, _: u64) -> Option<&'static str> {
        let (sector, t) = Self::table(src, off)?;
        let mut s = le32(&get(src, off, 512)?, 48);
        let (mut names, mut project) = (Vec::new(), false);
        for _ in 0..64 {
            if s >= 0xFFFF_FFFA {
                break;
            }
            let b = get(src, off + (s + 1) * sector, sector as usize)?;
            for e in b.as_chunks::<128>().0 {
                let n = (le16(e, 64) as usize).min(64) / 2;
                let u: Vec<u16> = (0..n.saturating_sub(1))
                    .map(|i| le16(e, i * 2) as u16)
                    .collect();
                // The kind of the whole file is kept with its first entry.
                if names.is_empty() && e[80..84] == [0x84, 0x10, 0x0C, 0] {
                    return Some("msi");
                }
                project |= names.is_empty() && e[80..84] == [0x3A, 0x8F, 0xB7, 0x74];
                names.push(String::from_utf16_lossy(&u));
            }
            s = le32(&t, s as usize * 4);
        }
        let has = |n: &str| names.iter().any(|x| x.eq_ignore_ascii_case(n));
        Some(if has("WordDocument") {
            "doc"
        } else if has("Workbook") || has("Book") {
            "xls"
        } else if has("PowerPoint Document") {
            "ppt"
        } else if names.iter().any(|n| n.starts_with("__properties_version")) {
            "msg"
        } else if has("VisioDocument") {
            "vsd"
        } else if has("Quill") {
            "pub"
        } else if project {
            "mpp"
        } else {
            "ole"
        })
    }
}

pub struct Rtf;
impl Carver for Rtf {
    fn name(&self) -> &'static str {
        "Rich text (RTF)"
    }
    fn ext(&self) -> &'static str {
        "rtf"
    }
    fn headers(&self) -> &'static [&'static [u8]] {
        &[b"{\\rtf1"]
    }
    fn max_len(&self) -> u64 {
        256 * MB
    }
    fn parse(&self, b: &[u8], eof: bool) -> Parse {
        let (mut open, mut i) = (0u32, 0);
        while let Some(&c) = b.get(i) {
            match c {
                b'{' => open += 1,
                b'}' => {
                    open -= 1;
                    if open == 0 {
                        // Most programs end with a line break.
                        let mut end = i + 1;
                        while matches!(b.get(end), Some(b'\r' | b'\n')) {
                            end += 1;
                        }
                        if b.get(end) == Some(&0) && b.get(end + 1) != Some(&0) {
                            end += 1;
                        }
                        return Parse::Len(end as u64);
                    }
                }
                b'\\' => i += 1,
                0 => return Parse::Invalid,
                _ => {}
            }
            i += 1;
        }
        if eof {
            Parse::Invalid
        } else {
            Parse::NeedMore
        }
    }
}

carver!(
    Pst,
    "Outlook mailbox (PST/OST)",
    "pst",
    100 * 1024 * MB,
    [b"!BDN"]
);
impl Pst {
    fn find(src: &dyn BlockSource, off: u64) -> Option<u64> {
        let h = get(src, off, 512)?;
        if !matches!(&h[8..10], b"SM" | b"SO") {
            return None;
        }
        let len = match le16(&h, 10) {
            14 | 15 => le32(&h, 0xA8),
            23.. => le64(&h, 0xB8),
            _ => return None,
        };
        (len >= 1024).then_some(len)
    }
    fn kind(src: &dyn BlockSource, off: u64, _: u64) -> Option<&'static str> {
        (&get(src, off, 10)?[8..] == b"SO").then_some("ost")
    }
}

// ---------------------------------------------------------------- RAR
carver!(
    Rar,
    "RAR",
    "rar",
    64 * 1024 * MB,
    [b"Rar!\x1A\x07\x00", b"Rar!\x1A\x07\x01\x00"]
);
impl Rar {
    fn find(src: &dyn BlockSource, off: u64) -> Option<u64> {
        if get(src, off, 7)?[6] == 0 {
            Self::version4(src, off)
        } else {
            Self::version5(src, off)
        }
    }
    /// Versions 1.5 to 4.
    fn version4(src: &dyn BlockSource, off: u64) -> Option<u64> {
        let mut p = 7;
        for _ in 0..1_000_000 {
            let b = src.read_vec(off + p, 40).ok()?;
            let (kind, flags, head) = (*b.get(2)?, le16(&b, 3), le16(&b, 5));
            if !(0x72..=0x7B).contains(&kind) || head < 7 {
                // Without an end block, stop after the last good one.
                return (p > 20).then_some(p);
            }
            let mut n = head;
            if flags & 0x8000 != 0 {
                n += le32(&b, 7);
                if matches!(kind, 0x74 | 0x7A) && flags & 0x100 != 0 {
                    n += le32(&b, 32) << 32;
                }
            }
            p = p.checked_add(n)?;
            if kind == 0x7B {
                return Some(p);
            }
            if off.checked_add(p)? > src.size() {
                return None;
            }
        }
        None
    }
    /// Seven bits to a byte, lowest first.
    fn number(b: &[u8], o: &mut usize) -> Option<u64> {
        let mut v = 0u64;
        for i in 0..9 {
            let c = *b.get(*o)?;
            *o += 1;
            v |= ((c & 0x7F) as u64) << (i * 7);
            if c & 0x80 == 0 {
                return Some(v);
            }
        }
        None
    }
    /// Version 5 and later.
    fn version5(src: &dyn BlockSource, off: u64) -> Option<u64> {
        let mut p = 8;
        for _ in 0..1_000_000 {
            let b = src.read_vec(off + p, 64).ok()?;
            let mut o = 4;
            let size = Self::number(&b, &mut o)?;
            let start = o;
            let kind = Self::number(&b, &mut o)?;
            let flags = Self::number(&b, &mut o)?;
            if size == 0 || size > 2 * MB || !(1..=5).contains(&kind) {
                return None;
            }
            if flags & 1 != 0 {
                Self::number(&b, &mut o)?;
            }
            let data = if flags & 2 != 0 {
                Self::number(&b, &mut o)?
            } else {
                0
            };
            let head = get(src, off + p, start + size as usize)?;
            if crc32fast::hash(&head[4..]) as u64 != le32(&head, 0) {
                return None;
            }
            p = p.checked_add(head.len() as u64)?.checked_add(data)?;
            if kind == 5 {
                return Some(p);
            }
        }
        None
    }
    fn kind(_: &dyn BlockSource, _: u64, _: u64) -> Option<&'static str> {
        None
    }
}

// ---------------------------------------------------------------- MP3
carver!(
    Mp3,
    "MP3",
    "mp3",
    2048 * MB,
    [
        b"ID3\x02",
        b"ID3\x03",
        b"ID3\x04",
        b"\xFF\xFB",
        b"\xFF\xFA",
        b"\xFF\xF3",
        b"\xFF\xF2"
    ]
);
impl Mp3 {
    /// Length of the sound frame with this header, and what must stay the
    /// same from frame to frame.
    fn frame(h: &[u8]) -> Option<(u64, u32)> {
        let h = be32(h, 0) as u32;
        let (version, layer) = (h >> 19 & 3, h >> 17 & 3);
        let (rate, sampling) = ((h >> 12 & 15) as usize, (h >> 10 & 3) as usize);
        if h >> 21 != 0x7FF
            || version == 1
            || layer != 1
            || !(1..15).contains(&rate)
            || sampling == 3
        {
            return None;
        }
        const V1: [u64; 15] = [
            0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
        ];
        const V2: [u64; 15] = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];
        let hz = [44100, 48000, 32000][sampling];
        let pad = (h >> 9 & 1) as u64;
        let len = if version == 3 {
            144_000 * V1[rate] / hz
        } else {
            72_000 * V2[rate] / (hz >> if version == 2 { 1 } else { 2 })
        };
        Some((len + pad, h & 0xFFFE_0C00))
    }

    fn find(src: &dyn BlockSource, off: u64) -> Option<u64> {
        let mut p = 0;
        let h = get(src, off, 10)?;
        let tagged = h.starts_with(b"ID3");
        if tagged {
            let n = h[6..10]
                .iter()
                .fold(0u64, |a, &c| a << 7 | (c & 0x7F) as u64);
            p = 10 + n + if h[5] & 0x10 != 0 { 10 } else { 0 };
            // Blanks may follow the title and artist.
            let b = src.read_vec(off + p, 8192).ok()?;
            p += b.iter().position(|&c| c != 0)? as u64;
        }
        const WINDOW: usize = 256 << 10;
        let (mut at, mut b) = (p, src.read_vec(off + p, WINDOW).ok()?);
        let (mut frames, mut same) = (0u32, None);
        loop {
            if (p - at) as usize + 4 > b.len() {
                (at, b) = (p, src.read_vec(off + p, WINDOW).ok()?);
            }
            let Some((len, keep)) = b
                .get((p - at) as usize..)
                .and_then(|h| (h.len() >= 4).then(|| Self::frame(h)).flatten())
            else {
                break;
            };
            if *same.get_or_insert(keep) != keep || off + p + len > src.size() {
                break;
            }
            p += len;
            frames += 1;
        }
        // Two bytes prove little, so without a title ask for a second of sound.
        if frames < if tagged { 3 } else { 40 } {
            return None;
        }
        let end = src.read_vec(off + p, 160).unwrap_or_default();
        let mut extra = 0;
        if end.starts_with(b"APETAGEX") {
            extra = 32 + le32(&end, 12);
        }
        let last = src.read_vec(off + p + extra, 3).unwrap_or_default();
        Some(p + extra + if last == b"TAG" { 128 } else { 0 })
    }
    fn kind(_: &dyn BlockSource, _: u64, _: u64) -> Option<&'static str> {
        None
    }
}

// ---------------------------------------------------------------- OGG
carver!(Ogg, "Ogg (OGG/OPUS/OGV)", "ogg", 8192 * MB, [b"OggS\0\x02"]);
impl Ogg {
    fn find(src: &dyn BlockSource, off: u64) -> Option<u64> {
        let (mut p, mut open) = (0, std::collections::HashSet::new());
        let mut pages = 0;
        loop {
            let b = src.read_vec(off + p, 27 + 255).ok()?;
            if b.len() < 27 || !b.starts_with(b"OggS\0") {
                break;
            }
            let n = b[26] as usize;
            let body: u64 = b.get(27..27 + n)?.iter().map(|&c| c as u64).sum();
            let stream = le32(&b, 14);
            if b[5] & 2 != 0 {
                // A new stream after all others ended is another file.
                if pages > 0 && open.is_empty() {
                    break;
                }
                open.insert(stream);
            } else if !open.contains(&stream) {
                break;
            }
            p += 27 + n as u64 + body;
            pages += 1;
            if off + p > src.size() {
                return None;
            }
            if b[5] & 4 != 0 {
                open.remove(&stream);
                if open.is_empty() {
                    break;
                }
            }
        }
        (pages > 2).then_some(p)
    }
    fn kind(src: &dyn BlockSource, off: u64, _: u64) -> Option<&'static str> {
        let b = src.read_vec(off, 512).ok()?;
        let has = |w: &[u8]| memmem::find(&b, w).is_some();
        Some(if has(b"theora") {
            "ogv"
        } else if has(b"OpusHead") {
            "opus"
        } else {
            "ogg"
        })
    }
}

// ---------------------------------------------------------------- MKV / WebM
carver!(
    Matroska,
    "Matroska (MKV/WEBM)",
    "mkv",
    256 * 1024 * MB,
    [b"\x1A\x45\xDF\xA3"]
);
impl Matroska {
    /// A size field: its own length and its value.
    fn size(b: &[u8]) -> Option<(u64, u64)> {
        let n = b.first()?.leading_zeros() as usize + 1;
        if n > 8 || b.len() < n {
            return None;
        }
        let v = b[1..n]
            .iter()
            .fold((b[0] as u64) & ((1 << (8 - n)) - 1), |a, &c| {
                a << 8 | c as u64
            });
        // All ones: written live, length unknown.
        (v != (1u64 << (7 * n)) - 1).then_some((n as u64, v))
    }
    fn find(src: &dyn BlockSource, off: u64) -> Option<u64> {
        let b = src.read_full(off, 16).ok()?;
        let (n, v) = Self::size(&b[4..])?;
        let mut p = 4 + n + v;
        if v > 4096 {
            return None;
        }
        // Filler may come before the body.
        for _ in 0..4 {
            let b = src.read_full(off + p, 16).ok()?;
            if b.starts_with(&[0x18, 0x53, 0x80, 0x67]) {
                let (n, v) = Self::size(&b[4..])?;
                return p.checked_add(4 + n + v);
            }
            if b.first() != Some(&0xEC) {
                return None;
            }
            let (n, v) = Self::size(&b[1..])?;
            p = p.checked_add(1 + n + v)?;
        }
        None
    }
    fn kind(src: &dyn BlockSource, off: u64, _: u64) -> Option<&'static str> {
        let b = src.read_vec(off, 64).ok()?;
        memmem::find(&b, b"webm").map(|_| "webm")
    }
}

// ---------------------------------------------------------------- Windows Media
carver!(
    Asf,
    "Windows Media (WMV/WMA)",
    "wmv",
    64 * 1024 * MB,
    [b"\x30\x26\xB2\x75\x8E\x66\xCF\x11\xA6\xD9\x00\xAA\x00\x62\xCE\x6C"]
);
impl Asf {
    fn head(src: &dyn BlockSource, off: u64) -> Option<Vec<u8>> {
        let n = le64(&get(src, off, 24)?, 16);
        (30..MB).contains(&n).then(|| get(src, off, n as usize))?
    }
    fn find(src: &dyn BlockSource, off: u64) -> Option<u64> {
        let h = Self::head(src, off)?;
        let about = b"\xA1\xDC\xAB\x8C\x47\xA9\xCF\x11\x8E\xE4\x00\xC0\x0C\x20\x53\x65";
        let len = le64(&h, memmem::find(&h, about)? + 40);
        (len > h.len() as u64).then_some(len)
    }
    fn kind(src: &dyn BlockSource, off: u64, _: u64) -> Option<&'static str> {
        let video = b"\xC0\xEF\x19\xBC\x4D\x5B\xCF\x11\xA8\xFD\x00\x80\x5F\x5C\x44\x2B";
        memmem::find(&Self::head(src, off)?, video)
            .is_none()
            .then_some("wma")
    }
}

// ---------------------------------------------------------------- contacts and calendars
pub struct Cards;
impl Carver for Cards {
    fn name(&self) -> &'static str {
        "Contacts and calendars (VCF/ICS)"
    }
    fn ext(&self) -> &'static str {
        "vcf"
    }
    fn headers(&self) -> &'static [&'static [u8]] {
        &[b"BEGIN:VCARD", b"BEGIN:VCALENDAR"]
    }
    fn max_len(&self) -> u64 {
        64 * MB
    }
    fn parse(&self, b: &[u8], eof: bool) -> Parse {
        let (start, stop): (&[u8], &[u8]) = if b.starts_with(b"BEGIN:VCARD") {
            (b"BEGIN:VCARD", b"END:VCARD")
        } else {
            (b"BEGIN:VCALENDAR", b"END:VCALENDAR")
        };
        // An address book is many cards, one after the other.
        let mut p = 0;
        while b[p..].starts_with(start) {
            let Some(e) = memmem::find(&b[p..], stop) else {
                return if eof { Parse::Invalid } else { Parse::NeedMore };
            };
            if b[p..p + e].contains(&0) {
                return if p > 0 {
                    Parse::Len(p as u64)
                } else {
                    Parse::Invalid
                };
            }
            p += e + stop.len();
            while matches!(b.get(p), Some(b'\r' | b'\n')) {
                p += 1;
            }
            if p + 32 > b.len() && !eof {
                return Parse::NeedMore;
            }
        }
        Parse::Len(p as u64)
    }
    fn ext_of(&self, src: &dyn BlockSource, off: u64, _: u64) -> &'static str {
        let h = src.read_vec(off, 15).unwrap_or_default();
        if h.starts_with(b"BEGIN:VCAL") {
            "ics"
        } else {
            "vcf"
        }
    }
}

// ---------------------------------------------------------------- Windows records
carver!(Evtx, "Windows event log", "evtx", 4096 * MB, [b"ElfFile\0"]);
impl Evtx {
    fn find(src: &dyn BlockSource, off: u64) -> Option<u64> {
        let h = get(src, off, 128)?;
        (le32(&h, 32) == 128 && crc32fast::hash(&h[..120]) as u64 == le32(&h, 124))
            .then(|| 4096 + le16(&h, 42) * 65536)
    }
    fn kind(_: &dyn BlockSource, _: u64, _: u64) -> Option<&'static str> {
        None
    }
}

carver!(Hive, "Windows registry", "hive", 4096 * MB, [b"regf"]);
impl Hive {
    fn find(src: &dyn BlockSource, off: u64) -> Option<u64> {
        let h = get(src, off, 512)?;
        let sum = (0..127).fold(0, |a, i| a ^ le32(&h, i * 4));
        // The checksum never holds these two values.
        let sum = match sum {
            0 => 1,
            0xFFFF_FFFF => 0xFFFF_FFFE,
            n => n,
        };
        (sum == le32(&h, 508)).then(|| 4096 + le32(&h, 40))
    }
    fn kind(_: &dyn BlockSource, _: u64, _: u64) -> Option<&'static str> {
        None
    }
}

// ---------------------------------------------------------------- virtual machine disks
carver!(
    VmDisk,
    "Virtual machine disks (VMDK/VHD/VHDX/QCOW2/VDI)",
    "vmdk",
    1 << 44,
    [b"KDMV", b"vhdxfile", b"conectix", b"QFI\xfb", b"<<< "]
);

impl VmDisk {
    fn kind(src: &dyn BlockSource, off: u64, _: u64) -> Option<&'static str> {
        Some(match get(src, off, 1)?[0] {
            b'v' => "vhdx",
            b'c' => "vhd",
            b'Q' => "qcow2",
            b'<' => "vdi",
            _ => "vmdk",
        })
    }

    /// A list of numbers in the file, each `size` bytes, at most 256 MB of it.
    fn list(src: &dyn BlockSource, at: u64, count: u64, size: usize) -> Option<Vec<u8>> {
        let len = count.checked_mul(size as u64).filter(|&l| l <= 256 * MB)?;
        get(src, at, len as usize)
    }

    fn find(src: &dyn BlockSource, off: u64) -> Option<u64> {
        let h = get(src, off, 512)?;
        match h[0] {
            b'v' => Self::vhdx(src, off),
            b'c' => Self::vhd(src, off, &h),
            b'Q' => Self::qcow2(src, off, &h),
            b'<' => {
                // The table and the data start on whole megabytes, the blocks
                // follow each other.
                (le32(&h, 0x40) == 0xBEDA_107F)
                    .then(|| Some(le32(&h, 0x158) + le32(&h, 0x178) * le32(&h, 0x184)))?
            }
            _ => Self::vmdk(src, off, &h),
        }
    }

    fn vmdk(src: &dyn BlockSource, off: u64, h: &[u8]) -> Option<u64> {
        let (grain, tables) = (le64(h, 20), le32(h, 44));
        if !matches!(le32(h, 4), 1..=3) || !(1..=2048).contains(&grain) || tables == 0 {
            return None;
        }
        let mut end = le64(h, 64);
        if le64(h, 56) == u64::MAX {
            // Written in one go, compressed: a chain of blocks and markers.
            let mut at = end.checked_mul(512)?;
            loop {
                let m = get(src, off.checked_add(at)?, 16)?;
                let step = match (le32(&m, 8), le32(&m, 12)) {
                    (0, 0) => return Some(at + 512),
                    (0, 1..=3) => le64(&m, 0).checked_mul(512)?.checked_add(512)?,
                    (0, _) => return None,
                    (n, _) => (12 + n).next_multiple_of(512),
                };
                at = at.checked_add(step).filter(|&a| a < Self::MAX)?;
            }
        }
        let count = le64(h, 12).div_ceil(grain).div_ceil(tables);
        let packed = le32(h, 8) & 0x10000 != 0;
        for o in [le64(h, 48), le64(h, 56)].into_iter().filter(|&o| o > 0) {
            let dir = Self::list(src, off.checked_add(o.checked_mul(512)?)?, count, 4)?;
            for t in dir.as_chunks::<4>().0.iter().map(|t| le32(t, 0)) {
                if t == 0 {
                    continue;
                }
                let g = Self::list(src, off + t * 512, tables, 4)?;
                end = end.max(t + (tables * 4).div_ceil(512));
                for g in g.as_chunks::<4>().0.iter().map(|g| le32(g, 0)) {
                    if g > 1 && packed {
                        let m = get(src, off + g * 512, 12)?;
                        end = end.max(g + (12 + le32(&m, 8)).div_ceil(512));
                    } else if g > 1 {
                        end = end.max(g + grain);
                    }
                }
            }
        }
        end.checked_mul(512)
    }

    fn vhdx(src: &dyn BlockSource, off: u64) -> Option<u64> {
        let r = get(src, off + 0x30000, 65536)?;
        if !r.starts_with(b"regi") {
            return None;
        }
        let mut end = MB;
        for o in [0x10000, 0x20000] {
            let h = get(src, off + o, 80)?;
            if h.starts_with(b"head") {
                end = end.max(le64(&h, 72).checked_add(le32(&h, 68))?);
            }
        }
        let (mut table, mut block) = ((0, 0), 0);
        for i in 0..le32(&r, 8).min(2047) as usize {
            let e = &r[16 + i * 32..48 + i * 32];
            let (at, len) = (le64(e, 16), le32(e, 24));
            end = end.max(at.checked_add(len)?);
            match le32(e, 0) {
                0x2DC2_7766 => table = (at, len),
                0x8B7C_A206 => {
                    let m = get(src, off.checked_add(at)?, 65536)?;
                    let n = le16(&m, 10).min(2047) as usize;
                    let i = (0..n).find(|i| le32(&m, 32 + i * 32) == 0xCAA1_6737)?;
                    let v = off + at + le32(&m, 32 + i * 32 + 16);
                    block = le32(&get(src, v, 4)?, 0);
                }
                _ => {}
            }
        }
        if block == 0 || table.1 == 0 {
            return None;
        }
        let list = Self::list(src, off.checked_add(table.0)?, table.1 / 8, 8)?;
        for e in list.as_chunks::<8>().0.iter().map(|e| le64(e, 0)) {
            // 6 and 7: in the file, whole or in part.
            if e & 7 >= 6 {
                end = end.max((e >> 20 << 20).checked_add(block)?);
            }
        }
        Some(end)
    }

    fn vhd(src: &dyn BlockSource, off: u64, h: &[u8]) -> Option<u64> {
        // Disks of a fixed size have this only at their very end.
        let be64 = |b: &[u8], o| be32(b, o) << 32 | be32(b, o + 4);
        if !matches!(be32(h, 60), 3 | 4) {
            return None;
        }
        let d = get(src, off.checked_add(be64(h, 16))?, 1024)?;
        if !d.starts_with(b"cxsparse") {
            return None;
        }
        let (table, count, block) = (be64(&d, 16), be32(&d, 28), be32(&d, 32));
        let map = (block / 512 / 8).next_multiple_of(512);
        let mut end = table.checked_add((count * 4).next_multiple_of(512))?;
        let list = Self::list(src, off.checked_add(table)?, count, 4)?;
        for e in list.as_chunks::<4>().0.iter().map(|e| be32(e, 0)) {
            if e != 0xFFFF_FFFF {
                end = end.max(e * 512 + map + block);
            }
        }
        // The same record again closes the file.
        let last = get(src, off.checked_add(end)?, 512)?;
        last.starts_with(b"conectix").then_some(end + 512)
    }

    fn qcow2(src: &dyn BlockSource, off: u64, h: &[u8]) -> Option<u64> {
        let be64 = |b: &[u8], o| be32(b, o) << 32 | be32(b, o + 4);
        let bits = be32(h, 20);
        if !matches!(be32(h, 4), 2 | 3) || !(9..=21).contains(&bits) {
            return None;
        }
        let size = 1u64 << bits;
        // Every block in use is counted, so the counters give the length.
        let width = if be32(h, 4) == 3 { be32(h, 96) } else { 4 };
        if width != 4 {
            return None;
        }
        let dir = Self::list(
            src,
            off.checked_add(be64(h, 48))?,
            be32(h, 56) * size / 8,
            8,
        )?;
        let mut end = 0;
        for (i, t) in dir.as_chunks::<8>().0.iter().enumerate() {
            let t = be64(t, 0);
            if t == 0 {
                continue;
            }
            let b = get(src, off.checked_add(t)?, size as usize)?;
            if let Some(n) = b.as_chunks::<2>().0.iter().rposition(|c| *c != [0, 0]) {
                end = end.max(i as u64 * size / 2 + n as u64 + 1);
            }
        }
        let end = end.checked_mul(size)?;
        // Compressed data at the end need not fill its last block.
        match Self::qcow2_used(src, off, h, size) {
            Some(u) if u <= end && u + size > end => Some(u),
            _ => Some(end),
        }
    }

    /// Where the last thing the main tables point to ends.
    fn qcow2_used(src: &dyn BlockSource, off: u64, h: &[u8], size: u64) -> Option<u64> {
        let be64 = |b: &[u8], o| be32(b, o) << 32 | be32(b, o + 4);
        const PLACE: u64 = 0x00FF_FFFF_FFFF_FE00;
        let bits = size.trailing_zeros();
        let (at, count) = (be64(h, 40), be32(h, 36));
        let top = Self::list(src, off.checked_add(at)?, count, 8)?;
        let mut end = (at + count * 8).max(be64(h, 48) + be32(h, 56) * size);
        for t in top.as_chunks::<8>().0 {
            let t = be64(t, 0) & PLACE;
            if t == 0 {
                continue;
            }
            end = end.max(t + size);
            let b = get(src, off.checked_add(t)?, size as usize)?;
            for e in b.as_chunks::<8>().0.iter().map(|e| be64(e, 0)) {
                if e >> 62 & 1 != 0 {
                    let shift = 62 - (bits - 8);
                    let sectors = (e >> shift & ((1 << (bits - 8)) - 1)) + 1;
                    end = end.max(((e & ((1 << shift) - 1)) & !511) + sectors * 512);
                } else if e & PLACE != 0 {
                    end = end.max((e & PLACE) + size);
                }
            }
        }
        Some(end)
    }
}

#[cfg(test)]
mod tests {
    use crate::scan_bytes;

    fn put(b: &mut [u8], o: usize, v: &[u8]) {
        b[o..o + v.len()].copy_from_slice(v);
    }

    /// Exact length and kind, with other data right behind it.
    fn check(file: &[u8], ext: &str) {
        let mut d = vec![0; 512];
        d.extend(file);
        d.extend([0x5A; 3000]);
        let h = scan_bytes(&d, 512);
        assert_eq!(h.len(), 1, "{ext}: {h:?}");
        assert_eq!(
            (h[0].offset, h[0].len, h[0].ext),
            (512, file.len() as u64, ext)
        );
    }

    #[test]
    fn camera_raw_by_maker() {
        for (big, make, ext) in [
            (false, "SONY\0\0", "arw"),
            (true, "NIKON\0", "nef"),
            (false, "Epson\0", "tif"),
        ] {
            let n16 = |v: u16| {
                if big {
                    v.to_be_bytes()
                } else {
                    v.to_le_bytes()
                }
            };
            let n32 = |v: u32| {
                if big {
                    v.to_be_bytes()
                } else {
                    v.to_le_bytes()
                }
            };
            let mut f = if big {
                b"MM\0*".to_vec()
            } else {
                b"II*\0".to_vec()
            };
            f.extend(n32(8));
            f.extend(n16(3));
            for (tag, kind, n, v) in [(0x10F, 2, 6, 60), (0x111, 4, 1, 100), (0x117, 4, 1, 900)] {
                f.extend(n16(tag));
                f.extend(n16(kind));
                f.extend(n32(n));
                f.extend(n32(v));
            }
            f.resize(1000, 7);
            put(&mut f, 46, &[0; 4]);
            put(&mut f, 60, make.as_bytes());
            check(&f, ext);
        }
    }

    #[test]
    fn windows_and_outlook_files() {
        let mut p = vec![0; 4096];
        put(&mut p, 0, b"!BDN");
        put(&mut p, 8, b"SM\x17\0");
        put(&mut p, 0xB8, &4096u64.to_le_bytes());
        check(&p, "pst");
        let mut e = vec![0; 4096 + 65536];
        put(&mut e, 0, b"ElfFile\0");
        e[32] = 128;
        e[42] = 1;
        let c = crc32fast::hash(&e[..120]);
        put(&mut e, 124, &c.to_le_bytes());
        check(&e, "evtx");
        let mut r = vec![0; 8192];
        put(&mut r, 0, b"regf");
        put(&mut r, 40, &4096u32.to_le_bytes());
        let c = (0..127).fold(0, |a, i| a ^ super::le32(&r, i * 4)) as u32;
        put(&mut r, 508, &c.to_le_bytes());
        check(&r, "hive");
    }

    #[test]
    fn text_kinds() {
        check(b"{\\rtf1 a {b} \\} c}\r\n", "rtf");
        check(
            b"BEGIN:VCARD\r\nFN:Ann\r\nEND:VCARD\r\nBEGIN:VCARD\r\nFN:Bob\r\nEND:VCARD\r\n",
            "vcf",
        );
        check(b"BEGIN:VCALENDAR\nEND:VCALENDAR\n", "ics");
    }

    #[test]
    fn damaged_headers_do_no_harm() {
        let mut x = 0x1234_5678u32;
        let mut d: Vec<u8> = (0..1 << 20)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                x as u8
            })
            .collect();
        let heads: Vec<(usize, &[u8])> = crate::default_carvers()
            .iter()
            .flat_map(|c| c.headers().iter().map(|h| (c.skip(), *h)))
            .collect();
        for (i, at) in (0..d.len() - 512).step_by(512).enumerate() {
            let (skip, head) = heads[i % heads.len()];
            put(&mut d, at + skip, head);
        }
        scan_bytes(&d, 512);
    }
}
