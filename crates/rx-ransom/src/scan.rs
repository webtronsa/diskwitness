//! Triage scan of a folder or mounted volume: which files are encrypted,
//! fully or partly, which ransom notes are present, which family it is.

use crate::entropy::{classify, BlockClass, BLOCK};
use crate::families::{self, Candidate, Db};
use crate::magic::{self, HeaderCheck};
use serde::Serialize;
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Intact,
    Encrypted,
    PartiallyEncrypted,
    Unknown,
}

#[derive(Debug, Clone, Serialize)]
pub struct FileVerdict {
    pub path: PathBuf,
    pub size: u64,
    /// The file's real type, e.g. `docx` for `report.docx.lockbit`.
    pub original_ext: Option<String>,
    /// An extension added by the malware, if any.
    pub appended_ext: Option<String>,
    pub header: HeaderCheck,
    pub sampled: HashMap<String, usize>,
    pub status: Status,
}

/// Split `report.docx.id-1A2B.[mail@x].eking` into (`docx`, `eking`).
pub fn split_exts(name: &str) -> (Option<String>, Option<String>) {
    let parts: Vec<&str> = name.split('.').collect();
    if parts.len() < 2 {
        return (None, None);
    }
    let last = parts[parts.len() - 1].to_ascii_lowercase();
    if magic::is_known_ext(&last) {
        return (Some(last), None);
    }
    let original = parts[1..parts.len() - 1]
        .iter()
        .rev()
        .map(|s| s.to_ascii_lowercase())
        .find(|e| magic::is_known_ext(e));
    (
        original,
        Some(last).filter(|l| !l.is_empty() && l.len() <= 40),
    )
}

fn sample_offsets(size: u64) -> Vec<u64> {
    let blocks = size.div_ceil(BLOCK as u64);
    let mut v: Vec<u64> = (0..blocks.min(16)).collect();
    if blocks > 16 {
        let n = 48u64.min(blocks - 16);
        for i in 0..n {
            v.push(16 + (blocks - 16) * i / n);
        }
        v.push(blocks - 1);
    }
    v.sort_unstable();
    v.dedup();
    v.into_iter().map(|b| b * BLOCK as u64).collect()
}

pub fn analyze_file(path: &Path) -> std::io::Result<FileVerdict> {
    let mut f = File::open(path)?;
    let size = f.metadata()?.len();
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let (original_ext, appended_ext) = split_exts(&name);

    let mut head = vec![0u8; 512.min(size as usize)];
    f.read_exact(&mut head)?;
    let header = original_ext
        .as_deref()
        .map(|e| magic::check(e, &head))
        .unwrap_or(HeaderCheck::Unknown);

    let mut counts: HashMap<BlockClass, usize> = HashMap::new();
    let mut first: Option<BlockClass> = None;
    let mut buf = vec![0u8; BLOCK];
    for off in sample_offsets(size) {
        f.seek(SeekFrom::Start(off))?;
        let n = (size - off).min(BLOCK as u64) as usize;
        // A short tail block is too small to classify reliably.
        if n < BLOCK && size >= BLOCK as u64 {
            continue;
        }
        f.read_exact(&mut buf[..n])?;
        let c = classify(&buf[..n]);
        if first.is_none() {
            first = Some(c);
        }
        *counts.entry(c).or_default() += 1;
    }
    let enc = *counts.get(&BlockClass::Encrypted).unwrap_or(&0);
    let total: usize = counts.values().sum();
    let non_enc = total - enc - counts.get(&BlockClass::Zero).copied().unwrap_or(0);

    let status = match header {
        HeaderCheck::Destroyed if non_enc > 0 && enc > 0 => Status::PartiallyEncrypted,
        HeaderCheck::Destroyed if enc > 0 => Status::Encrypted,
        // Header destroyed but no ciphertext-looking blocks: a weak cipher
        // (XOR) or a header-only wipe. Still treat as affected.
        HeaderCheck::Destroyed => Status::PartiallyEncrypted,
        HeaderCheck::Matches => Status::Intact,
        HeaderCheck::Unknown if total > 0 && enc == total => Status::Encrypted,
        HeaderCheck::Unknown if appended_ext.is_some() && first == Some(BlockClass::Encrypted) => {
            if non_enc > 0 {
                Status::PartiallyEncrypted
            } else {
                Status::Encrypted
            }
        }
        HeaderCheck::Unknown => Status::Unknown,
    };
    let sampled = counts
        .into_iter()
        .map(|(k, v)| (format!("{k:?}").to_lowercase(), v))
        .collect();
    Ok(FileVerdict {
        path: path.to_path_buf(),
        size,
        original_ext,
        appended_ext,
        header,
        sampled,
        status,
    })
}

