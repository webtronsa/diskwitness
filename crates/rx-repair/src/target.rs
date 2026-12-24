//! A disk, device or image opened for writing. Only [`crate::apply`] and
//! [`crate::undo`] open one.
//!
//! On Windows, sectors inside a mounted volume cannot be written while the
//! volume is mounted. Before writing to a physical drive, every volume whose
//! extents overlap a write is locked and dismounted; when the target is a
//! volume itself (`\\.\E:`), that volume is locked through the same handle.
//! Windows remounts the volumes after the handles close.

use anyhow::{bail, Context, Result};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
#[cfg(target_os = "linux")]
use std::path::PathBuf;
use std::sync::Mutex;

pub struct Target {
    file: Mutex<File>,
    size: u64,
    #[cfg(windows)]
    _locks: Vec<win::Locked>,
}

impl Target {
    /// Open for writing. `ranges` are the (offset, len) pairs that will be
    /// written, used to lock exactly the volumes involved.
    pub fn open(path: &str, ranges: &[(u64, u64)]) -> Result<Self> {
        Self::open_as(path, ranges, false)
    }

    /// Open a whole disk or image for changing its layout. Refused while
    /// anything on it is in use; nothing on it can be mounted until this is
    /// dropped.
    pub fn open_exclusive(path: &str) -> Result<Self> {
        Self::open_as(path, &[(0, u64::MAX / 2)], true)
    }

    fn open_as(path: &str, ranges: &[(u64, u64)], whole: bool) -> Result<Self> {
        // Offsets in an E01 refer to the disk inside it, and evidence must not change.
        if rx_media::ewf::is_ewf(std::path::Path::new(path)) {
            bail!("{path} is an E01 evidence image and is never written to; repair a raw copy instead");
        }
        if rx_media::raid::is_config(std::path::Path::new(path)) {
            bail!("{path} describes a rebuilt array, which is read-only; save it as one image and repair that instead");
        }
        if rx_media::vdisk::is_virtual(std::path::Path::new(path)) {
            bail!("{path} is a virtual machine disk, which is read-only here; save it as a plain image and repair that instead");
        }
        let mut options = OpenOptions::new();
        options.read(true).write(true);
        if whole {
            whole_disk(path, &mut options)?;
        }
        let mut file = options.open(path).with_context(|| {
            format!("opening {path} for writing (administrator/root rights are needed for drives)")
        })?;
        let size = match file.metadata() {
            Ok(m) if m.is_file() => m.len(),
            _ => {
                // Windows drives do not know their end; they are asked below.
                let end = match file.seek(SeekFrom::End(0)) {
                    Err(_) if cfg!(windows) => 0,
                    end => end?,
                };
                file.seek(SeekFrom::Start(0))?;
                end
            }
        };
        if whole {
            let is_file = file.metadata().is_ok_and(|m| m.is_file());
            if is_file && file.try_lock().is_err() {
                bail!("{path} is being used by another program");
            }
            if !is_file && sector_size(&file) != Some(512) {
                bail!("this drive does not use 512-byte sectors; changing its partitions is not supported yet");
            }
        }
        #[cfg(windows)]
        let locks = win::prepare(path, &file, ranges, whole)?;
        #[cfg(not(windows))]
        let _ = ranges;
        let size = if size == 0 {
            win_size(&file).unwrap_or(0)
        } else {
            size
        };
        if size == 0 {
            bail!("could not determine the size of {path}");
        }
        Ok(Self {
            file: Mutex::new(file),
            size,
            #[cfg(windows)]
            _locks: locks,
        })
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn read(&self, offset: u64, len: usize) -> Result<Vec<u8>> {
        if offset + len as u64 > self.size {
            bail!("read past the end of the disk");
        }
        let mut f = self.file.lock().unwrap();
        f.seek(SeekFrom::Start(offset))?;
        let mut b = vec![0u8; len];
        f.read_exact(&mut b)
            .with_context(|| format!("reading {len} bytes at {offset}"))?;
        Ok(b)
    }

    pub fn write(&self, offset: u64, data: &[u8]) -> Result<()> {
        if offset + data.len() as u64 > self.size {
            bail!("write past the end of the disk");
        }
        if !offset.is_multiple_of(512) || !data.len().is_multiple_of(512) {
            bail!("unaligned write refused");
        }
        let mut f = self.file.lock().unwrap();
        f.seek(SeekFrom::Start(offset))?;
        f.write_all(data)
            .with_context(|| format!("writing {} bytes at {offset}", data.len()))?;
        Ok(())
    }

    pub fn flush(&self) -> Result<()> {
        let mut f = self.file.lock().unwrap();
        f.flush()?;
        // Images: make sure data is on disk. Devices may not support fsync.
        let _ = f.sync_all();
        Ok(())
    }
}

impl Target {
    /// Wait until everything written so far is safely on the drive. Unlike
    /// [`Self::flush`], a drive that cannot promise that is an error.
    pub fn sync(&self) -> Result<()> {
        self.file
            .lock()
            .unwrap()
            .sync_all()
            .context("the drive did not confirm that the data was saved")
    }

