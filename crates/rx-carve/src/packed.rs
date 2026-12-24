//! Archives, packages, password safes and activity records.

use crate::kind::{Kind, Reader, GB, MB};
use crate::more::{be32, get, le16, le32, le64};
use crate::unpack::Unpacker;
use crate::Carver;
use rx_media::BlockSource;

pub(crate) fn all() -> Vec<Box<dyn Carver>> {
    let kinds = [
        Kind {
            name: "gzip (GZ/TGZ)",
            ext: "gz",
            max: 256 * GB,
            skip: 0,
            heads: &[b"\x1F\x8B\x08"],
            find: gzip,
            kind: Some(|s, o, _| {
                let b = s.read_vec(o, 4096).ok()?;
                let first = first_bytes(&b, 512)?;
                (first.get(257..262)? == b"ustar").then_some("tgz")
            }),
        },
        Kind {
            name: "bzip2",
            ext: "bz2",
            max: 256 * GB,
            skip: 0,
            heads: &[
                b"BZh11AY&SY",
                b"BZh21AY&SY",
                b"BZh31AY&SY",
                b"BZh41AY&SY",
                b"BZh51AY&SY",
                b"BZh61AY&SY",
                b"BZh71AY&SY",
                b"BZh81AY&SY",
                b"BZh91AY&SY",
            ],
            find: bzip2,
            kind: None,
        },
        Kind {
            name: "XZ",
            ext: "xz",
            max: 256 * GB,
            skip: 0,
            heads: &[b"\xFD7zXZ\0\0"],
            find: xz,
            kind: None,
        },
        Kind {
            name: "Zstandard (ZST)",
            ext: "zst",
            max: 256 * GB,
            skip: 0,
            heads: &[b"\x28\xB5\x2F\xFD"],
            find: zstandard,
            kind: None,
        },
        Kind {
            name: "LZ4",
            ext: "lz4",
            max: 256 * GB,
            skip: 0,
            heads: &[b"\x04\x22\x4D\x18"],
            find: lz4,
            kind: None,
        },
        Kind {
            name: "TAR and virtual appliances (TAR/OVA)",
            ext: "tar",
            max: 1 << 40,
            skip: 257,
            heads: &[b"ustar\0", b"ustar  \0"],
            find: tar,
            kind: Some(|s, o, _| {
                let name = get(s, o, 100)?;
                let name = name.split(|c| *c == 0).next()?;
                name.ends_with(b".ovf").then_some("ova")
            }),
        },
        Kind {
            name: "Windows cabinet (CAB)",
            ext: "cab",
            max: 2 * GB,
            skip: 0,
            heads: &[b"MSCF\0\0\0\0"],
            find: |s, o| {
                let h = get(s, o, 36)?;
                let files = le32(&h, 16);
                (h[24] == 3 && h[25] == 1 && files >= 36 && files < le32(&h, 8))
                    .then(|| le32(&h, 8))
            },
            kind: None,
        },
        Kind {
            name: "Windows setup images (WIM/ESD)",
            ext: "wim",
            max: 1 << 40,
            skip: 0,
            heads: &[b"MSWIM\0\0\0\xD0\0\0\0"],
            find: |s, o| {
                let h = get(s, o, 208)?;
                let mut end = 0;
                // File list, description, start-up part and checksums.
                for at in [48, 72, 96, 124] {
                    let size = le64(&h, at) & 0xFF_FFFF_FFFF_FFFF;
                    if size > 0 {
                        end = end.max(le64(&h, at + 8).checked_add(size)?);
                    }
                }
                (end > 208).then_some(end)
            },
            kind: None,
        },
        Kind {
            name: "Linux packages (DEB)",
            ext: "deb",
            max: 8 * GB,
            skip: 0,
            heads: &[b"!<arch>\ndebian-binary"],
            find: |s, o| {
                let mut r = Reader::new(s, o);
                let mut p = 8;
                while let Some(h) = r.full(p, 60) {
                    if &h[58..60] != b"`\n" {
                        break;
                    }
                    let n = std::str::from_utf8(&h[48..58]).ok()?;
                    let n: u64 = n.trim().parse().ok()?;
                    p += 60 + n + n % 2;
                }
                (p > 200).then_some(p)
            },
            kind: None,
        },
        Kind {
            name: "Red Hat packages (RPM)",
            ext: "rpm",
            max: 4 * GB,
            skip: 0,
            heads: &[b"\xED\xAB\xEE\xDB\x03", b"\xED\xAB\xEE\xDB\x04"],
            find: rpm,
            kind: None,
        },
        Kind {
            name: "KeePass passwords (KDBX)",
            ext: "kdbx",
            max: GB,
            skip: 0,
            heads: &[b"\x03\xD9\xA2\x9A\x67\xFB\x4B\xB5"],
            find: keepass,
            kind: None,
        },
        Kind {
            name: "Sports watch activities (FIT)",
            ext: "fit",
            max: 256 * MB,
            skip: 8,
            heads: &[b".FIT"],
            find: |s, o| {
                let h = get(s, o, 14)?;
                let n = le32(&h, 4);
                (matches!(h[0], 12 | 14) && h[1] < 0x40 && n > 0).then(|| h[0] as u64 + n + 2)
            },
            kind: None,
        },
    ];
    kinds
        .into_iter()
        .map(|k| Box::new(k) as Box<dyn Carver>)
        .collect()
}

