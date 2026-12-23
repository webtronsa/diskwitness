//! Finds files with the same contents and moves the extra copies to the
//! Recycle Bin or Trash.
//!
//! Names never count: files are grouped by size, then by a hash of both ends,
//! then by a hash of everything. Before a copy goes, it is compared with the
//! one that stays once more, byte for byte.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs::{File, Metadata};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Clone, Serialize)]
pub struct Copy {
    pub path: PathBuf,
    /// Seconds since 1970
    pub modified: Option<i64>,
}

/// Files with the same contents, oldest first.
#[derive(Debug, Clone, Serialize)]
pub struct Group {
    pub size: u64,
    pub hash: String,
    pub files: Vec<Copy>,
}

impl Group {
    /// Space that the extra copies take.
    pub fn extra(&self) -> u64 {
        self.size * (self.files.len() as u64 - 1)
    }
}

#[derive(Debug, Default, Serialize)]
pub struct Found {
    /// The groups that waste most come first.
    pub groups: Vec<Group>,
    pub files_seen: u64,
    /// Kept only in the cloud (OneDrive, iCloud); reading them would download them.
    pub online_only: u64,
    pub unreadable: u64,
    /// Program, system and project folders that were left out.
    pub folders_skipped: u64,
    pub cancelled: bool,
}

/// How far a search is.
pub struct Progress<'a> {
    pub stage: &'static str,
    pub done: u64,
    /// 0 when not known yet
    pub total: u64,
    pub path: &'a Path,
}

const END: u64 = 16 * 1024;

/// Folders of the system and its programs, which need every file they have.
fn is_system(path: &Path) -> bool {
    if cfg!(windows) {
        let s = path.to_string_lossy().to_lowercase().replace('/', "\\");
        let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
        let Some((_, rest)) = s.split_once(":\\") else {
            return false;
        };
        const TOP: [&str; 9] = [
            "windows",
            "windows.old",
            "program files",
            "program files (x86)",
            "program files (arm)",
            "programdata",
            "recovery",
            "$recycle.bin",
            "system volume information",
        ];
        TOP.contains(&rest.split('\\').next().unwrap_or(""))
    } else {
        const TOP: [&str; 20] = [
            "/System",
            "/Library",
            "/Applications",
            "/private",
            "/cores",
            "/bin",
            "/sbin",
            "/usr",
            "/etc",
            "/var",
            "/opt",
            "/dev",
            "/proc",
            "/sys",
            "/boot",
            "/run",
            "/lib",
            "/lib64",
            "/snap",
            "/nix",
        ];
        // Where macOS keeps each user's temporary files.
        !path.starts_with("/private/var/folders") && TOP.iter().any(|t| path.starts_with(t))
    }
}

/// Folders that look like one file to their owner, or that belong to a program.
fn is_closed(path: &Path) -> bool {
    const NAMES: [&str; 6] = [
        "appdata",
        "library",
        "node_modules",
        "__pycache__",
        "$recycle.bin",
        "system volume information",
    ];
    const PACKAGES: [&str; 20] = [
        "app",
        "appex",
        "aplibrary",
        "band",
        "backupbundle",
        "bundle",
        "fcpbundle",
        "framework",
        "imovielibrary",
        "kext",
        "logicx",
        "musiclibrary",
        "photolibrary",
        "photoslibrary",
        "pkg",
        "plugin",
        "sparsebundle",
        "tvlibrary",
        "xcodeproj",
        "xcworkspace",
    ];
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let name = name.to_lowercase();
    name.starts_with('.')
        || NAMES.contains(&name.as_str())
        || name
            .rsplit_once('.')
            .is_some_and(|(_, e)| PACKAGES.contains(&e))
        || path.join(".git").exists()
}

/// A folder of a system that is not the running one, such as `usr` on the
/// drive of another Mac or Linux computer.
fn is_other_system(path: &Path) -> bool {
    let (Some(up), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str())) else {
        return false;
    };
    const LINUX: [&str; 9] = [
        "usr", "etc", "bin", "sbin", "lib", "lib64", "var", "opt", "boot",
    ];
    const MAC: [&str; 4] = ["System", "Library", "Applications", "private"];
    (LINUX.contains(&name) && up.join("usr/bin").is_dir() && up.join("etc").is_dir())
        || (MAC.contains(&name) && up.join("System/Library").is_dir())
}