    /// Tell the system that the partition table changed. False if it still
    /// uses the old one.
    pub fn reread_table(&self) -> bool {
        let f = self.file.lock().unwrap();
        let image = f.metadata().is_ok_and(|m| m.is_file());
        #[cfg(windows)]
        {
            image || win::reread_table(&f)
        }
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsRawFd;
            const BLKRRPART: u32 = 0x125F;
            // The system looks at every partition for a moment after a change,
            // and says that it is busy meanwhile.
            let mut tries = 0;
            image
                || loop {
                    if unsafe { libc::ioctl(f.as_raw_fd(), BLKRRPART as _) == 0 } {
                        break true;
                    }
                    let busy = std::io::Error::last_os_error().raw_os_error() == Some(libc::EBUSY);
                    tries += 1;
                    if !busy || tries > 50 {
                        break false;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            image
        }
    }
}

/// Check that `path` is a whole disk or an image that nothing uses.
#[cfg(target_os = "linux")]
fn whole_disk(path: &str, options: &mut OpenOptions) -> Result<()> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
    let m = std::fs::metadata(path).with_context(|| format!("opening {path}"))?;
    if m.is_file() {
        // An image can be in use as a loop device.
        let real = std::fs::canonicalize(path)?;
        for d in std::fs::read_dir("/sys/block").into_iter().flatten() {
            let f = d?.path().join("loop/backing_file");
            if std::fs::read_to_string(f).is_ok_and(|b| Path::new(b.trim_end()) == real) {
                bail!("{path} is attached as a loop device; detach it first");
            }
        }
        return Ok(());
    }
    if !m.file_type().is_block_device() {
        bail!("{path} is not a disk or an image");
    }
    let (major, minor) = (libc::major(m.rdev()), libc::minor(m.rdev()));
    if Path::new(&format!("/sys/dev/block/{major}:{minor}/partition")).exists() {
        bail!("{path} is one partition; name the whole disk instead");
    }
    // Linux refuses this while any partition is mounted, used for swap, or
    // part of an array or an encrypted volume, and refuses those meanwhile.
    options.custom_flags(libc::O_EXCL);
    if options
        .open(path)
        .is_err_and(|e| e.raw_os_error() == Some(libc::EBUSY))
    {
        bail!("{path} is in use. Unmount every volume on it, and turn off any swap, array or encrypted volume that uses it, then try again");
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn whole_disk(path: &str, _: &mut OpenOptions) -> Result<()> {
    if std::fs::metadata(path).is_ok_and(|m| m.is_file()) {
        return Ok(());
    }
    if cfg!(windows) && path.to_ascii_uppercase().starts_with(r"\\.\PHYSICALDRIVE") {
        return Ok(());
    }
    if cfg!(windows) {
        bail!(r"{path} is not a whole disk; name one like \\.\PhysicalDrive1");
    }
    bail!("changing the partitions of real drives is only supported on Windows and Linux; on this system, image files only")
}

#[cfg(target_os = "linux")]
fn sector_size(f: &File) -> Option<u32> {
    use std::os::fd::AsRawFd;
    const BLKSSZGET: u32 = 0x1268;
    let mut n: libc::c_int = 0;
    let ok = unsafe { libc::ioctl(f.as_raw_fd(), BLKSSZGET as _, &mut n) } == 0;
    ok.then_some(n as u32)
}
#[cfg(windows)]
fn sector_size(f: &File) -> Option<u32> {
    win::sector_size(f)
}
#[cfg(not(any(windows, target_os = "linux")))]
fn sector_size(_: &File) -> Option<u32> {
    None
}

/// Would files saved at `out` land on the drive `source`? True only when that
/// is certain; an image file is never "the drive it lies on".
pub fn on_same_drive(source: &str, out: &Path) -> bool {
    #[cfg(windows)]
    {
        let Ok(out) = std::path::absolute(out) else {
            return false;
        };
        let source = source.to_ascii_uppercase();
        let disk = source
            .strip_prefix(r"\\.\PHYSICALDRIVE")
            .and_then(|n| n.parse().ok());
        let volume = out.to_string_lossy();
        let volume = volume.strip_prefix(r"\\?\").unwrap_or(&volume);
        match (disk, volume.as_bytes()) {
            (Some(d), [letter, b':', ..]) if letter.is_ascii_alphabetic() => {
                win::disks_of(&format!(r"\\.\{}:", *letter as char)).contains(&d)
            }
            _ => false,
        }
    }
    #[cfg(unix)]
    {
        // The folder may not exist yet.
        let out = std::path::absolute(out).unwrap_or(out.to_path_buf());
        out.ancestors()
            .find(|p| p.exists())
            .is_some_and(|p| unix_same_drive(source, p))
    }
}

#[cfg(target_os = "linux")]
fn unix_same_drive(source: &str, out: &Path) -> bool {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    /// The device, and the ones it is built on (encryption, LVM, RAID).
    fn devices(at: PathBuf, all: &mut Vec<PathBuf>) {
        let Ok(at) = at.canonicalize() else {
            return;
        };
        if all.contains(&at) {
            return;
        }
        for s in std::fs::read_dir(at.join("slaves")).into_iter().flatten() {
            devices(
                at.join("slaves")
                    .join(s.map_or("".into(), |s| s.file_name())),
                all,
            );
        }
        all.push(at);
    }
    let sys = |dev: u64| {
        PathBuf::from(format!(
            "/sys/dev/block/{}:{}",
            libc::major(dev),
            libc::minor(dev)
        ))
    };
    let (Ok(s), Ok(o)) = (std::fs::metadata(source), std::fs::metadata(out)) else {
        return false;
    };
    if !s.file_type().is_block_device() {
        return false;
    }
    let mut under = Vec::new();
    devices(sys(o.dev()), &mut under);
    // A partition's folder is inside that of its disk.
    sys(s.rdev())
        .canonicalize()
        .is_ok_and(|s| under.iter().any(|u| u.starts_with(&s)))
}

#[cfg(all(unix, not(target_os = "linux")))]
fn unix_same_drive(source: &str, out: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStrExt;
        let Ok(path) = std::ffi::CString::new(out.as_os_str().as_bytes()) else {
            return false;
        };
        let mut s: libc::statfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statfs(path.as_ptr(), &mut s) } != 0 {
            return false;
        }
        let from: Vec<u8> = s.f_mntfromname.iter().map(|&c| c as u8).collect();
        let from = String::from_utf8_lossy(&from);
        let from = from.split('\0').next().unwrap_or_default();
        let source = source.replace("/dev/rdisk", "/dev/disk");
        // disk4 and its partitions, disk4s1 and so on, but not disk40.
        source.starts_with("/dev/disk")
            && from
                .strip_prefix(source.as_str())
                .is_some_and(|r| r.is_empty() || r.starts_with('s'))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (source, out);
        false
    }
}

impl Target {
    /// Drop what this computer remembers of the drive's contents, so that the
    /// next reads come from the drive. Windows keeps nothing for raw drives.
    pub fn forget(&self) {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            use std::os::fd::AsRawFd;
            let fd = self.file.lock().unwrap().as_raw_fd();
            // Advice only: a refusal changes nothing.
            #[cfg(target_os = "linux")]
            unsafe {
                libc::posix_fadvise(fd, 0, 0, libc::POSIX_FADV_DONTNEED)
            };
            #[cfg(target_os = "macos")]
            unsafe {
                libc::fcntl(fd, libc::F_NOCACHE, 1)
            };
        }
    }
}

#[cfg(windows)]
fn win_size(f: &File) -> Option<u64> {
    win::length(f)
}
#[cfg(not(windows))]
fn win_size(_: &File) -> Option<u64> {
    None
}

#[cfg(windows)]
mod win {
    use anyhow::{bail, Result};
    use std::fs::File;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FindFirstVolumeW, FindNextVolumeW, FindVolumeClose, FILE_SHARE_READ,
        FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::Ioctl::{
        FSCTL_DISMOUNT_VOLUME, FSCTL_LOCK_VOLUME, GET_LENGTH_INFORMATION,
        IOCTL_DISK_GET_LENGTH_INFO, VOLUME_DISK_EXTENTS,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;

    /// CTL_CODE(IOCTL_VOLUME_BASE, 0, METHOD_BUFFERED, FILE_ANY_ACCESS)
    const IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS: u32 = 0x0056_0000;
    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;

    /// A locked, dismounted volume; unlocked when dropped.
    pub struct Locked(HANDLE);
    impl Drop for Locked {
        fn drop(&mut self) {
            unsafe { CloseHandle(self.0) };
        }
    }
    unsafe impl Send for Locked {}
    unsafe impl Sync for Locked {}

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    fn ioctl(h: HANDLE, code: u32, out: &mut [u8]) -> Option<u32> {
        let mut n = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                h,
                code,
                std::ptr::null(),
                0,
                out.as_mut_ptr().cast(),
                out.len() as u32,
                &mut n,
                std::ptr::null_mut(),
            )
        };
        (ok != 0).then_some(n)
    }