// ---------------------------------------------------------------- gzip

/// Where the packed data starts, after the name and other details.
fn gzip_start(b: &[u8]) -> Option<usize> {
    let flags = *b.get(3)?;
    if !b.starts_with(b"\x1F\x8B\x08") || flags & 0xE0 != 0 {
        return None;
    }
    let mut p = 10;
    if flags & 4 != 0 {
        p += 2 + le16(b.get(p..p + 2)?, 0) as usize;
    }
    for bit in [8, 16] {
        if flags & bit != 0 {
            p += memchr::memchr(0, b.get(p..)?)? + 1;
        }
    }
    if flags & 2 != 0 {
        p += 2;
    }
    (p < b.len()).then_some(p)
}

/// The first bytes of what a gzip file holds.
fn first_bytes(b: &[u8], n: usize) -> Option<Vec<u8>> {
    use miniz_oxide::inflate::core::{decompress, inflate_flags, DecompressorOxide};
    let mut out = vec![0; 32768];
    let more = inflate_flags::TINFL_FLAG_HAS_MORE_INPUT;
    let packed = &b[gzip_start(b)?..];
    let (_, _, got) = decompress(&mut DecompressorOxide::new(), packed, &mut out, 0, more);
    out.truncate(got.min(n));
    Some(out)
}

fn gzip(src: &dyn BlockSource, off: u64) -> Option<u64> {
    let mut r = Reader::new(src, off);
    let mut p = 0;
    // One file can be several, one after the other.
    while let Some(start) = gzip_start(r.peek(p, 66 << 10)) {
        let mut u = Unpacker::deflate();
        let mut at = p + start as u64;
        while !u.done {
            let b = r.some(at);
            if b.is_empty() {
                break;
            }
            match u.feed(b, 1 << 42) {
                Ok(0) | Err(_) => break,
                Ok(n) => at += n as u64,
            }
        }
        let good = u.done
            && r.full(at, 8)
                .is_some_and(|b| le32(b, 0) == u.crc() as u64 && le32(b, 4) == u.out & 0xFFFF_FFFF);
        if !good {
            break;
        }
        p = at + 8;
    }
    (p > 0).then_some(p)
}

// ---------------------------------------------------------------- bzip2