/// Not stored on this computer: opening it would fetch it.
#[cfg(windows)]
fn is_online_only(m: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    // OFFLINE, RECALL_ON_OPEN, RECALL_ON_DATA_ACCESS
    m.file_attributes() & (0x1000 | 0x4_0000 | 0x40_0000) != 0
}
#[cfg(target_os = "macos")]
fn is_online_only(m: &Metadata) -> bool {
    use std::os::macos::fs::MetadataExt;
    // SF_DATALESS
    m.st_flags() & 0x4000_0000 != 0
}
#[cfg(not(any(windows, target_os = "macos")))]
fn is_online_only(_: &Metadata) -> bool {
    false
}

#[cfg(windows)]
fn is_marked_system(m: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    let a = m.file_attributes();
    // Hidden folders and system files belong to programs.
    a & 0x4 != 0 || (m.is_dir() && a & 0x2 != 0)
}
#[cfg(not(windows))]
fn is_marked_system(_: &Metadata) -> bool {
    false
}

/// `\\?\C:\x` is how Windows spells a resolved path; people write `C:\x`.
fn plain(p: PathBuf) -> PathBuf {
    match p.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(s) if s.as_bytes().get(1) == Some(&b':') => PathBuf::from(s),
        _ => p,
    }
}

/// The folders to search, resolved, without any that lie inside another.
fn roots(folders: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let mut v = Vec::new();
    for f in folders {
        let r = f
            .canonicalize()
            .with_context(|| format!("cannot open {}", f.display()))?;
        let r = plain(r);
        if !r.is_dir() {
            bail!("{} is not a folder", r.display());
        }
        if is_system(&r) {
            bail!(
                "{} belongs to the system or its programs, which need every file they have; choose a folder with your own files",
                r.display()
            );
        }
        // Files that people keep in iCloud are inside their Library folder.
        let cloud = r.components().any(|c| c.as_os_str() == "Mobile Documents");
        let temp = std::env::temp_dir().canonicalize().map(plain);
        if !cloud
            && !temp.is_ok_and(|t| r.starts_with(t))
            && r.ancestors()
                .any(|a| a.file_name().is_some() && (is_closed(a) || is_other_system(a)))
        {
            bail!(
                "{} belongs to a program, a system or a code project, which need every file they have; choose a folder with your own files",
                r.display()
            );
        }
        v.push(r);
    }
    v.sort();
    let mut out: Vec<PathBuf> = Vec::new();
    for r in v {
        if !out.iter().any(|o| r.starts_with(o)) {
            out.push(r);
        }
    }
    Ok(out)
}

fn hash_ends(path: &Path, size: u64) -> std::io::Result<blake3::Hash> {
    let mut f = File::open(path)?;
    let mut h = blake3::Hasher::new();
    let mut buf = Vec::new();
    (&mut f).take(END).read_to_end(&mut buf)?;
    h.update(&buf);
    if size > END {
        f.seek(SeekFrom::Start(size.saturating_sub(END).max(END)))?;
        buf.clear();
        f.take(END).read_to_end(&mut buf)?;
        h.update(&buf);
    }
    Ok(h.finalize())
}

/// `None` when stopped, or when the file is no longer `size` bytes long.
fn hash_all(
    path: &Path,
    size: u64,
    cancel: &AtomicBool,
    mut read: impl FnMut(u64),
) -> std::io::Result<Option<blake3::Hash>> {
    let mut f = File::open(path)?;
    let mut h = blake3::Hasher::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut n = 0;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let k = f.read(&mut buf)?;
        if k == 0 {
            break;
        }
        h.update(&buf[..k]);
        n += k as u64;
        read(k as u64);
    }
    Ok((n == size).then(|| h.finalize()))
}

/// Drops paths that lead to a file already in the list (hard links): removing
/// one frees nothing.
#[cfg(unix)]
fn drop_links(files: Vec<Copy>) -> Vec<Copy> {
    use std::os::unix::fs::MetadataExt;
    let mut seen = HashSet::new();
    files
        .into_iter()
        .filter(|f| {
            std::fs::symlink_metadata(&f.path).is_ok_and(|m| seen.insert((m.dev(), m.ino())))
        })
        .collect()
}
#[cfg(not(unix))]
fn drop_links(files: Vec<Copy>) -> Vec<Copy> {
    let mut seen = HashSet::new();
    files
        .into_iter()
        .filter(|f| same_file::Handle::from_path(&f.path).is_ok_and(|h| seen.insert(h)))
        .collect()
}

