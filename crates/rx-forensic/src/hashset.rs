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

#[derive(Debug, Clone, serde::Serialize)]
pub struct Row {
    pub flagged: bool,
    pub path: String,
    pub deleted: bool,
    #[serde(flatten)]
    pub digests: Digests,
}

#[derive(Debug, Default, serde::Serialize)]
pub struct Checked {
    /// Flagged files first, then files on neither list.
    pub rows: Vec<Row>,
    pub flagged: usize,
    pub known: usize,
    /// Files that could not be read, so were not compared.
    pub failed: Vec<String>,
    pub cancelled: bool,
}

/// Hash every file in a folder, or every live and deleted file on a disk or
/// image, and compare with the lists. `progress` gets (stage, done, total)
/// and returns false to stop.
pub fn check(
    source: &Path,
    flag: Option<&HashSetList>,
    ignore: Option<&HashSetList>,
    mut progress: impl FnMut(&str, u64, u64) -> bool,
) -> Result<Checked> {
    let mut out = Checked::default();
    let add = |out: &mut Checked, path: String, deleted: bool, d: Digests| {
        let flagged = flag.is_some_and(|f| f.contains(&d));
        if !flagged && ignore.is_some_and(|i| i.contains(&d)) {
            out.known += 1;
            return;
        }
        out.flagged += flagged as usize;
        out.rows.push(Row {
            flagged,
            path,
            deleted,
            digests: d,
        });
    };
    if source.is_dir() {
        for (n, e) in walkdir::WalkDir::new(source).into_iter().enumerate() {
            if !progress("files", n as u64, 0) {
                out.cancelled = true;
                break;
            }
            match e {
                Ok(e) if e.file_type().is_file() => {
                    let p = e.path().display().to_string();
                    match std::fs::File::open(e.path()).and_then(hash_reader) {
                        Ok(d) => add(&mut out, p, false, d),
                        Err(_) => out.failed.push(p),
                    }
                }
                Ok(_) => {}
                Err(e) => out.failed.push(e.to_string()),
            }
        }
    } else {
        let src = rx_media::FileSource::open(source)?;
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let opts = rx_fs::undelete::Options {
            include_live: true,
            cancel: Some(stop.clone()),
        };
        let r = rx_fs::undelete::scan_source(&src, &opts, &mut |s, d, t| {
            if !progress(s, d, t) {
                stop.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        });
        if r.cancelled {
            out.cancelled = true;
            return Ok(out);
        }
        if r.volumes.is_empty() {
            bail!("no supported filesystem found");
        }
        for v in &r.volumes {
            if let Some(e) = &v.error {
                out.failed.push(format!("volume at {}: {e}", v.offset));
            }
        }
        let files: Vec<_> = r.entries.iter().filter(|e| !e.is_dir).collect();
        for (n, e) in files.iter().enumerate() {
            if !progress("hashing", n as u64, files.len() as u64) {
                out.cancelled = true;
                break;
            }
            let mut h = Hasher::default();
            match rx_fs::undelete::recover(&src, e, &mut h) {
                Ok(_) => add(&mut out, e.path.clone(), e.deleted, h.finish()),
                Err(_) => out.failed.push(e.path.clone()),
            }
        }
    }
    out.rows
        .sort_by(|a, b| (!a.flagged, &a.path).cmp(&(!b.flagged, &b.path)));
    Ok(out)
}

pub fn write_csv(c: &Checked, mut w: impl Write) -> std::io::Result<()> {
    writeln!(w, "status,state,md5,sha1,sha256,path")?;
    for r in &c.rows {
        let d = &r.digests;
        writeln!(
            w,
            "{},{},{},{},{},{}",
            if r.flagged { "FLAGGED" } else { "unknown" },
            if r.deleted { "deleted" } else { "live" },
            d.md5,
            d.sha1,
            d.sha256,
            crate::csv(&r.path)
        )?;
    }
    Ok(())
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