fn bzip2(src: &dyn BlockSource, off: u64) -> Option<u64> {
    const BLOCK: u64 = 0x3141_5926_5359;
    const END: u64 = 0x1772_4538_5090;
    let mut r = Reader::new(src, off);
    let mut done = 0;
    // Several of them can stand one after the other.
    'next: while let Some(h) = r.full(done, 10) {
        if !h.starts_with(b"BZh") || !(b'1'..=b'9').contains(&h[3]) {
            break;
        }
        // Blocks do not start on whole bytes, so look at every bit.
        let (mut p, mut bits, mut sum) = (done + 4, 0u64, 0u32);
        let mut since = p;
        loop {
            let b = r.some(p).to_vec();
            if b.is_empty() || p > since + 2 * MB {
                break 'next;
            }
            for (i, c) in b.iter().enumerate() {
                for k in (0..8).rev() {
                    bits = bits << 1 | (c >> k & 1) as u64;
                    let mark = bits & 0xFFFF_FFFF_FFFF;
                    if mark != BLOCK && mark != END {
                        continue;
                    }
                    let here = p + i as u64;
                    // The 32 bits after the mark are a checksum.
                    let next = r.full(here, 5)?;
                    let v = next.iter().fold(0u64, |a, c| a << 8 | *c as u64);
                    let check = (v >> k) as u32;
                    if mark == BLOCK {
                        sum = sum.rotate_left(1) ^ check;
                        since = here;
                    } else if check == sum {
                        // Up to the end of the byte the checksum stops in.
                        done = here + 5;
                        continue 'next;
                    }
                }
            }
            p += b.len() as u64;
        }
    }
    (done > 0).then_some(done)
}

// ---------------------------------------------------------------- xz

/// Seven bits to a byte, lowest first.
fn number(b: &[u8], p: &mut usize) -> Option<u64> {
    let mut v = 0;
    for i in 0..9 {
        let c = *b.get(*p)?;
        *p += 1;
        v |= ((c & 0x7F) as u64) << (i * 7);
        if c & 0x80 == 0 {
            return Some(v);
        }
    }
    None
}

fn xz(src: &dyn BlockSource, off: u64) -> Option<u64> {
    let mut r = Reader::new(src, off);
    let mut done = 0;
    while let Some(end) = xz_stream(&mut r, done) {
        done = end;
    }
    (done > 0).then_some(done)
}

fn xz_stream(r: &mut Reader, start: u64) -> Option<u64> {
    let h = r.full(start, 12)?;
    if !h.starts_with(b"\xFD7zXZ\0\0") || crc32fast::hash(&h[6..8]) as u64 != le32(h, 8) {
        return None;
    }
    let flags = [h[6], h[7]];
    let check = match flags[1] {
        0 => 0,
        1..=3 => 4,
        4..=6 => 8,
        7..=9 => 16,
        10..=12 => 32,
        13..=15 => 64,
        _ => return None,
    };
    let mut p = start + 12;
    let mut blocks = 0u64;
    loop {
        let size = (r.full(p, 1)?[0] as usize + 1) * 4;
        if size == 4 {
            break;
        }
        let h = r.full(p, size)?;
        if crc32fast::hash(&h[..size - 4]) as u64 != le32(h, size - 4) {
            return None;
        }
        p += size as u64;
        // LZMA2 is always the last step of the packing: a chain of pieces.
        loop {
            let b = r.peek(p, 5);
            p += match *b.first()? {
                0 => break,
                1 | 2 if b.len() >= 3 => 4 + crate::more::be16(b, 1),
                c @ 0x80.. if b.len() == 5 => 6 + crate::more::be16(b, 3) + (c >= 0xC0) as u64,
                _ => return None,
            };
        }
        // Past the closing zero, and up to four bytes.
        p = start + (p + 1 - start).next_multiple_of(4) + check;
        blocks += 1;
    }
    // The list of blocks, then the end.
    let b = r.peek(p, 32 + 18 * blocks.min(1 << 20) as usize);
    let mut at = 1;
    if number(b, &mut at)? != blocks {
        return None;
    }
    for _ in 0..blocks * 2 {
        number(b, &mut at)?;
    }
    let at = at.next_multiple_of(4);
    let index = b.get(..at + 4)?;
    if crc32fast::hash(&index[..at]) as u64 != le32(index, at) {
        return None;
    }
    let foot = b.get(at + 4..at + 16)?;
    (foot.ends_with(b"YZ") && foot[8..10] == flags).then_some(p + at as u64 + 16)
}

// ---------------------------------------------------------------- zstd and LZ4

