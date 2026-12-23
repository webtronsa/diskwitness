//! Media layer. Everything above this layer reads through [`BlockSource`],
//! so engines behave identically on a live disk, an image file, a rebuilt
//! RAID or a decrypted volume.
//!
//! **Principle 1 — recovery is read-only.** Nothing in this crate can open a
//! source for writing. The only write path in DiskWitness is the journaled repair
//! engine (Phase 2), which lives elsewhere.

pub mod ewf;
pub mod health;
pub mod imaging;
pub mod overlay;
pub mod raid;
pub mod surface;
pub mod vdisk;

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const SECTOR: u64 = 512;

#[derive(Debug, thiserror::Error)]
pub enum MediaError {
    #[error("I/O error at offset {offset}: {source}")]
    Io { offset: u64, source: std::io::Error },
    #[error("read past end of media (offset {offset}, len {len}, size {size})")]
    OutOfRange { offset: u64, len: usize, size: u64 },
}

pub type Result<T> = std::result::Result<T, MediaError>;

/// A random-access, read-only byte source.
pub trait BlockSource: Send + Sync {
    /// Total size in bytes.
    fn size(&self) -> u64;
    /// Read exactly `buf.len()` bytes at `offset`.
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<()>;
    /// Human-readable description (path, device name…).
    fn describe(&self) -> String;

    /// Whether this area can be relied on; see [`overlay::Trust`].
    fn trust(&self, _offset: u64, _len: u64) -> overlay::Trust {
        overlay::Trust::Good
    }

    /// Read up to `len` bytes, truncated at end of media.
    fn read_vec(&self, offset: u64, len: usize) -> Result<Vec<u8>> {
        let size = self.size();
        if offset >= size {
            return Ok(Vec::new());
        }
        let n = len.min((size - offset) as usize);
        let mut v = vec![0u8; n];
        self.read_at(offset, &mut v)?;
        Ok(v)
    }

    /// Like `read_vec`, but an error if the source ends before `len` bytes.
    /// For structures of a known size, so that code may index into them.
    fn read_full(&self, offset: u64, len: usize) -> Result<Vec<u8>> {
        let v = self.read_vec(offset, len)?;
        if v.len() < len {
            return Err(MediaError::OutOfRange {
                offset,
                len,
                size: self.size(),
            });
        }
        Ok(v)
    }
}

/// A file or raw device opened strictly read-only.
///
/// On Windows, raw devices are addressed as `\\.\PhysicalDrive0` or `\\.\C:`
/// (requires an elevated process). On Linux, `/dev/sdX`, `/dev/nvme0n1`.
pub struct FileSource {
    path: PathBuf,
    file: Mutex<File>,
    size: u64,
    /// Raw devices only accept sector-aligned reads (Windows in particular).
    raw: bool,
    inner: Inner,
    /// The last part of the drive that could not be read, start and end.
    #[cfg(target_os = "linux")]
    trouble: Mutex<(u64, u64)>,
    /// Unlocked encrypted volumes, shown decrypted in place.
    overlays: Vec<overlay::Overlay>,
}

/// What reads of the file return.
enum Inner {
    /// Its own bytes.
    Plain,
    /// The disk inside an E01 evidence image.
    Ewf(Box<ewf::EwfImage>),
    /// The array a `.dwraid` file describes.
    Raid(raid::RaidSource),
    /// The disk inside a virtual machine's disk file.
    Virtual(Box<vdisk::VirtualDisk>),
}

/// Alignment used for reads from raw devices: covers 512e and 4Kn drives.
const RAW_ALIGN: u64 = 4096;

