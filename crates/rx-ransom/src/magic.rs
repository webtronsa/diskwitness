//! Expected file headers by extension. A `.docx` that doesn't start with
//! `PK\x03\x04` has had its header destroyed — the single strongest sign
//! that a file was encrypted, and it works even on compressed formats where
//! entropy tests are weak.

/// Expected magic for an extension, or `None` if we don't know / it has none.
pub fn expected(ext: &str) -> Option<&'static [&'static [u8]]> {
    let m: &'static [&'static [u8]] = match ext.to_ascii_lowercase().as_str() {
        "docx" | "xlsx" | "pptx" | "zip" | "odt" | "ods" | "odp" | "jar" | "apk" | "epub"
        | "vsdx" => &[b"PK\x03\x04", b"PK\x05\x06"],
        "doc" | "xls" | "ppt" | "msg" | "vsd" | "pub" => &[b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1"],
        "pdf" => &[b"%PDF-"],
        "jpg" | "jpeg" => &[b"\xFF\xD8\xFF"],
        "png" => &[b"\x89PNG\r\n\x1a\n"],
        "gif" => &[b"GIF87a", b"GIF89a"],
        "bmp" => &[b"BM"],
        "tif" | "tiff" | "cr2" | "nef" | "arw" | "dng" => &[b"II*\0", b"MM\0*"],
        "7z" => &[b"7z\xBC\xAF\x27\x1C"],
        "rar" => &[b"Rar!\x1A\x07"],
        "gz" | "tgz" => &[b"\x1F\x8B"],
        "exe" | "dll" | "sys" => &[b"MZ"],
        "sqlite" | "sqlite3" | "db" => &[b"SQLite format 3\0"],
        "mp3" => &[b"ID3", b"\xFF\xFB", b"\xFF\xF3", b"\xFF\xF2"],
        "wav" | "avi" | "webp" => &[b"RIFF"],
        "pst" | "ost" => &[b"!BDN"],
        "vhdx" => &[b"vhdxfile"],
        "vmdk" => &[b"KDMV", b"# Disk DescriptorFile"],
        "qcow2" => &[b"QFI\xFB"],
        "psd" => &[b"8BPS"],
        "rtf" => &[b"{\\rtf"],
        "mdb" | "accdb" => &[b"\0\x01\0\0Standard "],
        _ => return None,
    };
    Some(m)
}

/// Extensions where the content is normally text.
pub fn is_text_ext(ext: &str) -> bool {
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "txt"
            | "csv"
            | "log"
            | "xml"
            | "json"
            | "html"
            | "htm"
            | "ini"
            | "cfg"
            | "md"
            | "sql"
            | "ps1"
            | "bat"
            | "py"
            | "js"
            | "cs"
            | "c"
            | "h"
            | "cpp"
            | "java"
            | "yaml"
            | "yml"
    )
}

/// ISO-BMFF files have "ftyp" at offset 4.
fn is_iso_bmff(ext: &str) -> bool {
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "mp4" | "mov" | "m4a" | "m4v" | "heic" | "3gp"
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HeaderCheck {
    Matches,
    Destroyed,
    Unknown,
}

pub fn check(ext: &str, head: &[u8]) -> HeaderCheck {
    if is_iso_bmff(ext) {
        return if head.get(4..8) == Some(&b"ftyp"[..]) {
            HeaderCheck::Matches
        } else {
            HeaderCheck::Destroyed
        };
    }
    if is_text_ext(ext) {
        let sample = &head[..head.len().min(512)];
        if sample.is_empty() {
            return HeaderCheck::Unknown;
        }
        // UTF-16 BOM or mostly printable ASCII/UTF-8.
        if sample.starts_with(b"\xFF\xFE") || sample.starts_with(b"\xFE\xFF") {
            return HeaderCheck::Matches;
        }
        let printable = sample
            .iter()
            .filter(|&&c| {
                c == b'\n' || c == b'\r' || c == b'\t' || (0x20..0x7F).contains(&c) || c >= 0x80
            })
            .count();
        let ctrl_ratio = 1.0 - printable as f64 / sample.len() as f64;
        return if ctrl_ratio < 0.05 {
            HeaderCheck::Matches
        } else {
            HeaderCheck::Destroyed
        };
    }
    match expected(ext) {
        Some(m) if m.iter().any(|h| head.starts_with(h)) => HeaderCheck::Matches,
        Some(_) if head.is_empty() => HeaderCheck::Unknown,
        Some(_) => HeaderCheck::Destroyed,
        None => HeaderCheck::Unknown,
    }
}

/// Whether `ext` is a recognisable *original* file extension. Used to strip
/// appended ransomware extensions: `report.docx.lockbit` → `docx`.
pub fn is_known_ext(ext: &str) -> bool {
    expected(ext).is_some() || is_text_ext(ext) || is_iso_bmff(ext)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn checks() {
        assert_eq!(check("docx", b"PK\x03\x04rest"), HeaderCheck::Matches);
        assert_eq!(check("DOCX", b"\x8a\x11garbage"), HeaderCheck::Destroyed);
        assert_eq!(check("txt", b"hello world\r\n"), HeaderCheck::Matches);
        assert_eq!(
            check("txt", &[0x01, 0x9f, 0x00, 0x02, 0x03, 0x04, 0x05]),
            HeaderCheck::Destroyed
        );
        assert_eq!(check("xyz", b"anything"), HeaderCheck::Unknown);
        assert_eq!(check("mp4", b"\0\0\0\x18ftypmp42"), HeaderCheck::Matches);
    }
}