fn zstandard(src: &dyn BlockSource, off: u64) -> Option<u64> {
    let mut r = Reader::new(src, off);
    let mut done = 0;
    loop {
        let h = r.peek(done, 8);
        if h.len() < 8 {
            break;
        }
        if le32(h, 0) & 0xFFFF_FFF0 == 0x184D_2A50 {
            done += 8 + le32(h, 4);
            continue;
        }
        if !h.starts_with(b"\x28\xB5\x2F\xFD") || h[4] & 8 != 0 {
            break;
        }
        let flags = h[4];
        let single = flags >> 5 & 1;
        let mut p = done + 5 + (1 - single) as u64 + [0, 1, 2, 4][(flags & 3) as usize];
        p += [single as u64, 2, 4, 8][(flags >> 6) as usize];
        let end = loop {
            let Some(b) = r.full(p, 3) else {
                break None;
            };
            let b = b[0] as u64 | (b[1] as u64) << 8 | (b[2] as u64) << 16;
            let (kind, size) = (b >> 1 & 3, b >> 3);
            if kind == 3 || size > 128 << 10 {
                break None;
            }
            // A block of one repeated byte holds that byte only.
            p += 3 + if kind == 1 { 1 } else { size };
            if b & 1 == 1 {
                break Some(p + (flags >> 2 & 1) as u64 * 4);
            }
        };
        match end {
            Some(e) if e <= r.left => done = e,
            _ => break,
        }
    }
    (done > 0).then_some(done)
}

fn lz4(src: &dyn BlockSource, off: u64) -> Option<u64> {
    let mut r = Reader::new(src, off);
    let h = r.full(0, 7)?;
    let flags = h[4];
    if flags >> 6 != 1 || flags & 2 != 0 || h[5] & 0x8F != 0 || h[5] >> 4 < 4 {
        return None;
    }
    let most = 1u64 << (8 + 2 * (h[5] >> 4));
    let mut p = 7 + (flags >> 3 & 1) as u64 * 8 + (flags & 1) as u64 * 4;
    loop {
        let n = le32(r.full(p, 4)?, 0);
        p += 4;
        if n == 0 {
            return Some(p + (flags >> 2 & 1) as u64 * 4);
        }
        let n = n & 0x7FFF_FFFF;
        if n > most {
            return None;
        }
        p += n + (flags >> 4 & 1) as u64 * 4;
    }
}

// ---------------------------------------------------------------- tar

fn tar(src: &dyn BlockSource, off: u64) -> Option<u64> {
    let mut r = Reader::new(src, off);
    let (mut p, mut members) = (0u64, 0);
    while let Some(h) = r.full(p, 512) {
        if h.iter().all(|b| *b == 0) {
            // Two empty blocks close it, and most programs fill it up to
            // whole pieces of 20 blocks.
            let two = r
                .full(p + 512, 512)
                .is_some_and(|b| b.iter().all(|b| *b == 0));
            let end = p + if two { 1024 } else { 512 };
            let full = end.next_multiple_of(10240);
            let rest = r.peek(end, (full - end) as usize);
            let filled = rest.len() as u64 == full - end && rest.iter().all(|b| *b == 0);
            return (members > 0).then_some(if filled { full } else { end });
        }
        let digits = |b: &[u8]| -> Option<u64> {
            if b[0] & 0x80 != 0 {
                // Very large sizes are written as plain numbers.
                return Some(b[b.len() - 8..].iter().fold(0, |a, c| a << 8 | *c as u64));
            }
            let s = std::str::from_utf8(b).ok()?;
            let s = s.trim_matches(|c| c == ' ' || c == '\0');
            u64::from_str_radix(if s.is_empty() { "0" } else { s }, 8).ok()
        };
        let sum: u64 = h
            .iter()
            .enumerate()
            .map(|(i, b)| {
                if (148..156).contains(&i) {
                    32
                } else {
                    *b as u64
                }
            })
            .sum();
        if digits(&h[148..156]) != Some(sum) {
            break;
        }
        // Folders and links hold nothing, whatever size they give.
        let size = match h[156] {
            b'1'..=b'6' => 0,
            _ => digits(&h[124..136])?,
        };
        let next = size
            .checked_next_multiple_of(512)
            .and_then(|n| (p + 512).checked_add(n));
        match next {
            Some(n) if n <= r.left => p = n,
            _ => break,
        }
        members += 1;
    }
    // Cut short: what came before the break can still be unpacked.
    (members > 0 && p > 0).then_some(p)
}

