//! Encrypted volumes, opened with the owner's own password or key. Unlocking
//! happens in memory: the drive is never written to, and keys are never saved.

pub mod bitlocker;
mod cipher;

pub use bitlocker::{Protector, Secret};

use anyhow::Result;
use rx_media::overlay::{attach, Overlay};
use rx_media::{BlockSource, FileSource, SliceSource};
use serde::Serialize;
use std::path::Path;
use std::sync::Arc;

/// A BitLocker volume found on a disk or image.
#[derive(Debug, Clone, Serialize)]
pub struct Locked {
    pub offset: u64,
    pub length: u64,
    pub label: String,
    pub method: String,
    pub protectors: Vec<Protector>,
    /// IDs Windows shows beside the matching recovery keys.
    pub recovery_ids: Vec<String>,
    pub error: Option<String>,
}

fn areas(src: &FileSource) -> Vec<(u64, u64)> {
    let is = |o: u64| src.read_vec(o, 512).is_ok_and(|h| bitlocker::detect(&h));
    if is(0) {
        return vec![(0, src.size())];
    }
    rx_partition::read_table(src)
        .map(|t| t.partitions)
        .unwrap_or_default()
        .iter()
        .filter(|p| p.offset() < src.size() && is(p.offset()))
        .map(|p| (p.offset(), p.len().min(src.size() - p.offset())))
        .collect()
}

/// Encrypted volumes on `path`, whether or not they are already unlocked.
pub fn find(path: &Path) -> Result<Vec<Locked>> {
    let src = FileSource::open_raw(path)?;
    Ok(areas(&src)
        .into_iter()
        .map(|(offset, length)| {
            let vol = SliceSource {
                inner: &src,
                start: offset,
                len: length,
            };
            let mut l = Locked {
                offset,
                length,
                label: String::new(),
                method: String::new(),
                protectors: vec![],
                recovery_ids: vec![],
                error: None,
            };
            match bitlocker::Volume::open(&vol) {
                Ok(v) => {
                    l.label = v.label;
                    l.method = v.method.into();
                    l.protectors = v.protectors;
                    l.recovery_ids = v.recovery_ids;
                }
                Err(e) => l.error = Some(format!("{e:#}")),
            }
            l
        })
        .collect())
}

/// Unlock every volume on `path` that `secret` fits. From then on, opening
/// `path` in this process shows them decrypted. Returns (offset, result).
pub fn unlock(path: &Path, secret: Option<&Secret>) -> Result<Vec<(u64, Result<()>)>> {
    let src = FileSource::open_raw(path)?;
    Ok(areas(&src)
        .into_iter()
        .map(|(start, len)| {
            let vol = SliceSource {
                inner: &src,
                start,
                len,
            };
            let r = bitlocker::Volume::open(&vol)
                .and_then(|v| v.unlock(secret))
                .map(|u| {
                    attach(
                        path,
                        Overlay {
                            start,
                            len,
                            volume: Arc::new(u),
                        },
                    )
                });
            (start, r)
        })
        .collect())
}

/// Read a key file, or the password or recovery key stored in a text file.
pub fn read_secret(b: Vec<u8>) -> Secret {
    match std::str::from_utf8(&b) {
        Ok(t) if !b.contains(&0) => Secret::Text(t.trim_end_matches(['\r', '\n']).to_string()),
        _ => Secret::KeyFile(b),
    }
}
