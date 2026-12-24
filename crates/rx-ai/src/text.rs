//! Readable text from recovered documents, including damaged ones.

use std::io::Read;
use std::path::Path;

/// Broad kind from the file name, for files whose contents are not read.
pub fn kind_by_name(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "jpg" | "jpeg" | "png" | "gif" | "bmp" | "heic" | "webp" | "tif" | "tiff" | "cr2"
        | "nef" | "arw" | "dng" | "psd" | "svg" | "cr3" | "raf" | "orf" | "rw2" | "pef" | "srw"
        | "3fr" | "rwl" | "iiq" | "avif" | "jp2" | "j2k" | "jxl" | "eps" | "psb" => {
            "photo or picture"
        }
        "mp4" | "mov" | "avi" | "mkv" | "wmv" | "m4v" | "3gp" | "webm" | "mpg" | "mpeg" | "vob"
        | "m2ts" | "mts" | "flv" | "f4v" | "ogv" | "mxf" | "rm" => "video",
        "mp3" | "wav" | "m4a" | "flac" | "ogg" | "aac" | "wma" | "opus" | "aif" | "aiff"
        | "caf" | "ape" | "wv" | "amr" | "awb" | "mid" => "sound",
        "zip" | "rar" | "7z" | "gz" | "tar" | "cab" | "tgz" | "bz2" | "xz" | "zst" | "lz4"
        | "wim" | "ova" | "deb" | "rpm" => "archive",
        "exe" | "dll" | "sys" | "msi" | "so" | "dylib" | "bin" | "dat" => "program or system file",
        _ => "other",
    }
}

const DOCS: [&str; 25] = [
    "pdf", "txt", "md", "csv", "tsv", "log", "json", "xml", "html", "htm", "eml", "ini", "rtf",
    "docx", "docm", "xlsx", "xlsm", "pptx", "odt", "ods", "odp", "vcf", "ics", "tex", "srt",
];

/// Is this a kind of file `extract` can read?
pub fn readable(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| DOCS.contains(&e.to_ascii_lowercase().as_str()))
}

/// The first `limit` characters of text, with runs of blanks closed up.
/// `None` when the file holds no usable text.
pub fn extract(data: &[u8], limit: usize) -> Option<String> {
    let raw = if data.starts_with(b"%PDF") {
        crate::pdf::text(data, limit * 2)
    } else if data.starts_with(b"PK") {
        office(data, limit * 20)
    } else {
        decode(&data[..data.len().min(limit * 20)])?
    };
    let start: String = raw.trim_start().chars().take(5).collect();
    let raw = if start.starts_with('<') {
        strip_tags(&raw)
    } else if start == "{\\rtf" {
        strip_rtf(&raw)
    } else {
        raw
    };
    let mut out = String::new();
    for w in raw.split_whitespace() {
        if out.len() + w.len() > limit {
            break;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(w);
    }
    let letters = out.chars().filter(|c| c.is_alphanumeric()).count();
    (letters >= 3).then_some(out)
}

/// Largest text taken from one document or archived file.
const WHOLE: usize = 16 << 20;

/// All the text of a document or archive, for searching: (name of the file
/// inside an archive, or empty; its text). Plain files give nothing, because
/// their text can be read straight off the drive.
pub fn parts(data: &[u8]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if data.starts_with(b"%PDF") {
        out.extend(extract(data, WHOLE).map(|t| (String::new(), t)));
    } else if data.starts_with(b"PK\x03\x04") {
        let text = extract(data, WHOLE);
        if let Some(t) = text {
            out.push((String::new(), t));
            return out;
        }
        let mut total = 0;
        for m in Members(data, 0).take(20_000) {
            if total > 256 << 20 {
                break;
            }
            if readable(Path::new(&m.name)) {
                let raw = m.unpack(WHOLE);
                total += raw.len();
                out.extend(extract(&raw, WHOLE).map(|t| (m.name, t)));
            }
        }
    }
    out
}

/// Why a document gave no text.
pub fn no_text(data: &[u8]) -> &'static str {
    if !data.starts_with(b"%PDF") {
        "damaged or empty"
    } else if crate::pdf::locked(data) {
        "locked document"
    } else if crate::pdf::pictures(data) {
        "scanned document"
    } else {
        "damaged or empty"
    }
}

fn decode(b: &[u8]) -> Option<String> {
    let wide = |b: &[u8], f: fn([u8; 2]) -> u16| {
        let u: Vec<u16> = b.as_chunks::<2>().0.iter().map(|c| f(*c)).collect();
        String::from_utf16_lossy(&u)
    };
    if let Some(r) = b.strip_prefix(&[0xFF, 0xFE]) {
        return Some(wide(r, u16::from_le_bytes));
    }
    if let Some(r) = b.strip_prefix(&[0xFE, 0xFF]) {
        return Some(wide(r, u16::from_be_bytes));
    }
    // Text has next to no control characters; overwritten files are full of them.
    let odd = b
        .iter()
        .filter(|&&c| c < 32 && !matches!(c, 9 | 10 | 12 | 13))
        .count();
    if odd * 50 > b.len() {
        return None;
    }
    Some(match std::str::from_utf8(b) {
        Ok(s) => s.into(),
        // Cut in the middle of a character: still UTF-8.
        Err(e) if e.valid_up_to() + 4 > b.len() => String::from_utf8_lossy(b).into(),
        Err(_) => b.iter().map(|&c| c as char).collect(),
    })
}

/// The files in a ZIP archive, found by their own headers, so an archive that
/// lost its end still opens. Holds the data and the place to go on from.
struct Members<'a>(&'a [u8], usize);

