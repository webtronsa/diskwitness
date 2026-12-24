//! Built-in carvers. Each walks its format's structure to an exact length.

use crate::{Carver, Parse};
use memchr::memmem;
use rx_media::BlockSource;

const MB: u64 = 1 << 20;

pub fn all() -> Vec<Box<dyn Carver>> {
    vec![
        Box::new(Jpeg),
        Box::new(Png),
        Box::new(Gif),
        Box::new(Zip),
        Box::new(Pdf),
        Box::new(Sqlite),
        Box::new(SevenZ),
        Box::new(Bmp),
        Box::new(Pe),
        Box::new(Mp4),
        Box::new(Riff),
    ]
}

fn be16(b: &[u8], o: usize) -> u16 {
    u16::from_be_bytes([b[o], b[o + 1]])
}
fn be32(b: &[u8], o: usize) -> u32 {
    u32::from_be_bytes(b[o..o + 4].try_into().unwrap())
}
fn le16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn le32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn le64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}
fn more(eof: bool) -> Parse {
    if eof {
        Parse::Invalid
    } else {
        Parse::NeedMore
    }
}

// ---------------------------------------------------------------- JPEG
pub struct Jpeg;
impl Carver for Jpeg {
    fn name(&self) -> &'static str {
        "JPEG"
    }
    fn ext(&self) -> &'static str {
        "jpg"
    }
    fn headers(&self) -> &'static [&'static [u8]] {
        &[b"\xFF\xD8\xFF"]
    }
    fn max_len(&self) -> u64 {
        128 * MB
    }
    fn parse(&self, b: &[u8], eof: bool) -> Parse {
        let mut p = 2usize;
        let mut saw_sos = false;
        loop {
            if p + 2 > b.len() {
                return more(eof);
            }
            if b[p] != 0xFF {
                return Parse::Invalid;
            }
            let m = b[p + 1];
            match m {
                0xD9 => {
                    return if saw_sos {
                        Parse::Len(p as u64 + 2)
                    } else {
                        Parse::Invalid
                    }
                }
                0xFF => {
                    p += 1;
                    continue;
                } // fill byte
                0xD0..=0xD7 | 0x01 => {
                    p += 2;
                    continue;
                }
                0x00 => return Parse::Invalid,
                _ => {}
            }
            if p + 4 > b.len() {
                return more(eof);
            }
            let len = be16(b, p + 2) as usize;
            if len < 2 {
                return Parse::Invalid;
            }
            p += 2 + len;
            if m == 0xDA {
                saw_sos = true;
                // Entropy-coded data: run to the next real marker.
                loop {
                    let Some(i) = memchr::memchr(0xFF, &b[p.min(b.len())..]) else {
                        return more(eof);
                    };
                    p += i;
                    if p + 1 >= b.len() {
                        return more(eof);
                    }
                    match b[p + 1] {
                        0x00 | 0xD0..=0xD7 | 0xFF => p += if b[p + 1] == 0xFF { 1 } else { 2 },
                        _ => break,
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------- PNG
pub struct Png;
impl Carver for Png {
    fn name(&self) -> &'static str {
        "PNG"
    }
    fn ext(&self) -> &'static str {
        "png"
    }
    fn headers(&self) -> &'static [&'static [u8]] {
        &[b"\x89PNG\r\n\x1a\n"]
    }
    fn max_len(&self) -> u64 {
        256 * MB
    }
    fn parse(&self, b: &[u8], eof: bool) -> Parse {
        let mut p = 8usize;
        let mut first = true;
        loop {
            if p + 12 > b.len() {
                return more(eof);
            }
            let len = be32(b, p) as usize;
            let ty = &b[p + 4..p + 8];
            if first && ty != b"IHDR" {
                return Parse::Invalid;
            }
            first = false;
            if !ty.iter().all(|c| c.is_ascii_alphabetic()) {
                return Parse::Invalid;
            }
            let end = p + 12 + len;
            if end > b.len() {
                return more(eof);
            }
            if crc32fast::hash(&b[p + 4..p + 8 + len]) != be32(b, p + 8 + len) {
                return Parse::Invalid;
            }
            p = end;
            if ty == b"IEND" {
                return Parse::Len(p as u64);
            }
        }
    }
}

// ---------------------------------------------------------------- GIF
pub struct Gif;
impl Carver for Gif {
    fn name(&self) -> &'static str {
        "GIF"
    }
    fn ext(&self) -> &'static str {
        "gif"
    }
    fn headers(&self) -> &'static [&'static [u8]] {
        &[b"GIF87a", b"GIF89a"]
    }
    fn max_len(&self) -> u64 {
        64 * MB
    }
    fn parse(&self, b: &[u8], eof: bool) -> Parse {
        if b.len() < 13 {
            return more(eof);
        }
        let mut p = 13usize;
        if b[10] & 0x80 != 0 {
            p += 3 << ((b[10] & 7) + 1);
        }
        // Skip a chain of data sub-blocks; returns new position.
        fn subblocks(b: &[u8], mut p: usize) -> Option<usize> {
            loop {
                let n = *b.get(p)? as usize;
                p += 1 + n;
                if n == 0 {
                    return Some(p);
                }
            }
        }
        loop {
            let Some(&t) = b.get(p) else { return more(eof) };
            match t {
                0x3B => return Parse::Len(p as u64 + 1),
                0x21 => match subblocks(b, p + 2) {
                    Some(n) => p = n,
                    None => return more(eof),
                },
                0x2C => {
                    if p + 10 > b.len() {
                        return more(eof);
                    }
                    let flags = b[p + 9];
                    p += 10;
                    if flags & 0x80 != 0 {
                        p += 3 << ((flags & 7) + 1);
                    }
                    p += 1; // LZW minimum code size
                    match subblocks(b, p) {
                        Some(n) => p = n,
                        None => return more(eof),
                    }
                }
                _ => return Parse::Invalid,
            }
        }
    }
}