#[derive(Debug, Serialize)]
pub struct ScanReport {
    pub root: PathBuf,
    pub files_scanned: usize,
    pub status_counts: HashMap<Status, usize>,
    /// Appended extensions on affected files, with counts.
    pub appended_exts: HashMap<String, usize>,
    pub ransom_notes: Vec<PathBuf>,
    pub candidates: Vec<Candidate>,
    /// Affected files (capped by `max_listed`).
    pub affected: Vec<FileVerdict>,
}

pub struct ScanOptions {
    pub max_files: usize,
    pub max_listed: usize,
    /// Set to stop the operation early (GUI Stop button).
    pub cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

impl Default for ScanOptions {
    fn default() -> Self {
        Self {
            max_files: usize::MAX,
            max_listed: 10_000,
            cancel: None,
        }
    }
}

pub fn scan(
    root: &Path,
    db: &Db,
    opts: &ScanOptions,
    mut progress: impl FnMut(usize, &Path),
) -> ScanReport {
    let mut r = ScanReport {
        root: root.to_path_buf(),
        files_scanned: 0,
        status_counts: HashMap::new(),
        appended_exts: HashMap::new(),
        ransom_notes: vec![],
        candidates: vec![],
        affected: vec![],
    };
    for e in walkdir::WalkDir::new(root)
        .follow_links(false)
        .into_iter()
        .filter_map(Result::ok)
    {
        if !e.file_type().is_file() {
            continue;
        }
        if r.files_scanned >= opts.max_files
            || opts
                .cancel
                .as_ref()
                .is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed))
        {
            break;
        }
        let name = e.file_name().to_string_lossy();
        if families::looks_like_note(&name)
            && e.metadata().map(|m| m.len() < 256 * 1024).unwrap_or(false)
        {
            r.ransom_notes.push(e.path().to_path_buf());
        }
        let Ok(v) = analyze_file(e.path()) else {
            continue;
        };
        r.files_scanned += 1;
        progress(r.files_scanned, e.path());
        *r.status_counts.entry(v.status).or_default() += 1;
        if matches!(v.status, Status::Encrypted | Status::PartiallyEncrypted) {
            if let Some(a) = &v.appended_ext {
                *r.appended_exts.entry(a.clone()).or_default() += 1;
            }
            if r.affected.len() < opts.max_listed {
                r.affected.push(v);
            }
        }
    }
    let mut note_names: Vec<String> = r
        .ransom_notes
        .iter()
        .filter_map(|p| p.file_name())
        .map(|n| n.to_string_lossy().to_string())
        .collect();
    note_names.sort();
    note_names.dedup();
    r.candidates = families::identify(db, &r.appended_exts, &note_names);
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entropy::pseudo_random;

    #[test]
    fn splits_extensions() {
        assert_eq!(split_exts("a.docx"), (Some("docx".into()), None));
        assert_eq!(
            split_exts("a.docx.lockbit"),
            (Some("docx".into()), Some("lockbit".into()))
        );
        assert_eq!(
            split_exts("a.docx.id-1A.[x@y.z].eking"),
            (Some("docx".into()), Some("eking".into()))
        );
        assert_eq!(split_exts("noext"), (None, None));
    }

    #[test]
    fn detects_full_and_partial_encryption() {
        let d = tempfile::tempdir().unwrap();
        let text = "Quarterly report line, numbers 12345.\n".repeat(4000);
        std::fs::write(d.path().join("ok.txt"), &text).unwrap();
        std::fs::write(
            d.path().join("full.txt.akira"),
            pseudo_random(text.len(), 3),
        )
        .unwrap();
        let mut partial = text.clone().into_bytes();
        partial[..BLOCK * 2].copy_from_slice(&pseudo_random(BLOCK * 2, 4));
        std::fs::write(d.path().join("part.txt.akira"), &partial).unwrap();
        std::fs::write(
            d.path().join("akira_readme.txt"),
            "Your files are encrypted",
        )
        .unwrap();

        let r = scan(d.path(), &Db::builtin(), &ScanOptions::default(), |_, _| {});
        let st = |n: &str| {
            r.affected
                .iter()
                .find(|v| v.path.ends_with(n))
                .map(|v| v.status)
        };
        assert_eq!(st("full.txt.akira"), Some(Status::Encrypted));
        assert_eq!(st("part.txt.akira"), Some(Status::PartiallyEncrypted));
        assert_eq!(
            r.status_counts.get(&Status::Intact).copied().unwrap_or(0),
            2
        );
        assert_eq!(r.candidates[0].family.name, "Akira");
    }
}
