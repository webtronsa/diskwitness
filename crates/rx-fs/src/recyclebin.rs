//! Windows Recycle Bin (`$Recycle.Bin`). Each deleted item is a pair:
//! `$Ixxxxxx.ext` (metadata: original path, size, deletion time) and
//! `$Rxxxxxx.ext` (the data). This module parses `$I` files (v1: Vista–8,
//! v2: Windows 10+) and pairs them with their `$R` data. When the bin was
//! emptied, the `$R` data can still be found by the MFT scan or by carving;
//! orphan `$I` records still tell you what was there.

use serde::Serialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize)]
pub struct RecycleEntry {
    pub version: u64,
    pub original_path: String,
    pub size: u64,
    pub deleted_unix: i64,
    pub i_file: PathBuf,
    /// The matching `$R` path, if it still exists.
    pub r_file: Option<PathBuf>,
}

pub fn parse_i(data: &[u8]) -> Option<(u64, u64, i64, String)> {
    if data.len() < 24 {
        return None;
    }
    let version = u64::from_le_bytes(data[0..8].try_into().ok()?);
    let size = u64::from_le_bytes(data[8..16].try_into().ok()?);
    let ft = u64::from_le_bytes(data[16..24].try_into().ok()?);
    let name_bytes = match version {
        1 => data.get(24..24 + 520)?,
        2 => {
            let n = u32::from_le_bytes(data.get(24..28)?.try_into().ok()?) as usize;
            if n == 0 || n > 32_768 {
                return None;
            }
            data.get(28..28 + n * 2)?
        }
        _ => return None,
    };
    let u: Vec<u16> = name_bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .take_while(|&c| c != 0)
        .collect();
    Some((
        version,
        size,
        crate::filetime_to_unix(ft),
        String::from_utf16_lossy(&u),
    ))
}

/// Scan a `$Recycle.Bin` folder (on a mounted volume or extracted image).
pub fn scan_dir(root: &Path) -> Vec<RecycleEntry> {
    let mut out = Vec::new();
    for e in walkdir::WalkDir::new(root)
        .max_depth(3)
        .into_iter()
        .filter_map(Result::ok)
    {
        let name = e.file_name().to_string_lossy();
        if !e.file_type().is_file() || !name.starts_with("$I") {
            continue;
        }
        let Ok(data) = std::fs::read(e.path()) else {
            continue;
        };
        let Some((version, size, deleted_unix, original_path)) = parse_i(&data) else {
            continue;
        };
        let r = e.path().with_file_name(format!("$R{}", &name[2..]));
        out.push(RecycleEntry {
            version,
            original_path,
            size,
            deleted_unix,
            i_file: e.path().to_path_buf(),
            r_file: r.exists().then_some(r),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_v2(path: &str, size: u64, ft: u64) -> Vec<u8> {
        let mut v = 2u64.to_le_bytes().to_vec();
        v.extend(size.to_le_bytes());
        v.extend(ft.to_le_bytes());
        let u: Vec<u16> = path.encode_utf16().chain([0]).collect();
        v.extend((u.len() as u32).to_le_bytes());
        for c in u {
            v.extend(c.to_le_bytes());
        }
        v
    }

    #[test]
    fn parses_v2_and_pairs() {
        let d = tempfile::tempdir().unwrap();
        let sid = d.path().join("S-1-5-21-1");
        std::fs::create_dir(&sid).unwrap();
        // 2021-01-01T00:00:00Z
        let ft = (1_609_459_200u64 + 11_644_473_600) * 10_000_000;
        std::fs::write(
            sid.join("$IABC123.docx"),
            make_v2(r"C:\Users\a\report.docx", 42, ft),
        )
        .unwrap();
        std::fs::write(sid.join("$RABC123.docx"), b"data").unwrap();
        let e = scan_dir(d.path());
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].original_path, r"C:\Users\a\report.docx");
        assert_eq!(e[0].size, 42);
        assert_eq!(e[0].deleted_unix, 1_609_459_200);
        assert!(e[0].r_file.is_some());
    }

    #[test]
    fn rejects_junk() {
        assert!(parse_i(&[9u8; 100]).is_none());
        assert!(parse_i(&[]).is_none());
    }
}