// ---------------------------------------------------------------- others

fn rpm(src: &dyn BlockSource, off: u64) -> Option<u64> {
    let mut r = Reader::new(src, off);
    let h = r.full(96, 16)?;
    let (count, size) = (be32(h, 8), be32(h, 12));
    if !h.starts_with(b"\x8E\xAD\xE8\x01") || count > 1000 || size > 16 * MB {
        return None;
    }
    // The size of everything after the signatures is kept among them.
    let list = r.full(112, count as usize * 16)?.to_vec();
    let e = list
        .as_chunks::<16>()
        .0
        .iter()
        .find(|e| be32(*e, 0) == 1000);
    let at = 112 + count * 16;
    let rest = match e {
        Some(e) => Some(be32(r.full(at + be32(e, 8), 4)?, 0)),
        None => None,
    };
    let head = (at + size).next_multiple_of(8);
    let h = r.full(head, 16)?;
    if !h.starts_with(b"\x8E\xAD\xE8\x01") {
        return None;
    }
    if let Some(rest) = rest {
        return Some(head + rest);
    }
    // Newer packages leave it out: then the packed files say where they end.
    let files = head + 16 + be32(h, 8) * 16 + be32(h, 12);
    let start = off + files;
    let len = match r.full(files, 6)? {
        [0x1F, 0x8B, ..] => gzip(src, start),
        [0xFD, b'7', ..] => xz(src, start),
        [0x28, 0xB5, 0x2F, 0xFD, ..] => zstandard(src, start),
        [b'B', b'Z', b'h', ..] => bzip2(src, start),
        _ => None,
    };
    len.map(|n| files + n)
}

/// Where encrypted data in pieces of 16 bytes ends. It says so nowhere, but it
/// uses all bytes about equally, and what comes after it seldom does.
fn scrambled_end(r: &mut Reader, start: u64) -> Option<u64> {
    let mut p = start;
    while p < start + 64 * MB {
        let n = (512 - p % 512) as usize;
        let b = r.peek(p, n);
        let mut seen = [false; 256];
        b.iter().for_each(|b| seen[*b as usize] = true);
        let kinds = seen.iter().filter(|s| **s).count();
        match memchr::memmem::find(b, &[0; 12]) {
            // Zeros fill the rest of its last sector.
            Some(z) if z > 0 => {
                let end = start + (p + z as u64 - start).next_multiple_of(16);
                return (end <= r.left).then_some(end);
            }
            // Of 512 random bytes, about 220 are different.
            None if b.len() == n && (n < 512 || kinds >= 180) => p += n as u64,
            _ => return Some(p - (p - start) % 16),
        }
    }
    None
}

