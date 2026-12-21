//! Evidence-grade output (Principle 4). Every recovered item carries its
//! source offset, SHA-256 and BLAKE3 hashes and the method that produced it.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Hashes {
    pub sha256: String,
    pub blake3: String,
}

pub fn hash_bytes(data: &[u8]) -> Hashes {
    Hashes {
        sha256: hex::encode(Sha256::digest(data)),
        blake3: blake3::hash(data).to_hex().to_string(),
    }
}

pub fn hash_reader(mut r: impl Read) -> std::io::Result<(Hashes, u64)> {
    let mut s = Sha256::new();
    let mut b = blake3::Hasher::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut total = 0u64;
    loop {
        let n = r.read(&mut buf)?;
        if n == 0 {
            break;
        }
        s.update(&buf[..n]);
        b.update(&buf[..n]);
        total += n as u64;
    }
    Ok((
        Hashes {
            sha256: hex::encode(s.finalize()),
            blake3: b.finalize().to_hex().to_string(),
        },
        total,
    ))
}

pub fn hash_file(p: &Path) -> std::io::Result<(Hashes, u64)> {
    hash_reader(std::fs::File::open(p)?)
}

/// How an item was recovered.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum Method {
    Carved {
        signature: String,
        validated: bool,
    },
    RecycleBin {
        original_path: String,
    },
    Undeleted {
        filesystem: String,
        original_path: String,
        /// Share of the file's clusters still unallocated when recovered (0-100).
        intact_percent: u8,
    },
    ShadowCopy {
        snapshot: String,
    },
    RansomSalvage {
        technique: String,
    },
    Decrypted {
        decryptor: String,
    },
    Image,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecoveredItem {
    pub output_path: String,
    pub source: String,
    pub source_offset: Option<u64>,
    pub length: u64,
    pub hashes: Hashes,
    pub method: Method,
    /// Set when an AI model contributed to the result (Principle 3).
    #[serde(default)]
    pub ai_assisted: bool,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Report {
    pub tool: String,
    pub version: String,
    pub items: Vec<RecoveredItem>,
}

impl Report {
    pub fn new() -> Self {
        Self {
            tool: "DiskWitness".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            items: vec![],
        }
    }
    pub fn write_json(&self, p: &Path) -> anyhow::Result<()> {
        std::fs::write(p, serde_json::to_vec_pretty(self)?)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn known_hashes() {
        let h = hash_bytes(b"abc");
        assert_eq!(
            h.sha256,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            h.blake3,
            "6437b3ac38465133ffb63b75273a8db548c558465d79db03fd359c6cd5bd9d85"
        );
        let (h2, n) = hash_reader(&b"abc"[..]).unwrap();
        assert_eq!((h2, n), (h, 3));
    }
}