    /// Numbers of the physical drives a volume such as `\\.\E:` lies on.
    pub fn disks_of(volume: &str) -> Vec<u32> {
        // No access rights are needed to ask this.
        let h = unsafe {
            CreateFileW(
                wide(volume).as_ptr(),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            )
        };
        if h == INVALID_HANDLE_VALUE {
            return vec![];
        }
        let _close = Locked(h);
        let mut b = vec![0u8; 4096];
        if ioctl(h, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, &mut b).is_none() {
            return vec![];
        }
        // A count, then records of 24 bytes that start with the drive number.
        let word = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
        (0..(word(0) as usize).min(64))
            .map(|i| word(8 + i * 24))
            .collect()
    }

    fn lock_dismount(h: HANDLE) -> bool {
        ioctl(h, FSCTL_LOCK_VOLUME, &mut []).is_some()
            && ioctl(h, FSCTL_DISMOUNT_VOLUME, &mut []).is_some()
    }

    pub fn length(f: &File) -> Option<u64> {
        let mut b = [0u8; std::mem::size_of::<GET_LENGTH_INFORMATION>()];
        ioctl(
            f.as_raw_handle() as HANDLE,
            IOCTL_DISK_GET_LENGTH_INFO,
            &mut b,
        )?;
        Some(i64::from_le_bytes(b[0..8].try_into().ok()?) as u64)
    }