/// Splits each set by `key`, keeping only sets that still hold several files.
fn split<K: std::hash::Hash + Eq>(
    sets: Vec<(u64, Vec<Copy>)>,
    mut key: impl FnMut(u64, &Copy) -> Option<K>,
) -> Vec<(u64, K, Vec<Copy>)> {
    let mut out = Vec::new();
    for (size, files) in sets {
        let mut by: HashMap<K, Vec<Copy>> = HashMap::new();
        for f in files {
            if let Some(k) = key(size, &f) {
                by.entry(k).or_default().push(f);
            }
        }
        out.extend(
            by.into_iter()
                .filter(|(_, v)| v.len() > 1)
                .map(|(k, v)| (size, k, v)),
        );
    }
    out
}

/// Looks for files of at least `min_size` bytes that are stored more than once.
pub fn find(
    folders: &[PathBuf],
    min_size: u64,
    cancel: &AtomicBool,
    mut progress: impl FnMut(Progress),
) -> Result<Found> {
    let mut found = Found::default();
    let mut by_size: HashMap<u64, Vec<Copy>> = HashMap::new();
    let stopped = || cancel.load(Ordering::Relaxed);

    for root in roots(folders)? {
        let mut skipped = 0;
        let mut online = 0;
        let walk = walkdir::WalkDir::new(&root).into_iter().filter_entry(|e| {
            if e.depth() == 0 || !e.file_type().is_dir() {
                return true;
            }
            let m = e.metadata().ok();
            if m.as_ref().is_some_and(is_online_only) {
                online += 1;
                return false;
            }
            let skip = is_system(e.path())
                || is_closed(e.path())
                || is_other_system(e.path())
                || m.as_ref().is_some_and(is_marked_system);
            skipped += u64::from(skip);
            !skip
        });
        for e in walk {
            if stopped() {
                break;
            }
            let Ok(e) = e else {
                found.unreadable += 1;
                continue;
            };
            if !e.file_type().is_file() || e.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            let Ok(m) = e.metadata() else {
                found.unreadable += 1;
                continue;
            };
            if is_marked_system(&m) {
                continue;
            }
            // A name that is not valid text cannot be shown or passed on.
            if e.path().to_str().is_none() {
                found.unreadable += 1;
                continue;
            }
            found.files_seen += 1;
            if is_online_only(&m) {
                found.online_only += 1;
                continue;
            }
            if m.len() < min_size.max(1) {
                continue;
            }
            progress(Progress {
                stage: "listing",
                done: found.files_seen,
                total: 0,
                path: e.path(),
            });
            let modified = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64);
            by_size.entry(m.len()).or_default().push(Copy {
                path: e.into_path(),
                modified,
            });
        }
        found.folders_skipped += skipped;
        found.online_only += online;
    }

    let sets: Vec<_> = by_size.into_iter().filter(|(_, v)| v.len() > 1).collect();
    let total: u64 = sets.iter().map(|(_, v)| v.len() as u64).sum();
    let mut done = 0;
    let sets = split(sets, |size, f| {
        if stopped() {
            return None;
        }
        done += 1;
        progress(Progress {
            stage: "comparing",
            done,
            total,
            path: &f.path,
        });
        let h = hash_ends(&f.path, size);
        found.unreadable += u64::from(h.is_err());
        h.ok()
    });

    let total: u64 = sets.iter().map(|(s, _, v)| s * v.len() as u64).sum();
    let mut done = 0;
    let sets = sets.into_iter().map(|(s, _, v)| (s, v)).collect();
    let sets = split(sets, |size, f| {
        let h = hash_all(&f.path, size, cancel, |n| {
            done += n;
            progress(Progress {
                stage: "checking",
                done,
                total,
                path: &f.path,
            });
        });
        found.unreadable += u64::from(h.is_err());
        h.ok().flatten()
    });

    found.cancelled = stopped();
    found.groups = sets
        .into_iter()
        .map(|(size, hash, mut files)| {
            files.sort_by(|a, b| {
                let key = |c: &Copy| (c.modified.unwrap_or(i64::MAX), c.path.as_os_str().len());
                key(a).cmp(&key(b)).then_with(|| a.path.cmp(&b.path))
            });
            Group {
                size,
                hash: hash.to_hex().to_string(),
                files: drop_links(files),
            }
        })
        .filter(|g| g.files.len() > 1)
        .collect();
    found
        .groups
        .sort_by(|a, b| b.extra().cmp(&a.extra()).then_with(|| a.hash.cmp(&b.hash)));
    Ok(found)
}

/// Extra copies to remove, and the copy that stays.
#[derive(Debug, Clone, Deserialize)]
pub struct Removal {
    pub keep: PathBuf,
    pub remove: Vec<PathBuf>,
}

