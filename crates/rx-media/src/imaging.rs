//! Bad-sector-aware imaging with resume (Principle 2 — image first).
//!
//! Pass 1 reads large blocks. When a block fails, it is re-read sector by
//! sector; sectors that still fail are zero-filled in the image and recorded
//! in the map file. The map is saved after every block, so an interrupted run
//! resumes where it stopped and a failing drive is read only once.

use crate::{BlockSource, SECTOR};
use serde::{Deserialize, Serialize};
use std::fs::OpenOptions;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ImageMap {
    pub source: String,
    pub size: u64,
    /// Everything below this offset has been attempted.
    pub next_offset: u64,
    /// Byte ranges `(offset, len)` that could not be read and were zero-filled.
    pub bad: Vec<(u64, u64)>,
    pub good_bytes: u64,
}

impl ImageMap {
    pub fn bad_bytes(&self) -> u64 {
        self.bad.iter().map(|r| r.1).sum()
    }
    pub fn complete(&self) -> bool {
        self.next_offset >= self.size
    }
    fn push_bad(&mut self, off: u64, len: u64) {
        if let Some(last) = self.bad.last_mut() {
            if last.0 + last.1 == off {
                last.1 += len;
                return;
            }
        }
        self.bad.push((off, len));
    }
}

pub struct ImagingOptions {
    pub block_size: usize,
    pub sector_retries: u32,
    /// Set to stop the operation early (GUI Stop button).
    pub cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

impl Default for ImagingOptions {
    fn default() -> Self {
        Self {
            block_size: 1 << 20,
            sector_retries: 1,
            cancel: None,
        }
    }
}

/// Image `src` into `dest`, keeping progress in `map_path`.
/// `progress` is called after each block with the current map.
pub fn image(
    src: &dyn BlockSource,
    dest: &Path,
    map_path: &Path,
    opts: &ImagingOptions,
    mut progress: impl FnMut(&ImageMap),
) -> anyhow::Result<ImageMap> {
    let fresh = || ImageMap {
        source: src.describe(),
        size: src.size(),
        ..Default::default()
    };
    let mut map: ImageMap = match std::fs::read(map_path) {
        Ok(b) => serde_json::from_slice(&b)?,
        Err(_) => fresh(),
    };
    anyhow::ensure!(
        map.size == src.size(),
        "map file belongs to a source of a different size"
    );
    if map.next_offset > 0 {
        if std::fs::metadata(dest).map_or(0, |m| m.len()) != map.size {
            // The image it describes is gone: going on would leave zeros.
            map = fresh();
        } else {
            anyhow::ensure!(
                same_start(src, dest, &map),
                "{} already holds part of a different drive; choose another file name",
                dest.display()
            );
        }
    }

    let mut out = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(dest)?;
    out.set_len(src.size())?;
    let bs = opts.block_size.max(SECTOR as usize);
    let mut buf = vec![0u8; bs];

    while map.next_offset < map.size {
        if opts
            .cancel
            .as_ref()
            .is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed))
        {
            break;
        }
        let off = map.next_offset;
        let n = bs.min((map.size - off) as usize);
        let chunk = &mut buf[..n];
        if src.read_at(off, chunk).is_ok() {
            write_at(&mut out, off, chunk)?;
            map.good_bytes += n as u64;
        } else {
            // Fall back to sector-by-sector around the error.
            let mut s = 0usize;
            while s < n {
                let sl = (SECTOR as usize).min(n - s);
                let sec = &mut chunk[s..s + sl];
                let mut ok = false;
                for _ in 0..=opts.sector_retries {
                    if src.read_at(off + s as u64, sec).is_ok() {
                        ok = true;
                        break;
                    }
                }
                if ok {
                    map.good_bytes += sl as u64;
                } else {
                    sec.fill(0);
                    map.push_bad(off + s as u64, sl as u64);
                }
                write_at(&mut out, off + s as u64, sec)?;
                s += sl;
            }
        }
        map.next_offset = off + n as u64;
        save_map(map_path, &map)?;
        progress(&map);
    }
    out.flush()?;
    Ok(map)
}

/// Does the image begin with the same data as the source? The first sectors
/// hold a disk's identity. An unreadable start settles nothing.
fn same_start(src: &dyn BlockSource, dest: &Path, map: &ImageMap) -> bool {
    let n = map.next_offset.min(4096);
    if map.bad.iter().any(|r| r.0 < n) {
        return true;
    }
    let (mut a, mut b) = (vec![0; n as usize], vec![0; n as usize]);
    if src.read_at(0, &mut a).is_err() {
        return true;
    }
    std::fs::File::open(dest)
        .and_then(|mut f| f.read_exact(&mut b))
        .is_ok()
        && a == b
}

fn write_at(f: &mut std::fs::File, off: u64, data: &[u8]) -> std::io::Result<()> {
    f.seek(SeekFrom::Start(off))?;
    f.write_all(data)
}

fn save_map(path: &Path, map: &ImageMap) -> anyhow::Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(map)?)?;
    std::fs::rename(tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MediaError, MemSource};

    /// A source with one unreadable sector.
    struct Flaky(MemSource, u64);
    impl BlockSource for Flaky {
        fn size(&self) -> u64 {
            self.0.size()
        }
        fn read_at(&self, o: u64, b: &mut [u8]) -> crate::Result<()> {
            if o <= self.1 && self.1 < o + b.len() as u64 {
                return Err(MediaError::Io {
                    offset: o,
                    source: std::io::Error::other("bad"),
                });
            }
            self.0.read_at(o, b)
        }
        fn describe(&self) -> String {
            "flaky".into()
        }
    }

    #[test]
    fn images_around_bad_sector() {
        let data: Vec<u8> = (0..8192u32).map(|i| (i % 251) as u8 + 1).collect();
        let src = Flaky(
            MemSource {
                name: "x".into(),
                data: data.clone(),
            },
            1024,
        );
        let dir = tempfile::tempdir().unwrap();
        let img = dir.path().join("a.img");
        let map = dir.path().join("a.map");
        let opts = ImagingOptions {
            block_size: 4096,
            sector_retries: 0,
            ..Default::default()
        };
        let m = image(&src, &img, &map, &opts, |_| {}).unwrap();
        assert!(m.complete());
        assert_eq!(m.bad, vec![(1024, 512)]);
        let out = std::fs::read(&img).unwrap();
        assert_eq!(&out[..1024], &data[..1024]);
        assert!(out[1024..1536].iter().all(|&b| b == 0));
        assert_eq!(&out[1536..], &data[1536..]);
    }

    #[test]
    fn stale_progress_is_not_trusted() {
        let mem = |x: u8| MemSource {
            name: "x".into(),
            data: vec![x; 8192],
        };
        let dir = tempfile::tempdir().unwrap();
        let (img, map) = (dir.path().join("a.img"), dir.path().join("a.map"));
        let opts = ImagingOptions {
            block_size: 4096,
            ..Default::default()
        };
        image(&mem(7), &img, &map, &opts, |_| {}).unwrap();
        // The image was deleted, but not the record of it.
        std::fs::remove_file(&img).unwrap();
        image(&mem(7), &img, &map, &opts, |_| {}).unwrap();
        assert_eq!(std::fs::read(&img).unwrap(), vec![7; 8192]);
        // Another drive of the same size, into the same file.
        assert!(image(&mem(8), &img, &map, &opts, |_| {}).is_err());
        assert_eq!(std::fs::read(&img).unwrap(), vec![7; 8192]);
    }
}