// ---------------------------------------------------------------- ZIP / OOXML / ODF / JAR / APK
pub struct Zip;
impl Carver for Zip {
    fn name(&self) -> &'static str {
        "ZIP (incl. DOCX/XLSX/PPTX/ODF)"
    }
    fn ext(&self) -> &'static str {
        "zip"
    }
    fn headers(&self) -> &'static [&'static [u8]] {
        &[b"PK\x03\x04"]
    }
    fn max_len(&self) -> u64 {
        1024 * MB
    }
    fn parse(&self, b: &[u8], eof: bool) -> Parse {
        // Find the first End Of Central Directory whose CD offset points
        // back at a central-directory header inside this file.
        for eocd in memmem::find_iter(b, b"PK\x05\x06") {
            if eocd + 22 > b.len() {
                return more(eof);
            }
            let cd_size = le32(b, eocd + 12) as usize;
            let cd_off = le32(b, eocd + 16) as usize;
            let comment = le16(b, eocd + 20) as usize;
            if cd_off + cd_size == eocd && b.get(cd_off..cd_off + 4) == Some(&b"PK\x01\x02"[..]) {
                let end = eocd + 22 + comment;
                return if end <= b.len() {
                    Parse::Len(end as u64)
                } else {
                    more(eof)
                };
            }
            // ZIP64: values are 0xFFFFFFFF; accept if a ZIP64 locator precedes.
            if cd_off == 0xFFFF_FFFF && eocd >= 20 && b[eocd - 20..eocd - 16] == *b"PK\x06\x07" {
                return Parse::Len((eocd + 22 + comment) as u64);
            }
        }
        more(eof)
    }
    fn ext_of(&self, src: &dyn BlockSource, off: u64, len: u64) -> &'static str {
        let head = src.read_vec(off, 160).unwrap_or_default();
        // OpenDocument files and e-books say what they are at the start.
        if head.get(30..38) == Some(b"mimetype") {
            for (kind, ext) in [
                (&b"opendocument.text"[..], "odt"),
                (b"opendocument.spreadsheet", "ods"),
                (b"opendocument.presentation", "odp"),
                (b"epub+zip", "epub"),
                (b"opendocument.graphics", "odg"),
                (b"image/openraster", "ora"),
                (b"application/x-krita", "kra"),
                (b"indesign-idml-package", "idml"),
            ] {
                if memmem::find(&head, kind).is_some() {
                    return ext;
                }
            }
        }
        // Others are known by the list of files at the end.
        let n = len.min(4 * MB);
        let list = src.read_vec(off + len - n, n as usize).unwrap_or_default();
        for (name, ext) in [
            // With macros first: the rest of the list is the same.
            (&b"word/vbaProject.bin"[..], "docm"),
            (b"xl/workbook.bin", "xlsb"),
            (b"xl/vbaProject.bin", "xlsm"),
            (b"ppt/vbaProject.bin", "pptm"),
            (b"word/document", "docx"),
            (b"xl/workbook", "xlsx"),
            (b"ppt/presentation", "pptx"),
            (b"AndroidManifest.xml", "apk"),
            (b"META-INF/MANIFEST.MF", "jar"),
            (b"visio/document.xml", "vsdx"),
            (b"3D/3dmodel.model", "3mf"),
            (b"content/riffData.cdr", "cdr"),
            (b"doc.kml", "kmz"),
            (b".app/Info.plist", "ipa"),
        ] {
            if memmem::find(&list, name).is_some() {
                return ext;
            }
        }
        "zip"
    }
}