#[derive(Debug, Default, Serialize)]
pub struct Removed {
    pub files: u64,
    pub bytes: u64,
    /// Files that were left alone, and why.
    pub failed: Vec<(PathBuf, String)>,
    pub cancelled: bool,
}

fn same_contents(a: &Path, b: &Path) -> std::io::Result<bool> {
    let (mut a, mut b) = (File::open(a)?, File::open(b)?);
    let (mut x, mut y) = (Vec::new(), Vec::new());
    loop {
        x.clear();
        y.clear();
        (&mut a).take(1 << 20).read_to_end(&mut x)?;
        (&mut b).take(1 << 20).read_to_end(&mut y)?;
        if x != y {
            return Ok(false);
        }
        if x.is_empty() {
            return Ok(true);
        }
    }
}

/// A real file of ours, stored here: its size.
fn ordinary(p: &Path) -> Result<u64> {
    let m = std::fs::symlink_metadata(p).context("it is no longer there")?;
    if !m.is_file() {
        bail!("it is not an ordinary file");
    }
    if is_online_only(&m) {
        bail!("it is stored online only");
    }
    Ok(m.len())
}

fn check(keep: &Path, extra: &Path, kept: &HashSet<PathBuf>) -> Result<u64> {
    let size = ordinary(extra)?;
    let real = plain(extra.canonicalize()?);
    if is_system(&real) {
        bail!("it belongs to the system or a program");
    }
    if kept.contains(&real) || same_file::is_same_file(keep, extra)? {
        bail!("it is a copy that should stay");
    }
    let stays = ordinary(keep).context("the copy to keep cannot be used")?;
    if stays != size || !same_contents(keep, extra)? {
        bail!("it is no longer the same as the copy to keep");
    }
    Ok(size)
}

#[cfg(target_os = "macos")]
fn to_trash(p: &Path) -> Result<(), trash::Error> {
    use trash::macos::{DeleteMethod, TrashContextExtMacos};
    // The other way is through Finder, which asks for control of it first.
    let mut c = trash::TrashContext::default();
    c.set_delete_method(DeleteMethod::NsFileManager);
    c.delete(p)
}
#[cfg(not(target_os = "macos"))]
fn to_trash(p: &Path) -> Result<(), trash::Error> {
    trash::delete(p)
}

/// Moves extra copies to the Recycle Bin or Trash. A drive without one keeps
/// its files: nothing is ever deleted for good.
pub fn remove(
    jobs: &[Removal],
    cancel: &AtomicBool,
    progress: impl FnMut(Progress),
) -> Result<Removed> {
    remove_with(jobs, cancel, progress, |p| to_trash(p).map_err(Into::into))
}

