//! The folder a virtual disk is written to, and the drive it is read from.

use anyhow::Result;
use rx_repair::on_same_drive;
use std::path::{Path, PathBuf};

pub const TOO_BIG: &str = "the virtual disk grew past 4 GB, the most a file on a FAT32 drive can hold; save it on a drive with NTFS, exFAT or another modern file system";

/// Would `out` land on the drive that is being read?
pub fn on_source(source: &Path, out: &Path) -> Result<bool> {
    if rx_media::raid::is_config(source) {
        for m in rx_media::raid::RaidConfig::load(source)?
            .members
            .iter()
            .flatten()
        {
            if on_source(&m.path, out)? {
                return Ok(true);
            }
        }
    }
    let s = source.to_string_lossy();
    if on_same_drive(&s, out) {
        return Ok(true);
    }
    // \\.\C: is the volume itself.
    let out = std::path::absolute(out)?.to_string_lossy().to_uppercase();
    let out = out.strip_prefix(r"\\?\").unwrap_or(&out);
    Ok(volume_letter(&s).is_some_and(|l| out.starts_with(&format!("{l}:"))))
}

/// The letter in `\\.\C:`.
fn volume_letter(source: &str) -> Option<char> {
    let s = source
        .strip_prefix(r"\\.\")
        .or_else(|| source.strip_prefix(r"\\?\"))?;
    match s.as_bytes() {
        [l, b':'] | [l, b':', b'\\'] if l.is_ascii_alphabetic() => {
            Some(l.to_ascii_uppercase() as char)
        }
        _ => None,
    }
}

/// Volumes of a drive that this computer is using now.
#[derive(Default)]
pub struct Use {
    pub volumes: Vec<String>,
    /// One of them runs this computer.
    pub system: bool,
}

pub fn in_use(source: &Path) -> Use {
    let mut u = Use::default();
    if source.is_file() {
        return u;
    }
    let s = source.to_string_lossy();
    for (place, system) in mounted() {
        let own = volume_letter(&s).is_some_and(|l| place.starts_with(l));
        if own || on_same_drive(&s, Path::new(&place)) {
            u.system |= system;
            u.volumes.push(place);
        }
    }
    // macOS keeps its own volumes on a second, made-up drive.
    if cfg!(target_os = "macos") && s.trim_end_matches("s2").ends_with("disk0") {
        u.system = true;
        if u.volumes.is_empty() {
            u.volumes.push("/".into());
        }
    }
    u
}

#[cfg(windows)]
fn mounted() -> Vec<(String, bool)> {
    let system = std::env::var("SystemDrive")
        .unwrap_or_default()
        .to_uppercase();
    ('A'..='Z')
        .map(|l| format!("{l}:\\"))
        .map(|p| (p.clone(), !system.is_empty() && p.starts_with(&system)))
        .collect()
}

#[cfg(target_os = "linux")]
fn mounted() -> Vec<(String, bool)> {
    std::fs::read_to_string("/proc/self/mounts")
        .unwrap_or_default()
        .lines()
        .filter(|l| l.starts_with("/dev/"))
        .filter_map(|l| l.split(' ').nth(1))
        .map(|p| (p.replace("\\040", " "), p == "/"))
        .collect()
}

#[cfg(not(any(windows, target_os = "linux")))]
fn mounted() -> Vec<(String, bool)> {
    let mut all = vec![("/".to_string(), true)];
    for e in std::fs::read_dir("/Volumes")
        .into_iter()
        .flatten()
        .flatten()
    {
        // The system's own volume is there as a link to "/".
        if !e.path().is_symlink() {
            all.push((e.path().display().to_string(), false));
        }
    }
    all
}

pub struct Room {
    pub free: u64,
    /// The largest file this file system can hold.
    pub largest: u64,
}

const FAT_LARGEST: u64 = u32::MAX as u64;

/// Free space in a folder that exists. `None` if the system does not say.
#[cfg(windows)]
pub fn room(dir: &Path) -> Option<Room> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        GetDiskFreeSpaceExW, GetVolumeInformationW, GetVolumePathNameW,
    };
    let mut path: Vec<u16> = dir.as_os_str().encode_wide().collect();
    if path.last() != Some(&(b'\\' as u16)) {
        path.push(b'\\' as u16);
    }
    path.push(0);
    let mut free = 0u64;
    let null = std::ptr::null_mut();
    if unsafe { GetDiskFreeSpaceExW(path.as_ptr(), &mut free, null, null) } == 0 {
        return None;
    }
    let (mut root, mut name) = ([0u16; 1024], [0u16; 64]);
    let known = unsafe {
        GetVolumePathNameW(path.as_ptr(), root.as_mut_ptr(), root.len() as u32) != 0
            && GetVolumeInformationW(
                root.as_ptr(),
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                name.as_mut_ptr(),
                name.len() as u32,
            ) != 0
    };
    let fat = known && String::from_utf16_lossy(&name).starts_with("FAT");
    Some(Room {
        free,
        largest: if fat { FAT_LARGEST } else { u64::MAX },
    })
}

#[cfg(unix)]
#[allow(clippy::unnecessary_cast)] // the types differ between systems
pub fn room(dir: &Path) -> Option<Room> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut v: libc::statvfs = unsafe { std::mem::zeroed() };
    let mut s: libc::statfs = unsafe { std::mem::zeroed() };
    let ok = unsafe {
        libc::statvfs(path.as_ptr(), &mut v) == 0 && libc::statfs(path.as_ptr(), &mut s) == 0
    };
    if !ok {
        return None;
    }
    #[cfg(target_os = "macos")]
    let fat = s
        .f_fstypename
        .iter()
        .map(|&c| c as u8)
        .take(5)
        .eq(*b"msdos");
    #[cfg(not(target_os = "macos"))]
    let fat = s.f_type as u64 == 0x4D44;
    Some(Room {
        free: v.f_bavail as u64 * v.f_frsize as u64,
        largest: if fat { FAT_LARGEST } else { u64::MAX },
    })
}

/// A new file that is deleted again unless [`keep`](Self::keep) is called.
pub struct Unfinished(Option<PathBuf>);

impl Unfinished {
    pub fn new(path: &Path) -> Self {
        Unfinished(Some(path.to_path_buf()))
    }
    pub fn keep(mut self) {
        self.0 = None;
    }
}

impl Drop for Unfinished {
    fn drop(&mut self) {
        if let Some(p) = &self.0 {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// With sudo the file would belong to root, and the virtual machine's program
/// could not open it. Give it to the user who called.
pub fn give_to_user(path: &Path) {
    #[cfg(unix)]
    {
        let id = |n: &str| std::env::var(n).ok()?.parse::<u32>().ok();
        if let (Some(u), Some(g)) = (id("SUDO_UID"), id("SUDO_GID")) {
            let _ = std::os::unix::fs::chown(path, Some(u), Some(g));
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters() {
        assert_eq!(volume_letter(r"\\.\c:"), Some('C'));
        assert_eq!(volume_letter(r"\\.\PhysicalDrive0"), None);
        assert_eq!(volume_letter("/dev/sda"), None);
    }

    #[test]
    fn room_is_known() {
        let t = tempfile::tempdir().unwrap();
        assert!(room(t.path()).unwrap().free > 0);
        assert!(room(&t.path().join("none")).is_none() || cfg!(windows));
    }

    #[test]
    fn an_image_is_not_in_use() {
        let t = tempfile::NamedTempFile::new().unwrap();
        assert!(in_use(t.path()).volumes.is_empty());
        assert!(!on_source(t.path(), &t.path().with_extension("vdi")).unwrap());
    }
}