// ---------------------------------------------------------------- PDF
pub struct Pdf;
impl Carver for Pdf {
    fn name(&self) -> &'static str {
        "PDF"
    }
    fn ext(&self) -> &'static str {
        "pdf"
    }
    fn headers(&self) -> &'static [&'static [u8]] {
        &[b"%PDF-"]
    }
    fn max_len(&self) -> u64 {
        512 * MB
    }
    fn parse(&self, b: &[u8], eof: bool) -> Parse {
        for e in memmem::find_iter(b, b"%%EOF") {
            let mut end = e + 5;
            while end < b.len() && matches!(b[end], b'\r' | b'\n') {
                end += 1;
            }
            if end + 16 > b.len() && !eof {
                return Parse::NeedMore;
            }
            // Incremental update follows? Keep going.
            let rest = &b[end..(end + 32).min(b.len())];
            let rest_trim: Vec<u8> = rest
                .iter()
                .copied()
                .skip_while(|c| c.is_ascii_whitespace())
                .collect();
            let continues = rest_trim.starts_with(b"xref")
                || rest_trim.first().is_some_and(|c| c.is_ascii_digit())
                    && memmem::find(&rest_trim, b" obj").is_some();
            if !continues {
                // Require a startxref before %%EOF.
                let from = e.saturating_sub(64);
                if memmem::find(&b[from..e], b"startxref").is_none() {
                    return Parse::Invalid;
                }
                return Parse::Len(end as u64);
            }
        }
        more(eof)
    }
}

// ---------------------------------------------------------------- SQLite
pub struct Sqlite;
impl Carver for Sqlite {
    fn name(&self) -> &'static str {
        "SQLite"
    }
    fn ext(&self) -> &'static str {
        "sqlite"
    }
    fn headers(&self) -> &'static [&'static [u8]] {
        &[b"SQLite format 3\0"]
    }
    fn max_len(&self) -> u64 {
        4096 * MB
    }
    fn length(&self, src: &dyn BlockSource, off: u64) -> Option<u64> {
        let h = src.read_vec(off, 100).ok()?;
        if h.len() < 100 {
            return None;
        }
        let ps = match be16(&h, 16) {
            1 => 65536u64,
            n if n >= 512 && n.is_power_of_two() => n as u64,
            _ => return None,
        };
        let pages = be32(&h, 28) as u64;
        // Page count is only trustworthy when version-valid-for == change counter.
        if pages == 0 || be32(&h, 24) != be32(&h, 92) {
            return None;
        }
        let len = ps * pages;
        (len <= self.max_len() && off + len <= src.size()).then_some(len)
    }
}

// ---------------------------------------------------------------- 7z
pub struct SevenZ;
impl Carver for SevenZ {
    fn name(&self) -> &'static str {
        "7-Zip"
    }
    fn ext(&self) -> &'static str {
        "7z"
    }
    fn headers(&self) -> &'static [&'static [u8]] {
        &[b"7z\xBC\xAF\x27\x1C"]
    }
    fn max_len(&self) -> u64 {
        8192 * MB
    }
    fn length(&self, src: &dyn BlockSource, off: u64) -> Option<u64> {
        let h = src.read_vec(off, 32).ok()?;
        if h.len() < 32 || crc32fast::hash(&h[12..32]) != le32(&h, 8) {
            return None;
        }
        let len = 32u64.checked_add(le64(&h, 12))?.checked_add(le64(&h, 20))?;
        (len <= self.max_len() && off + len <= src.size()).then_some(len)
    }
}

// ---------------------------------------------------------------- BMP
pub struct Bmp;
impl Carver for Bmp {
    fn name(&self) -> &'static str {
        "BMP"
    }
    fn ext(&self) -> &'static str {
        "bmp"
    }
    fn headers(&self) -> &'static [&'static [u8]] {
        &[b"BM"]
    }
    fn max_len(&self) -> u64 {
        256 * MB
    }
    fn length(&self, src: &dyn BlockSource, off: u64) -> Option<u64> {
        let h = src.read_vec(off, 30).ok()?;
        if h.len() < 30 {
            return None;
        }
        let size = le32(&h, 2) as u64;
        let data_off = le32(&h, 10) as u64;
        let dib = le32(&h, 14);
        let ok = le32(&h, 6) == 0
            && matches!(dib, 12 | 40 | 52 | 56 | 108 | 124)
            && data_off >= 14 + dib as u64
            && data_off < size
            && matches!(le16(&h, 28), 1 | 4 | 8 | 16 | 24 | 32);
        (ok && size <= self.max_len() && off + size <= src.size()).then_some(size)
    }
}