fn remove_with(
    jobs: &[Removal],
    cancel: &AtomicBool,
    mut progress: impl FnMut(Progress),
    mut to_trash: impl FnMut(&Path) -> Result<()>,
) -> Result<Removed> {
    let mut out = Removed::default();
    let kept: HashSet<PathBuf> = jobs
        .iter()
        .filter_map(|j| j.keep.canonicalize().ok().map(plain))
        .collect();
    let total = jobs.iter().map(|j| j.remove.len() as u64).sum();
    let mut done = 0;
    for j in jobs {
        for p in &j.remove {
            if cancel.load(Ordering::Relaxed) {
                out.cancelled = true;
                return Ok(out);
            }
            done += 1;
            progress(Progress {
                stage: "removing",
                done,
                total,
                path: p,
            });
            match check(&j.keep, p, &kept).and_then(|size| to_trash(p).map(|()| size)) {
                Ok(size) => {
                    out.files += 1;
                    out.bytes += size;
                }
                Err(e) => out.failed.push((p.clone(), format!("{e:#}"))),
            }
            // Two names for one file on a network share can look like two files.
            if out.files > 0 && !j.keep.exists() {
                bail!(
                    "stopped: {} went away together with {}. Restore it from the Recycle Bin or Trash",
                    j.keep.display(),
                    p.display()
                );
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn dir() -> (tempfile::TempDir, PathBuf) {
        let t = tempfile::Builder::new().prefix("dw").tempdir().unwrap();
        let p = plain(t.path().canonicalize().unwrap());
        (t, p)
    }
    fn put(p: &Path, data: &[u8]) -> PathBuf {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, data).unwrap();
        p.to_path_buf()
    }
    fn search(folders: &[PathBuf], min: u64) -> Found {
        find(folders, min, &AtomicBool::new(false), |_| {}).unwrap()
    }
    fn unlink(p: &Path) -> Result<()> {
        Ok(fs::remove_file(p)?)
    }

    #[test]
    fn finds_equal_contents_only() {
        let (_t, d) = dir();
        let big: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        let a = put(&d.join("a.bin"), &big);
        let b = put(&d.join("sub/other name.dat"), &big);
        // Same size and same ends, one byte differs in the middle.
        let mut near = big.clone();
        near[100_000] ^= 1;
        put(&d.join("near.bin"), &near);
        put(&d.join("a copy.bin"), &big[1..]);
        put(&d.join("empty1"), b"");
        put(&d.join("empty2"), b"");
        let f = search(std::slice::from_ref(&d), 1);
        assert_eq!(f.groups.len(), 1);
        assert_eq!(f.groups[0].extra(), 200_000);
        let mut got: Vec<_> = f.groups[0].files.iter().map(|c| c.path.clone()).collect();
        got.sort();
        assert_eq!(got, [a, b]);
    }

    #[test]
    fn another_systems_drive_is_left_alone() {
        let (_t, d) = dir();
        for f in [
            "usr/bin/a",
            "usr/lib/b",
            "etc/c",
            "home/ann/x",
            "home/ann/y",
        ] {
            put(&d.join(f), b"the same");
        }
        let f = search(std::slice::from_ref(&d), 1);
        assert_eq!(f.groups.len(), 1);
        let home = d.join("home");
        assert!(f.groups[0].files.iter().all(|c| c.path.starts_with(&home)));
    }

    #[test]
    fn small_files_and_sizes() {
        let (_t, d) = dir();
        // Around the length where the two ends meet.
        for n in [1usize, 16_383, 16_384, 16_385, 32_768, 32_769] {
            for c in ["x", "y"] {
                put(&d.join(format!("{c}{n}")), &vec![7u8; n]);
            }
        }
        assert_eq!(search(std::slice::from_ref(&d), 1).groups.len(), 6);
        assert_eq!(search(&[d], 16_385).groups.len(), 3);
    }

    #[test]
    fn a_file_is_not_its_own_duplicate() {
        let (_t, d) = dir();
        let a = put(&d.join("in/a"), b"hello there");
        fs::hard_link(&a, d.join("in/link")).unwrap();
        assert!(search(&[d.clone(), d.join("in"), d], 1).groups.is_empty());
    }

    #[test]
    fn leaves_out_programs_and_projects() {
        let (_t, d) = dir();
        put(&d.join("a"), b"same");
        put(&d.join("My.app/Contents/a"), b"same");
        put(&d.join("AppData/a"), b"same");
        put(&d.join("project/.git/config"), b"x");
        put(&d.join("project/a"), b"same");
        put(&d.join(".hidden"), b"same");
        let f = search(&[d], 1);
        assert!(f.groups.is_empty());
        assert_eq!(f.folders_skipped, 3);
    }

    #[test]
    fn refuses_system_folders() {
        let p = if cfg!(windows) { r"C:\Windows" } else { "/usr" };
        let e = find(&[p.into()], 1, &AtomicBool::new(false), |_| {});
        assert!(e.unwrap_err().to_string().contains("system"));
    }

    #[test]
    fn removes_extra_copies_and_keeps_one() {
        let (_t, d) = dir();
        let (a, b, c) = (
            put(&d.join("a"), b"same"),
            put(&d.join("b"), b"same"),
            put(&d.join("c"), b"same"),
        );
        // Changed after the search.
        let changed = put(&d.join("changed"), b"samE");
        let job = Removal {
            keep: a.clone(),
            remove: vec![b.clone(), changed.clone(), a.clone(), d.join("gone")],
        };
        // Asks for the copy that the first job keeps.
        let other = Removal {
            keep: c.clone(),
            remove: vec![a.clone()],
        };
        let r = remove_with(&[job, other], &AtomicBool::new(false), |_| {}, unlink).unwrap();
        assert_eq!((r.files, r.bytes, r.failed.len()), (1, 4, 4));
        assert!(a.exists() && !b.exists() && c.exists() && changed.exists());
    }

    #[test]
    fn stops_when_the_kept_copy_disappears() {
        let (_t, d) = dir();
        let (a, b) = (put(&d.join("a"), b"same"), put(&d.join("b"), b"same"));
        let (c, k) = (put(&d.join("c"), b"same"), a.clone());
        let job = Removal {
            keep: a,
            remove: vec![b, c.clone()],
        };
        let both = |p: &Path| {
            fs::remove_file(&k)?;
            unlink(p)
        };
        assert!(remove_with(&[job], &AtomicBool::new(false), |_| {}, both).is_err());
        assert!(c.exists());
    }
}
