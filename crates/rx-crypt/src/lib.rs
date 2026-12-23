//! Encrypted volumes, opened with the owner's own password or key. Unlocking
//! happens in memory: the drive is never written to, and keys are never saved.

pub mod bitlocker;
mod cipher;
pub mod filevault;
pub mod luks;

pub use bitlocker::{Protector, Secret};

use anyhow::Result;
use rx_media::overlay::{attach, Decrypt, Overlay};
use rx_media::{BlockSource, FileSource, SliceSource};
use serde::Serialize;
use std::path::Path;
use std::sync::Arc;

/// An encrypted volume found on a disk or image.
#[derive(Debug, Clone, Serialize)]
pub struct Locked {
    /// BitLocker, LUKS or FileVault.
    pub kind: &'static str,
    pub offset: u64,
    pub length: u64,
    pub label: String,
    pub method: String,
    pub protectors: Vec<Protector>,
    /// IDs Windows shows beside the matching recovery keys.
    pub recovery_ids: Vec<String>,
    pub error: Option<String>,
}

#[derive(Clone, Copy)]
enum Kind {
    BitLocker,
    Luks,
    FileVault,
}

/// What encrypts the volume in this area, if anything.
fn kind(src: &FileSource, start: u64, len: u64) -> Option<Kind> {
    let vol = SliceSource {
        inner: src,
        start,
        len,
    };
    let h = vol.read_full(0, 512).ok()?;
    if bitlocker::detect(&h) {
        Some(Kind::BitLocker)
    } else if luks::detect(&h) {
        Some(Kind::Luks)
    } else {
        filevault::detect(&vol).then_some(Kind::FileVault)
    }
}

fn areas(src: &FileSource) -> Vec<(u64, u64, Kind)> {
    if let Some(k) = kind(src, 0, src.size()) {
        return vec![(0, src.size(), k)];
    }
    rx_partition::volumes(src)
        .map(|t| t.partitions)
        .unwrap_or_default()
        .iter()
        .filter(|p| p.offset() < src.size())
        .filter_map(|p| {
            let len = p.len().min(src.size() - p.offset());
            Some((p.offset(), len, kind(src, p.offset(), len)?))
        })
        .collect()
}

/// Encrypted volumes on `path`, whether or not they are already unlocked.
pub fn find(path: &Path) -> Result<Vec<Locked>> {
    let src = FileSource::open_raw(path)?;
    Ok(areas(&src)
        .into_iter()
        .map(|(offset, length, kind)| {
            let vol = SliceSource {
                inner: &src,
                start: offset,
                len: length,
            };
            let mut l = Locked {
                kind: match kind {
                    Kind::BitLocker => "BitLocker",
                    Kind::Luks => "LUKS",
                    Kind::FileVault => "FileVault",
                },
                offset,
                length,
                label: String::new(),
                method: String::new(),
                protectors: vec![],
                recovery_ids: vec![],
                error: None,
            };
            match kind {
                Kind::Luks => match luks::Volume::open(&vol) {
                    Ok(v) => {
                        l.method = v.method();
                        l.label = if v.label.is_empty() { v.uuid } else { v.label };
                        l.protectors = vec![Protector::Passphrase];
                    }
                    Err(e) => l.error = Some(format!("{e:#}")),
                },
                Kind::BitLocker => match bitlocker::Volume::open(&vol) {
                    Ok(v) => {
                        l.label = v.label;
                        l.method = v.method.into();
                        l.protectors = v.protectors;
                        l.recovery_ids = v.recovery_ids;
                    }
                    Err(e) => l.error = Some(format!("{e:#}")),
                },
                Kind::FileVault => match filevault::Volume::open(&vol) {
                    Ok(v) => {
                        l.label = v.label();
                        l.method = "APFS encryption (AES-XTS 128 bit)".into();
                        l.protectors = v.protectors();
                        l.error = v.problem();
                    }
                    Err(e) => l.error = Some(format!("{e:#}")),
                },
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
        .map(|(start, len, kind)| {
            let vol = SliceSource {
                inner: &src,
                start,
                len,
            };
            let open = || -> Result<Arc<dyn Decrypt>> {
                let v: Arc<dyn Decrypt> = match kind {
                    Kind::Luks => Arc::new(luks::Volume::open(&vol)?.unlock(&vol, secret)?),
                    Kind::BitLocker => Arc::new(bitlocker::Volume::open(&vol)?.unlock(secret)?),
                    Kind::FileVault => {
                        Arc::new(filevault::Volume::open(&vol)?.unlock(&vol, secret)?)
                    }
                };
                Ok(v)
            };
            let r = open().map(|volume| attach(path, Overlay { start, len, volume }));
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