struct Member<'a> {
    name: String,
    method: u16,
    stored: usize,
    body: &'a [u8],
}

impl<'a> Iterator for Members<'a> {
    type Item = Member<'a>;
    fn next(&mut self) -> Option<Member<'a>> {
        let rest = self.0.get(self.1..)?;
        let p = rest.windows(4).position(|w| w == b"PK\x03\x04")?;
        self.1 += p + 4;
        let h = &rest[p..];
        let n16 = |o: usize| {
            h.get(o..o + 2)
                .map_or(0, |b| u16::from_le_bytes([b[0], b[1]]))
        };
        let end = 30 + n16(26) as usize;
        Some(Member {
            name: String::from_utf8_lossy(h.get(30..end)?).into_owned(),
            method: n16(8),
            stored: h
                .get(18..22)
                .map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize),
            body: h.get(end + n16(28) as usize..).unwrap_or_default(),
        })
    }
}

impl Member<'_> {
    fn unpack(&self, limit: usize) -> Vec<u8> {
        let mut raw = Vec::new();
        if self.method == 8 {
            // Keeps what came out before any damage.
            let _ = flate2::read::DeflateDecoder::new(self.body)
                .take(limit as u64)
                .read_to_end(&mut raw);
        } else if self.method == 0 {
            raw.extend_from_slice(&self.body[..self.stored.min(self.body.len()).min(limit)]);
        }
        raw
    }
}

/// Text parts of a Word, Excel, PowerPoint or OpenDocument file.
fn office(data: &[u8], limit: usize) -> String {
    let mut out = String::new();
    for m in Members(data, 0) {
        let wanted = matches!(
            &*m.name,
            "word/document.xml"
                | "word/footnotes.xml"
                | "word/comments.xml"
                | "xl/sharedStrings.xml"
                | "content.xml"
        ) || ["ppt/slides/slide", "word/header", "word/footer"]
            .iter()
            .any(|p| m.name.starts_with(p));
        if !wanted {
            continue;
        }
        let raw = m.unpack(limit);
        out.push_str(&strip_tags(&String::from_utf8_lossy(&raw)));
        out.push(' ');
        if out.len() > limit {
            break;
        }
    }
    out
}

fn strip_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len() / 2);
    let mut rest = s;
    while let Some(i) = rest.find('<') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        // Word splits words into runs, so only ends of blocks become spaces.
        let run = rest.starts_with("<w:") || rest.starts_with("</w:");
        if !run || rest.starts_with("</w:p>") || rest.starts_with("<w:tab") {
            out.push(' ');
        }
        let end = ["script", "style"]
            .iter()
            .find(|t| {
                rest.get(1..1 + t.len())
                    .is_some_and(|x| x.eq_ignore_ascii_case(t))
            })
            .and_then(|t| rest.find(&format!("</{t}")))
            .unwrap_or(0);
        match rest[end..].find('>') {
            Some(j) => rest = &rest[end + j + 1..],
            None => return out,
        }
    }
    out.push_str(rest);
    for (a, b) in [
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&quot;", "\""),
        ("&#39;", "'"),
        ("&apos;", "'"),
        ("&nbsp;", " "),
        ("&amp;", "&"),
    ] {
        out = out.replace(a, b);
    }
    out
}

fn strip_rtf(s: &str) -> String {
    let mut out = String::new();
    let mut c = s.chars().peekable();
    while let Some(x) = c.next() {
        match x {
            '{' | '}' => {}
            '\\' => {
                while c.peek().is_some_and(|c| c.is_ascii_alphanumeric()) {
                    c.next();
                }
                if c.peek() == Some(&' ') {
                    c.next();
                }
                out.push(' ');
            }
            _ => out.push(x),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn word_file_without_its_end() {
        let xml = "<w:p><w:r><w:t>Inv</w:t></w:r><w:r><w:t>oice 7731</w:t></w:r></w:p><w:p><w:t>Due &amp; payable</w:t></w:p>";
        let mut e = flate2::write::DeflateEncoder::new(Vec::new(), Default::default());
        e.write_all(xml.as_bytes()).unwrap();
        let name = b"word/document.xml";
        let mut f = b"PK\x03\x04".to_vec();
        f.extend([20, 0, 8, 0, 8, 0]); // sizes left at zero, as Word does
        f.resize(26, 0);
        f.extend([name.len() as u8, 0, 0, 0]);
        f.extend(name);
        f.extend(e.finish().unwrap());
        assert_eq!(extract(&f, 500).unwrap(), "Invoice 7731 Due & payable");
        let _ = extract(&f[..f.len() - 9], 500);
    }

    #[test]
    fn plain_web_and_wide_text() {
        assert_eq!(
            extract(b"Dear  Ann,\r\nhello", 100).unwrap(),
            "Dear Ann, hello"
        );
        let web = b"<html><style>p{x}</style><p>Hi there</p><script>bad()</script></html>";
        assert_eq!(extract(web, 100).unwrap(), "Hi there");
        assert_eq!(extract(b"\xFF\xFEH\0e\0y\0", 100).unwrap(), "Hey");
        assert_eq!(
            extract(b"{\\rtf1\\ansi Hello \\b world}", 100).unwrap(),
            "Hello world"
        );
    }

    #[test]
    fn overwritten_files_are_not_text() {
        let junk: Vec<u8> = (0..5000u32).map(|i| ((i * 7919) >> 3) as u8).collect();
        assert!(extract(&junk, 500).is_none());
        assert!(extract(&[0; 5000], 500).is_none());
        assert!(extract(b"", 500).is_none());
        assert!(extract(b"PK\x03\x04", 500).is_none());
        assert!(extract("<é".as_bytes(), 500).is_none());
    }
}