// ---------------------------------------------------------------- PE (EXE/DLL/SYS)
pub struct Pe;
impl Carver for Pe {
    fn name(&self) -> &'static str {
        "PE executable"
    }
    fn ext(&self) -> &'static str {
        "exe"
    }
    fn headers(&self) -> &'static [&'static [u8]] {
        &[b"MZ"]
    }
    fn max_len(&self) -> u64 {
        512 * MB
    }
    fn length(&self, src: &dyn BlockSource, off: u64) -> Option<u64> {
        let d = src.read_vec(off, 64).ok()?;
        if d.len() < 64 {
            return None;
        }
        let lfanew = le32(&d, 60) as u64;
        if !(64..=4096).contains(&lfanew) {
            return None;
        }
        let nt = src.read_vec(off + lfanew, 24).ok()?;
        if nt.len() < 24 || nt[..4] != *b"PE\0\0" {
            return None;
        }
        let nsec = le16(&nt, 6) as u64;
        let opt_size = le16(&nt, 20) as u64;
        if nsec == 0 || nsec > 96 {
            return None;
        }
        let sec_tab = off + lfanew + 24 + opt_size;
        let secs = src.read_vec(sec_tab, (nsec * 40) as usize).ok()?;
        if secs.len() < (nsec * 40) as usize {
            return None;
        }
        let mut end = sec_tab - off + nsec * 40;
        for s in secs.as_chunks::<40>().0 {
            let raw_size = le32(s, 16) as u64;
            let raw_ptr = le32(s, 20) as u64;
            end = end.max(raw_ptr + raw_size);
        }
        (end <= self.max_len() && off + end <= src.size()).then_some(end)
    }
    fn ext_of(&self, src: &dyn BlockSource, off: u64, _: u64) -> &'static str {
        let flags = src
            .read_vec(off, 64)
            .and_then(|d| src.read_vec(off + le32(&d, 60) as u64, 24))
            .map_or(0, |nt| le16(&nt, 22));
        if flags & 0x2000 != 0 {
            "dll"
        } else {
            "exe"
        }
    }
}

// ---------------------------------------------------------------- MP4 / MOV / HEIC / 3GP
pub struct Mp4;
impl Carver for Mp4 {
    fn name(&self) -> &'static str {
        "ISO-BMFF (MP4/MOV/HEIC)"
    }
    fn ext(&self) -> &'static str {
        "mp4"
    }
    // The header sits at offset 4 ("ftyp"); we match on the size byte
    // patterns most writers produce and verify "ftyp" in length().
    fn headers(&self) -> &'static [&'static [u8]] {
        &[
            b"\0\0\0\x14ftyp",
            b"\0\0\0\x18ftyp",
            b"\0\0\0\x1Cftyp",
            b"\0\0\0\x20ftyp",
            b"\0\0\0\x24ftyp",
        ]
    }
    fn max_len(&self) -> u64 {
        64 * 1024 * MB
    }
    fn length(&self, src: &dyn BlockSource, off: u64) -> Option<u64> {
        const TOP: &[&[u8; 4]] = &[
            b"ftyp", b"moov", b"mdat", b"free", b"skip", b"wide", b"uuid", b"meta", b"pdin",
            b"moof", b"mfra", b"sidx", b"styp", b"emsg", b"prft", b"pnot", b"idat", b"iloc",
        ];
        let mut p = 0u64;
        let mut has_media = false;
        for _ in 0..100_000 {
            let h = src.read_vec(off + p, 16).ok()?;
            if h.len() < 8 {
                break;
            }
            let ty: &[u8] = &h[4..8];
            if !TOP.iter().any(|t| &t[..] == ty) {
                break;
            }
            let mut size = be32(&h, 0) as u64;
            if size == 1 {
                if h.len() < 16 {
                    return None;
                }
                size = u64::from_be_bytes(h[8..16].try_into().unwrap());
            }
            if size < 8 {
                return None;
            }
            if ty == b"moov" || ty == b"moof" || ty == b"meta" {
                has_media = true;
            }
            p += size;
            if p > self.max_len() || off + p > src.size() {
                return None;
            }
        }
        (has_media && p > 8).then_some(p)
    }
    fn ext_of(&self, src: &dyn BlockSource, off: u64, _: u64) -> &'static str {
        match src.read_vec(off + 8, 4).unwrap_or_default().as_slice() {
            b"qt  " => "mov",
            b"heic" | b"heix" | b"mif1" | b"msf1" | b"heim" | b"heis" => "heic",
            b"avif" => "avif",
            b"crx " => "cr3",
            b"M4A " | b"M4B " => "m4a",
            b"M4V " | b"M4VH" | b"M4VP" => "m4v",
            b"f4v " | b"F4V " => "f4v",
            b"3gp4" | b"3gp5" | b"3gp6" | b"3g2a" => "3gp",
            _ => "mp4",
        }
    }
}

