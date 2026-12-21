//! Partial-encryption salvage.
//!
//! Fast ransomware rarely encrypts whole files: it encrypts the first block,
//! or N bytes every M, then appends a key blob. Everything it skipped is
//! still plaintext. This module maps a file block by block, writes out the
//! intact regions, and carves embedded files (photos inside a VM disk,
//! documents inside a backup, pages of a database) that sit entirely inside
//! intact regions. Carvers validate structure, so anything touched by the
//! cipher is rejected rather than returned broken.

use crate::entropy::{classify, BlockClass, BLOCK};
use rx_media::{BlockSource, FileSource};
use serde::Serialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize)]
pub struct Run {
    pub offset: u64,
    pub len: u64,
    pub class: BlockClass,
}

/// Full block map, with neighbouring blocks of the same kind merged.
/// `Plain`, `Compressed` and `Zero` are all treated as intact.
pub fn block_map(src: &dyn BlockSource) -> anyhow::Result<Vec<Run>> {
    let mut runs: Vec<Run> = Vec::new();
    let mut off = 0u64;
    let size = src.size();
    while off < size {
        let b = src.read_vec(off, BLOCK)?;
        let c = classify(&b);
        match runs.last_mut() {
            Some(r) if r.class == c => r.len += b.len() as u64,
            _ => runs.push(Run {
                offset: off,
                len: b.len() as u64,
                class: c,
            }),
        }
        off += b.len() as u64;
    }
    Ok(runs)
}

#[derive(Debug, Serialize)]
pub struct SalvageResult {
    pub source: PathBuf,
    pub size: u64,
    pub encrypted_bytes: u64,
    pub intact_bytes: u64,
    pub runs: Vec<Run>,
    pub carved: Vec<PathBuf>,
    pub regions: Vec<PathBuf>,
}

impl SalvageResult {
    pub fn intact_ratio(&self) -> f64 {
        if self.size == 0 {
            0.0
        } else {
            self.intact_bytes as f64 / self.size as f64
        }
    }
}

/// Salvage one file into `out_dir`. `min_region` is the smallest intact run
/// worth writing out as a region file.
pub fn salvage_file(path: &Path, out_dir: &Path, min_region: u64) -> anyhow::Result<SalvageResult> {
    let src = FileSource::open(path)?;
    let runs = block_map(&src)?;
    let encrypted_bytes: u64 = runs
        .iter()
        .filter(|r| r.class == BlockClass::Encrypted)
        .map(|r| r.len)
        .sum();
    let stem = path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".into());
    std::fs::create_dir_all(out_dir)?;

    // 1. Carve embedded/whole files with byte alignment.
    let carvers = rx_carve::default_carvers();
    let opts = rx_carve::ScanOptions {
        align: 1,
        skip_hits: true,
        ..Default::default()
    };
    let hits = rx_carve::scan(&src, &carvers, &opts, |_| {}, |_| {});
    let mut carved = Vec::new();
    for h in hits.iter().filter(|h| h.len >= 64) {
        let out = out_dir.join(format!("{stem}.carved-{:010x}.{}", h.offset, h.ext));
        std::fs::write(&out, src.read_vec(h.offset, h.len as usize)?)?;
        carved.push(out);
    }

    // 2. Write intact regions (merging Plain/Compressed/Zero neighbours).
    let mut regions = Vec::new();
    let mut i = 0;
    while i < runs.len() {
        if runs[i].class == BlockClass::Encrypted {
            i += 1;
            continue;
        }
        let start = runs[i].offset;
        let mut end = start + runs[i].len;
        let mut j = i + 1;
        while j < runs.len() && runs[j].class != BlockClass::Encrypted {
            end = runs[j].offset + runs[j].len;
            j += 1;
        }
        // Skip a region that's the whole file (nothing was encrypted).
        if end - start >= min_region && !(start == 0 && end == src.size()) {
            let out = out_dir.join(format!("{stem}.intact-{start:010x}-{end:010x}.bin"));
            let mut w = std::fs::File::create(&out)?;
            let mut o = start;
            while o < end {
                let b = src.read_vec(o, ((end - o) as usize).min(1 << 20))?;
                std::io::Write::write_all(&mut w, &b)?;
                o += b.len() as u64;
            }
            regions.push(out);
        }
        i = j;
    }

    Ok(SalvageResult {
        source: path.to_path_buf(),
        size: src.size(),
        intact_bytes: src.size() - encrypted_bytes,
        encrypted_bytes,
        runs,
        carved,
        regions,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entropy::pseudo_random;

    #[test]
    fn recovers_png_after_encrypted_head() {
        // Simulated VM disk: encrypted first 64 KiB, then a PNG, then text.
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        for (ty, data) in [
            (&b"IHDR"[..], &[0u8, 0, 0, 1, 0, 0, 0, 1, 8, 0, 0, 0, 0][..]),
            (
                &b"tEXt"[..],
                &b"Comment\0salvaged from a partly encrypted disk"[..],
            ),
            (&b"IEND"[..], &[0u8; 0][..]),
        ] {
            png.extend((data.len() as u32).to_be_bytes());
            png.extend_from_slice(ty);
            png.extend_from_slice(data);
            let mut c = ty.to_vec();
            c.extend_from_slice(data);
            png.extend(crc32fast_hash(&c).to_be_bytes());
        }
        let mut f = pseudo_random(65536, 9);
        f.extend(&png);
        f.extend("log line\n".repeat(20000).as_bytes());

        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("server.vmdk.play");
        std::fs::write(&p, &f).unwrap();
        let r = salvage_file(&p, &d.path().join("out"), 4096).unwrap();
        assert!(r.encrypted_bytes >= 65536 - BLOCK as u64);
        assert_eq!(r.carved.len(), 1);
        assert_eq!(std::fs::read(&r.carved[0]).unwrap(), png);
        assert!(!r.regions.is_empty());
    }

    // Small local CRC so the test doesn't need another dev-dependency.
    fn crc32fast_hash(d: &[u8]) -> u32 {
        let mut c = 0xFFFF_FFFFu32;
        for &b in d {
            c ^= b as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 {
                    (c >> 1) ^ 0xEDB8_8320
                } else {
                    c >> 1
                };
            }
        }
        !c
    }
}