    pub fn sector_size(f: &File) -> Option<u32> {
        /// CTL_CODE(IOCTL_DISK_BASE, 0, METHOD_BUFFERED, FILE_ANY_ACCESS)
        const IOCTL_DISK_GET_DRIVE_GEOMETRY: u32 = 0x0007_0000;
        // Cylinders (8 bytes), media type, tracks, sectors, bytes per sector.
        let mut b = [0u8; 24];
        ioctl(
            f.as_raw_handle() as HANDLE,
            IOCTL_DISK_GET_DRIVE_GEOMETRY,
            &mut b,
        )?;
        Some(u32::from_le_bytes(b[20..24].try_into().ok()?))
    }

    pub fn reread_table(f: &File) -> bool {
        /// CTL_CODE(IOCTL_DISK_BASE, 0x50, METHOD_BUFFERED, FILE_ANY_ACCESS)
        const IOCTL_DISK_UPDATE_PROPERTIES: u32 = 0x0007_0140;
        ioctl(
            f.as_raw_handle() as HANDLE,
            IOCTL_DISK_UPDATE_PROPERTIES,
            &mut [],
        )
        .is_some()
    }

    /// With `strict`, a volume on this disk that cannot be opened is an error.
    pub fn prepare(
        path: &str,
        f: &File,
        ranges: &[(u64, u64)],
        strict: bool,
    ) -> Result<Vec<Locked>> {
        let up = path.to_ascii_uppercase();
        // A volume target: lock it through our own handle.
        if up.starts_with(r"\\.\") && up.ends_with(':') && up.len() == 6 {
            if !lock_dismount(f.as_raw_handle() as HANDLE) {
                bail!("could not lock {path}; close programs and windows using that drive and try again");
            }
            return Ok(vec![]);
        }
        let Some(disk) = up
            .strip_prefix(r"\\.\PHYSICALDRIVE")
            .and_then(|n| n.parse::<u32>().ok())
        else {
            return Ok(vec![]); // an image file
        };
        let mut locks = Vec::new();
        let mut name = [0u16; 260];
        let find = unsafe { FindFirstVolumeW(name.as_mut_ptr(), name.len() as u32) };
        if find == INVALID_HANDLE_VALUE {
            return Ok(locks);
        }
        loop {
            let len = name.iter().position(|&c| c == 0).unwrap_or(0);
            let mut vol = String::from_utf16_lossy(&name[..len]);
            if vol.ends_with('\\') {
                vol.pop();
            }
            let h = unsafe {
                CreateFileW(
                    wide(&vol).as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    0,
                    std::ptr::null_mut(),
                )
            };
            if h != INVALID_HANDLE_VALUE {
                let mut buf = vec![0u8; 4096];
                let mut keep = false;
                if ioctl(h, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, &mut buf).is_some() {
                    let ext = unsafe { &*(buf.as_ptr() as *const VOLUME_DISK_EXTENTS) };
                    let n = ext.NumberOfDiskExtents as usize;
                    let base = ext.Extents.as_ptr();
                    for i in 0..n.min(64) {
                        let e = unsafe { &*base.add(i) };
                        let (s, l) = (e.StartingOffset as u64, e.ExtentLength as u64);
                        if e.DiskNumber == disk
                            && ranges.iter().any(|&(o, n)| o < s + l && s < o + n)
                        {
                            keep = true;
                        }
                    }
                }
                if keep {
                    if !lock_dismount(h) {
                        unsafe { CloseHandle(h) };
                        unsafe { FindVolumeClose(find) };
                        bail!("could not lock volume {vol}; close programs using that drive and try again");
                    }
                    locks.push(Locked(h));
                } else {
                    unsafe { CloseHandle(h) };
                }
            } else if strict && disks_of(&vol).contains(&disk) {
                unsafe { FindVolumeClose(find) };
                bail!("could not open volume {vol}; close programs using that drive and try again");
            }
            if unsafe { FindNextVolumeW(find, name.as_mut_ptr(), name.len() as u32) } == 0 {
                break;
            }
        }
        unsafe { FindVolumeClose(find) };
        Ok(locks)
    }
}