// ---------------------------------------------------------------- RIFF (WAV/AVI/WEBP)
pub struct Riff;
impl Carver for Riff {
    fn name(&self) -> &'static str {
        "RIFF (WAV/AVI/WEBP/CDR)"
    }
    fn ext(&self) -> &'static str {
        "riff"
    }
    fn headers(&self) -> &'static [&'static [u8]] {
        &[b"RIFF"]
    }
    fn max_len(&self) -> u64 {
        4096 * MB
    }
    fn length(&self, src: &dyn BlockSource, off: u64) -> Option<u64> {
        let h = src.read_vec(off, 12).ok()?;
        if h.len() < 12 {
            return None;
        }
        let draw = h[8..11].eq_ignore_ascii_case(b"CDR");
        if !draw && !matches!(&h[8..12], b"WAVE" | b"AVI " | b"WEBP" | b"RMID" | b"ACON") {
            return None;
        }
        let len = le32(&h, 4) as u64 + 8;
        (len > 12 && off + len <= src.size()).then_some(len)
    }
    fn ext_of(&self, src: &dyn BlockSource, off: u64, _: u64) -> &'static str {
        match src.read_vec(off + 8, 4).unwrap_or_default().as_slice() {
            b"WAVE" => "wav",
            b"AVI " => "avi",
            b"WEBP" => "webp",
            b"RMID" => "rmi",
            t if t.get(..3).is_some_and(|t| t.eq_ignore_ascii_case(b"CDR")) => "cdr",
            _ => "ani",
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::scan_bytes;

    fn png_chunk(ty: &[u8], data: &[u8]) -> Vec<u8> {
        let mut v = (data.len() as u32).to_be_bytes().to_vec();
        v.extend_from_slice(ty);
        v.extend_from_slice(data);
        let mut c = ty.to_vec();
        c.extend_from_slice(data);
        v.extend_from_slice(&crc32fast::hash(&c).to_be_bytes());
        v
    }

    pub fn tiny_png() -> Vec<u8> {
        let mut p = b"\x89PNG\r\n\x1a\n".to_vec();
        p.extend(png_chunk(b"IHDR", &[0, 0, 0, 1, 0, 0, 0, 1, 8, 0, 0, 0, 0]));
        p.extend(png_chunk(b"IDAT", &[0x78, 0x9c, 0x63, 0, 0, 0, 1, 0, 1]));
        p.extend(png_chunk(b"IEND", &[]));
        p
    }

    pub fn tiny_jpeg() -> Vec<u8> {
        let mut j = vec![0xFF, 0xD8, 0xFF, 0xE0, 0, 16];
        j.extend_from_slice(b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0");
        j.extend_from_slice(&[0xFF, 0xDA, 0, 8, 1, 1, 0, 0, 0x3F, 0]);
        j.extend_from_slice(&[0x12, 0xFF, 0x00, 0x34, 0xFF, 0xD3, 0x56]);
        j.extend_from_slice(&[0xFF, 0xD9]);
        j
    }

    #[test]
    fn carves_png_and_jpeg_with_exact_length() {
        let png = tiny_png();
        let jpg = tiny_jpeg();
        let mut disk = vec![0u8; 512 * 8];
        disk[512..512 + png.len()].copy_from_slice(&png);
        disk[2048..2048 + jpg.len()].copy_from_slice(&jpg);
        let hits = scan_bytes(&disk, 512);
        assert_eq!(hits.len(), 2, "{hits:?}");
        assert_eq!(
            (hits[0].offset, hits[0].len, hits[0].ext),
            (512, png.len() as u64, "png")
        );
        assert_eq!(
            (hits[1].offset, hits[1].len, hits[1].ext),
            (2048, jpg.len() as u64, "jpg")
        );
    }

    #[test]
    fn truncated_png_is_rejected() {
        let png = tiny_png();
        let hits = scan_bytes(&png[..png.len() - 5], 1);
        assert!(hits.is_empty());
    }

    #[test]
    fn random_data_gives_no_crash() {
        let mut x = 0x12345678u32;
        let d: Vec<u8> = (0..1 << 20)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                x as u8
            })
            .collect();
        let _ = scan_bytes(&d, 1);
    }
}