impl FileSource {
    /// Open a disk, volume or image. Encrypted volumes unlocked earlier in this
    /// process read as decrypted; see [`overlay`].
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let mut s = Self::open_raw(path)?;
        s.overlays = overlay::for_path(&s.path);
        Ok(s)
    }

    /// Open with exactly these volumes decrypted.
    pub fn open_with(path: impl AsRef<Path>, mut overlays: Vec<overlay::Overlay>) -> Result<Self> {
        let mut s = Self::open_raw(path)?;
        overlays.sort_by_key(|o| o.start);
        s.overlays = overlays;
        Ok(s)
    }

    /// Open without decrypting anything: the bytes really on the disk. The
    /// repair engine must use this, because that is what it writes back to.
    pub fn open_raw(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        let inner = if ewf::is_ewf(&path) {
            let e = ewf::EwfImage::open(&path)
                .map_err(|source| MediaError::Io { offset: 0, source })?;
            Inner::Ewf(Box::new(e))
        } else if raid::is_config(&path) {
            Inner::Raid(raid::RaidConfig::load(&path)?.open()?)
        } else if let Some(v) = Self::open_virtual(&path)? {
            Inner::Virtual(Box::new(v))
        } else {
            Inner::Plain
        };
        // read(true) only: no write, append, truncate or create flags.
        let mut file = OpenOptions::new()
            .read(true)
            .open(&path)
            .map_err(|e| MediaError::Io {
                offset: 0,
                source: e,
            })?;
        let raw = !file.metadata().map(|m| m.is_file()).unwrap_or(false);
        let size = match &inner {
            Inner::Ewf(e) => e.size(),
            Inner::Raid(r) => r.size(),
            Inner::Virtual(v) => v.size(),
            Inner::Plain => Self::detect_size(&mut file)?,
        };
        Ok(Self {
            path,
            file: Mutex::new(file),
            size,
            raw,
            inner,
            #[cfg(target_os = "linux")]
            trouble: Mutex::new((0, 0)),
            overlays: Vec::new(),
        })
    }

    fn open_virtual(path: &Path) -> Result<Option<vdisk::VirtualDisk>> {
        if !path.is_file() {
            return Ok(None);
        }
        vdisk::open(path).map_err(|source| MediaError::Io { offset: 0, source })
    }

    /// The evidence image behind this source, if it is one.
    pub fn evidence(&self) -> Option<&ewf::EwfImage> {
        match &self.inner {
            Inner::Ewf(e) => Some(e),
            _ => None,
        }
    }

    fn detect_size(file: &mut File) -> Result<u64> {
        if let Ok(meta) = file.metadata() {
            if meta.is_file() {
                return Ok(meta.len());
            }
        }
        // Windows cannot seek to the end of a drive or volume; ask for its size.
        #[cfg(windows)]
        if let Some(n) = device_size(file) {
            return Ok(n);
        }
        // Block devices report 0 length in metadata; seek to end instead.
        let end = file.seek(SeekFrom::End(0)).map_err(|e| MediaError::Io {
            offset: 0,
            source: e,
        })?;
        file.seek(SeekFrom::Start(0)).map_err(|e| MediaError::Io {
            offset: 0,
            source: e,
        })?;
        Ok(end)
    }
}

impl BlockSource for FileSource {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        if offset
            .checked_add(buf.len() as u64)
            .is_none_or(|e| e > self.size)
        {
            return Err(MediaError::OutOfRange {
                offset,
                len: buf.len(),
                size: self.size,
            });
        }
        if !self.overlays.is_empty() {
            return overlay::read(&self.overlays, offset, buf, &|o, b| self.read_base(o, b));
        }
        self.read_base(offset, buf)
    }

    fn describe(&self) -> String {
        self.path.display().to_string()
    }

    fn trust(&self, offset: u64, len: u64) -> overlay::Trust {
        overlay::trust(&self.overlays, offset, len)
    }
}

impl FileSource {
    /// Read below any decryption. The caller has checked the bounds.
    fn read_base(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        match &self.inner {
            Inner::Ewf(e) => return BlockSource::read_at(e.as_ref(), offset, buf),
            Inner::Raid(r) => return r.read_at(offset, buf),
            Inner::Virtual(v) => {
                return v
                    .read_at(offset, buf)
                    .map_err(|source| MediaError::Io { offset, source })
            }
            Inner::Plain => {}
        }
        let mut f = self.file.lock().expect("media lock poisoned");
        let aligned =
            offset.is_multiple_of(RAW_ALIGN) && (buf.len() as u64).is_multiple_of(RAW_ALIGN);
        if !self.raw || aligned {
            return self
                .read_file(&mut f, offset, buf)
                .map_err(|e| MediaError::Io { offset, source: e });
        }
        // Bounce through an aligned buffer.
        let start = offset - offset % RAW_ALIGN;
        let end = (offset + buf.len() as u64)
            .div_ceil(RAW_ALIGN)
            .saturating_mul(RAW_ALIGN)
            .min(self.size);
        let mut tmp = vec![0u8; (end - start) as usize];
        self.read_file(&mut f, start, &mut tmp)
            .map_err(|e| MediaError::Io { offset, source: e })?;
        let o = (offset - start) as usize;
        buf.copy_from_slice(&tmp[o..o + buf.len()]);
        Ok(())
    }

    fn read_file(&self, f: &mut File, at: u64, buf: &mut [u8]) -> std::io::Result<()> {
        let mut usual = |buf: &mut [u8]| {
            f.seek(SeekFrom::Start(at))?;
            f.read_exact(buf)
        };
        // Linux reads drives through a cache in pieces of up to 1 MiB or more,
        // and gives up on the whole piece for one bad sector. Near a bad spot,
        // ask the drive itself, so that everything around it is still read.
        #[cfg(target_os = "linux")]
        if self.raw {
            const SMALL: usize = 64 << 10;
            let end = at + buf.len() as u64;
            let mut t = self.trouble.lock().expect("media lock poisoned");
            if buf.len() <= SMALL && at < t.1 && end > t.0 {
                return read_direct(&self.path, at, buf);
            }
            return usual(buf).or_else(|e| {
                // The piece that failed may be larger than what was asked for.
                const PIECE: u64 = 4 << 20;
                *t = (at - at % PIECE, end.next_multiple_of(PIECE));
                if buf.len() <= SMALL {
                    read_direct(&self.path, at, buf)
                } else {
                    Err(e)
                }
            });
        }
        usual(buf)
    }
}