fn keepass(src: &dyn BlockSource, off: u64) -> Option<u64> {
    let mut r = Reader::new(src, off);
    let version = le16(r.full(8, 4)?, 2);
    if !(2..=4).contains(&version) {
        return None;
    }
    let mut p = 12;
    if version < 4 {
        loop {
            let h = r.full(p, 3)?;
            let (id, n) = (h[0], le16(h, 1));
            if id > 10 {
                return None;
            }
            p += 3 + n;
            if id == 0 {
                return scrambled_end(&mut r, p).filter(|e| *e > p);
            }
        }
    }
    loop {
        let h = r.full(p, 5)?;
        let (id, n) = (h[0], le32(h, 1));
        if id > 32 || n > MB {
            return None;
        }
        p += 5 + n;
        if id == 0 {
            break;
        }
    }
    // Two checksums, then blocks up to an empty one.
    p += 64;
    loop {
        let n = le32(r.full(p + 32, 4)?, 0);
        if n > 16 * MB {
            return None;
        }
        p += 36 + n;
        if n == 0 {
            return Some(p);
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::kind::tests::check;

    fn gz(data: &[u8]) -> Vec<u8> {
        let mut g = b"\x1F\x8B\x08\x08\0\0\0\0\0\x03name\0".to_vec();
        g.extend(miniz_oxide::deflate::compress_to_vec(data, 6));
        g.extend(crc32fast::hash(data).to_le_bytes());
        g.extend((data.len() as u32).to_le_bytes());
        g
    }

    fn tar(names: &[&str]) -> Vec<u8> {
        let mut t = vec![];
        for (i, n) in names.iter().enumerate() {
            let size = 700 * i;
            let mut h = [0u8; 512];
            h[..n.len()].copy_from_slice(n.as_bytes());
            h[124..135].copy_from_slice(format!("{size:011o}").as_bytes());
            h[148..156].fill(b' ');
            h[156] = b'0';
            h[257..263].copy_from_slice(b"ustar\0");
            let sum: u32 = h.iter().map(|b| *b as u32).sum();
            h[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
            t.extend(h);
            t.extend(vec![b'x'; size]);
            t.resize(t.len().next_multiple_of(512), 0);
        }
        t.resize((t.len() + 1024).next_multiple_of(10240), 0);
        t
    }

    #[test]
    fn archives() {
        check(&gz(b"hello hello hello"), "gz");
        let two = [gz(&[7; 5000]), gz(b"more")].concat();
        check(&two, "gz");
        check(&tar(&["a.txt", "b.txt"]), "tar");
        check(&tar(&["machine.ovf", "disk.vmdk"]), "ova");
        check(&gz(&tar(&["a.txt", "b.txt"])), "tgz");
        // The part before the break is kept.
        let mut broken = tar(&["a.txt", "b.txt", "c.txt"]);
        broken[2048 + 124] = b'z';
        let h = crate::scan_bytes(&broken, 512);
        assert_eq!((h[0].ext, h[0].len), ("tar", 2048), "{h:?}");
    }

    #[test]
    fn streams() {
        // printf hello | bzip2, xz, zstd and lz4
        let hex = |s: &str| -> Vec<u8> {
            (0..s.len() / 2)
                .map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).unwrap())
                .collect()
        };
        check(&hex("425a68393141592653591931653d00000081000244a000219a68334d07338bb9229c28480c98b29e80"), "bz2");
        check(&hex("fd377a585a000004e6d6b4460200210116000000742fe5a301000468656c6c6f00000000b137b9dbe5da1e9b00011d05b82d80af1fb6f37d010000000004595a"), "xz");
        check(&hex("28b52ffd200529000068656c6c6f"), "zst");
        check(&hex("04224d184040c00500008068656c6c6f00000000"), "lz4");
    }

    #[test]
    fn others() {
        let mut k =
            b"\x03\xD9\xA2\x9A\x67\xFB\x4B\xB5\x01\0\x04\0\x02\x04\0\0\0abcd\0\x04\0\0\0\r\n\r\n"
                .to_vec();
        k.extend([1; 64]);
        k.extend([2; 32]);
        k.extend(100u32.to_le_bytes());
        k.extend([3; 100]);
        k.extend([4; 32]);
        k.extend([0; 4]);
        check(&k, "kdbx");
        // Before version 4 nothing says how long it is.
        for pieces in [3, 61, 96, 200] {
            let mut k =
                b"\x03\xD9\xA2\x9A\x67\xFB\x4B\xB5\x01\0\x03\0\x02\x04\0abcd\0\x04\0\r\n\r\n"
                    .to_vec();
            k.extend(
                (0..pieces * 4u32).flat_map(|i| crc32fast::hash(&i.to_le_bytes()).to_le_bytes()),
            );
            check(&k, "kdbx");
        }
        let mut f = b"\x0E\x20\x54\x08\x64\0\0\0.FIT\x01\x02".to_vec();
        f.resize(116, 6);
        check(&f, "fit");
        let mut c = b"MSCF\0\0\0\0\xC8\0\0\0\0\0\0\0\x2C\0\0\0\0\0\0\0\x03\x01".to_vec();
        c.resize(200, 1);
        check(&c, "cab");
        let mut d = b"!<arch>\n".to_vec();
        for (n, size) in [
            ("debian-binary", 4),
            ("control.tar.xz", 101),
            ("data.tar.xz", 64),
        ] {
            d.extend(
                format!("{n:<16}{:<12}{:<6}{:<6}{:<8}{size:<10}`\n", 0, 0, 0, 100644).as_bytes(),
            );
            d.extend(vec![b'a'; size + size % 2]);
        }
        check(&d, "deb");
    }
}
