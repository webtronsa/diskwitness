//! Known-file hash sets. A list may hold MD5, SHA-1 or SHA-256 values, one or
//! more per line, in plain text or CSV (the common export formats, including
//! NSRL text files). A match means identical content, whatever the file name.

use anyhow::{bail, Context, Result};
use md5::Md5;
use sha1::{Digest, Sha1};
use sha2::Sha256;
use std::collections::HashSet;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;

/// Computes MD5, SHA-1 and SHA-256 of what is written to it.
#[derive(Default)]
pub struct Hasher {
    md5: Md5,
    sha1: Sha1,
    sha256: Sha256,
    pub len: u64,
}

impl Write for Hasher {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.md5.update(b);
        self.sha1.update(b);
        self.sha256.update(b);
        self.len += b.len() as u64;
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Digests {
    pub md5: String,
    pub sha1: String,
    pub sha256: String,
}

impl Hasher {
    pub fn finish(self) -> Digests {
        Digests {
            md5: hex::encode(self.md5.finalize()),
            sha1: hex::encode(self.sha1.finalize()),
            sha256: hex::encode(self.sha256.finalize()),
        }
    }
}

pub fn hash_reader(mut r: impl Read) -> std::io::Result<Digests> {
    let mut h = Hasher::default();
    std::io::copy(&mut r, &mut h)?;
    Ok(h.finish())
}

#[derive(Default)]
pub struct HashSetList {
    md5: HashSet<[u8; 16]>,
    sha1: HashSet<[u8; 20]>,
    sha256: HashSet<[u8; 32]>,
}

impl HashSetList {
    pub fn load(path: &Path) -> Result<Self> {
        let f = std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
        let mut s = Self::default();
        for line in BufReader::new(f).split(b'\n') {
            for t in line?.split(|c| !c.is_ascii_alphanumeric()) {
                match t.len() {
                    32 => drop(decode(t).map(|h| s.md5.insert(h))),
                    40 => drop(decode(t).map(|h| s.sha1.insert(h))),
                    64 => drop(decode(t).map(|h| s.sha256.insert(h))),
                    _ => {}
                }
            }
        }
        if s.is_empty() {
            bail!("{} holds no MD5, SHA-1 or SHA-256 values", path.display());
        }
        Ok(s)
    }

    pub fn len(&self) -> usize {
        self.md5.len() + self.sha1.len() + self.sha256.len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn contains(&self, d: &Digests) -> bool {
        decode(d.sha256.as_bytes()).is_some_and(|h| self.sha256.contains(&h))
            || decode(d.sha1.as_bytes()).is_some_and(|h| self.sha1.contains(&h))
            || decode(d.md5.as_bytes()).is_some_and(|h| self.md5.contains(&h))
    }
}

fn decode<const N: usize>(t: &[u8]) -> Option<[u8; N]> {
    let mut a = [0u8; N];
    hex::decode_to_slice(t, &mut a).ok().map(|_| a)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_any_algorithm() {
        let d = hash_reader(&b"abc"[..]).unwrap();
        assert_eq!(d.md5, "900150983cd24fb0d6963f7d28e17f72");
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("set.csv");
        for h in [&d.md5, &d.sha1, &d.sha256] {
            std::fs::write(&p, format!("\"name\",\"{}\",3\r\n", h.to_uppercase())).unwrap();
            assert!(HashSetList::load(&p).unwrap().contains(&d));
        }
        std::fs::write(&p, "nothing here\n").unwrap();
        assert!(HashSetList::load(&p).is_err());
    }
}