/// The size of a drive, volume or shadow copy, from the device itself.
#[cfg(windows)]
fn device_size(f: &File) -> Option<u64> {
    use std::os::windows::io::AsRawHandle;
    const IOCTL_DISK_GET_LENGTH_INFO: u32 = 0x0007_405C;
    const FSCTL_ALLOW_EXTENDED_DASD_IO: u32 = 0x0009_0083;
    let ask = |code: u32, out: &mut [u8]| {
        let mut n = 0u32;
        let ok = unsafe {
            windows_sys::Win32::System::IO::DeviceIoControl(
                f.as_raw_handle(),
                code,
                std::ptr::null(),
                0,
                out.as_mut_ptr().cast(),
                out.len() as u32,
                &mut n,
                std::ptr::null_mut(),
            )
        };
        ok != 0
    };
    // Let this handle read a volume up to its very end, where NTFS keeps its
    // spare boot sector. Whole drives refuse this and do not need it.
    ask(FSCTL_ALLOW_EXTENDED_DASD_IO, &mut []);
    let mut size = [0; 8];
    ask(IOCTL_DISK_GET_LENGTH_INFO, &mut size).then_some(u64::from_le_bytes(size))
}

/// Read from a drive without the system's cache.
#[cfg(target_os = "linux")]
fn read_direct(path: &Path, at: u64, buf: &mut [u8]) -> std::io::Result<()> {
    use std::os::unix::fs::{FileExt, OpenOptionsExt};
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECT)
        .open(path)?;
    // The memory must be aligned as well.
    let mut b = vec![0u8; buf.len() + RAW_ALIGN as usize];
    let skip = b.as_ptr().align_offset(RAW_ALIGN as usize);
    let b = &mut b[skip..skip + buf.len()];
    f.read_exact_at(b, at)?;
    buf.copy_from_slice(b);
    Ok(())
}

/// An in-memory source, used by tests and by decoded/decrypted layers.
pub struct MemSource {
    pub name: String,
    pub data: Vec<u8>,
}

impl BlockSource for MemSource {
    fn size(&self) -> u64 {
        self.data.len() as u64
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        let end = offset as usize + buf.len();
        if end > self.data.len() {
            return Err(MediaError::OutOfRange {
                offset,
                len: buf.len(),
                size: self.size(),
            });
        }
        buf.copy_from_slice(&self.data[offset as usize..end]);
        Ok(())
    }
    fn describe(&self) -> String {
        self.name.clone()
    }
}

/// A window onto part of another source (a partition, a tape file…).
pub struct SliceSource<'a> {
    pub inner: &'a dyn BlockSource,
    pub start: u64,
    pub len: u64,
}

impl BlockSource for SliceSource<'_> {
    fn size(&self) -> u64 {
        self.len
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        if offset + buf.len() as u64 > self.len {
            return Err(MediaError::OutOfRange {
                offset,
                len: buf.len(),
                size: self.len,
            });
        }
        self.inner.read_at(self.start + offset, buf)
    }
    fn describe(&self) -> String {
        format!("{}[{}+{}]", self.inner.describe(), self.start, self.len)
    }
    fn trust(&self, offset: u64, len: u64) -> overlay::Trust {
        self.inner.trust(self.start.saturating_add(offset), len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn file_source_reads_and_bounds_checks() {
        let mut t = tempfile::NamedTempFile::new().unwrap();
        t.write_all(b"hello opendata").unwrap();
        let s = FileSource::open(t.path()).unwrap();
        assert_eq!(s.size(), 14);
        let mut b = [0u8; 5];
        s.read_at(6, &mut b).unwrap();
        assert_eq!(&b, b"opend");
        assert!(s.read_at(12, &mut b).is_err());
        assert_eq!(s.read_vec(10, 100).unwrap(), b"data");
    }

    #[test]
    fn slice_source_is_offset() {
        let m = MemSource {
            name: "m".into(),
            data: (0u8..100).collect(),
        };
        let s = SliceSource {
            inner: &m,
            start: 10,
            len: 20,
        };
        assert_eq!(s.read_vec(0, 3).unwrap(), vec![10, 11, 12]);
        assert!(s.read_vec(18, 5).unwrap().len() == 2);
        assert!(s.read_full(18, 5).is_err());
        assert_eq!(s.read_full(18, 2).unwrap().len(), 2);
    }
}
