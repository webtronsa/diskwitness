//! What only the Linux app needs: the list of drives, and the right to read
//! them.
//!
//! The app never runs as root. The system asks for the password (polkit), and
//! the app then restarts as the same user with three extra rights, so that
//! recovered files still belong to that user. Programs the app starts, the
//! web view included, do not get those rights.

use crate::SourceEntry;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

/// Open any drive, reread partition tables, and send commands to drives.
const RIGHTS: &str = "+dac_override,+sys_admin,+sys_rawio";
const SYS_ADMIN: u32 = 21;

/// Keep the extra rights to this program. Call before any thread starts.
pub fn keep_rights_here() {
    unsafe {
        libc::prctl(
            libc::PR_CAP_AMBIENT,
            libc::PR_CAP_AMBIENT_CLEAR_ALL as libc::c_ulong,
            0,
            0,
            0,
        );
    }
}

pub fn is_admin() -> bool {
    std::fs::read_to_string("/proc/self/status").is_ok_and(|s| has_right(&s, SYS_ADMIN))
}

fn has_right(status: &str, right: u32) -> bool {
    status
        .lines()
        .find_map(|l| l.strip_prefix("CapEff:"))
        .and_then(|h| u64::from_str_radix(h.trim(), 16).ok())
        .is_some_and(|c| c >> right & 1 == 1)
}

/// The settings a program needs to show a window on this desktop. Only these
/// are passed on: a command line can be read by every user.
fn is_desktop_setting(name: &str) -> bool {
    matches!(
        name,
        "HOME"
            | "USER"
            | "LOGNAME"
            | "PATH"
            | "LANG"
            | "LANGUAGE"
            | "DISPLAY"
            | "WAYLAND_DISPLAY"
            | "XAUTHORITY"
            | "DBUS_SESSION_BUS_ADDRESS"
            | "DESKTOP_SESSION"
            | "GTK_THEME"
            | "GTK_MODULES"
            | "GTK_IM_MODULE"
            | "XMODIFIERS"
            | "GDK_BACKEND"
            | "GDK_SCALE"
            | "GDK_DPI_SCALE"
            | "XCURSOR_THEME"
            | "XCURSOR_SIZE"
            | "WEBKIT_DISABLE_DMABUF_RENDERER"
            | "WEBKIT_DISABLE_COMPOSITING_MODE"
            | "LIBGL_ALWAYS_SOFTWARE"
    ) || name.starts_with("LC_")
        || name.starts_with("XDG_")
}

/// A list of folders without those inside `own`.
fn without_folder(list: &str, own: &str) -> String {
    let keep = list.split(':').filter(|d| !d.starts_with(own));
    keep.collect::<Vec<_>>().join(":")
}

/// Ask for the password, then start again with the right to read drives.
/// Returns once the new window's program is running.
pub fn relaunch() -> Result<(), String> {
    // An AppImage runs from a folder that is gone once this copy closes.
    let image = std::env::var_os("APPIMAGE").map(PathBuf::from);
    let exe = match image.filter(|p| p.is_file()) {
        Some(p) => p,
        None => std::env::current_exe().map_err(|e| e.to_string())?,
    };
    let by_hand = |why: &str| {
        format!(
            "{why} You can also start DiskWitness from a terminal with: sudo -E {:?}",
            exe
        )
    };
    let find = |name: &str| {
        [
            "/usr/bin",
            "/bin",
            "/usr/sbin",
            "/run/wrappers/bin",
            "/run/current-system/sw/bin",
        ]
        .iter()
        .map(|d| Path::new(d).join(name))
        .find(|p| p.is_file())
    };
    let (Some(pkexec), Some(setpriv), Some(env)) = (find("pkexec"), find("setpriv"), find("env"))
    else {
        return Err(by_hand(
            "To ask for your password, DiskWitness needs the system package pkexec (on some systems called polkit). Install it and try again.",
        ));
    };
    let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
    let mut c = Command::new(pkexec);
    c.arg(setpriv)
        .args([format!("--reuid={uid}"), format!("--regid={gid}")])
        .arg("--init-groups")
        .args([
            format!("--inh-caps={RIGHTS}"),
            format!("--ambient-caps={RIGHTS}"),
        ])
        .arg("--")
        .arg(env);
    // pkexec starts programs in root's folder.
    if let Some(home) = std::env::var_os("HOME") {
        let mut dir = std::ffi::OsString::from("--chdir=");
        dir.push(home);
        c.arg(dir);
    }
    // An AppImage points these at its own files, which the new copy brings
    // itself, and which mean nothing to pkexec.
    c.env_clear();
    let own = std::env::var("APPDIR").unwrap_or_default();
    for (k, v) in std::env::vars_os() {
        if k.to_str().is_some_and(is_desktop_setting) {
            let v = match v.to_str() {
                Some(v) if !own.is_empty() => without_folder(v, &own).into(),
                _ => v,
            };
            if v.is_empty() {
                continue;
            }
            let mut kv = k;
            kv.push("=");
            kv.push(v);
            c.arg(kv);
        }
    }
    let mut child = c.arg(&exe).spawn().map_err(|e| by_hand(&e.to_string()))?;
    // pkexec waits for the password, then becomes the program it starts.
    let comm = format!("/proc/{}/comm", child.id());
    let mut since: Option<Instant> = None;
    loop {
        if let Some(s) = child.try_wait().map_err(|e| e.to_string())? {
            return Err(match s.code() {
                Some(126) => "The password was not given.".into(),
                Some(127) => {
                    by_hand("The system did not allow it, or could not ask for the password.")
                }
                _ => by_hand("DiskWitness could not restart."),
            });
        }
        let name = std::fs::read_to_string(&comm).unwrap_or_default();
        if !matches!(name.trim(), "" | "pkexec" | "setpriv" | "env") {
            // Give it a moment, so that a program that fails at once is seen.
            if since.get_or_insert_with(Instant::now).elapsed() > Duration::from_millis(1500) {
                return Ok(());
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

pub fn drives() -> Vec<SourceEntry> {
    let mounts = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    drives_in(
        Path::new("/sys/block"),
        Path::new("/run/udev/data"),
        &mounts,
    )
}

/// One line of a small file, or nothing.
fn line(p: PathBuf) -> String {
    std::fs::read_to_string(p)
        .unwrap_or_default()
        .trim()
        .to_string()
}

/// Folders in the list of mounts write spaces and the like as `\040`.
fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let code = b
            .get(i + 1..i + 4)
            .filter(|_| b[i] == b'\\')
            .and_then(|d| std::str::from_utf8(d).ok())
            .and_then(|d| u8::from_str_radix(d, 8).ok());
        out.push(code.unwrap_or(b[i]));
        i += if code.is_some() { 4 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// udev writes the unusual characters of a label as `\x20`.
fn unhex(s: &str) -> String {
    let mut out = Vec::with_capacity(s.len());
    let mut rest = s.as_bytes();
    while let Some((&b, tail)) = rest.split_first() {
        let code = tail
            .get(..3)
            .filter(|d| b == b'\\' && d[0] == b'x')
            .and_then(|d| std::str::from_utf8(&d[1..]).ok())
            .and_then(|d| u8::from_str_radix(d, 16).ok());
        out.push(code.unwrap_or(b));
        rest = if code.is_some() { &tail[3..] } else { tail };
    }
    String::from_utf8_lossy(&out).trim().to_string()
}

struct Mount<'a> {
    number: &'a str,
    device: String,
    folder: String,
    fs: &'a str,
}

fn mounts_of(list: &str) -> Vec<Mount<'_>> {
    list.lines()
        .filter_map(|l| {
            let (left, right) = l.split_once(" - ")?;
            let mut left = left.split(' ').skip(2);
            let number = left.next()?;
            let folder = unescape(left.nth(1)?);
            let mut right = right.split(' ');
            Some(Mount {
                number,
                folder,
                fs: right.next()?,
                device: unescape(right.next()?),
            })
        })
        .collect()
}

/// A file system's usual name.
fn fs_name(id: &str) -> &str {
    match id {
        "ntfs" | "ntfs3" | "fuseblk" => "NTFS",
        "vfat" => "FAT",
        "exfat" => "exFAT",
        "btrfs" => "Btrfs",
        "xfs" => "XFS",
        "hfsplus" => "HFS+",
        "apfs" => "APFS",
        "BitLocker" => "BitLocker, locked",
        "crypto_LUKS" => "LUKS, locked",
        "LVM2_member" => "Part of an LVM group",
        "linux_raid_member" => "Part of a RAID array",
        "iso9660" | "udf" => "Disc",
        "" => "No known file system",
        other => other,
    }
}

fn drives_in(block: &Path, udev: &Path, mounts: &str) -> Vec<SourceEntry> {
    let mounts = mounts_of(mounts);
    let mut names: Vec<String> = std::fs::read_dir(block)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    // sda before sdaa, nvme0n1 before nvme10n1.
    names.sort_by_key(|n| (n.len(), n.clone()));

    // One volume: a partition, or a drive without partitions.
    let volume = |name: &str, at: &Path, removable: bool| -> Option<SourceEntry> {
        let size = line(at.join("size")).parse::<u64>().unwrap_or(0) * 512;
        let number = line(at.join("dev"));
        let info = line(udev.join(format!("b{number}")));
        let known = |k: &str| {
            info.lines()
                .find_map(|l| l.strip_prefix("E:")?.strip_prefix(k)?.strip_prefix('='))
                .unwrap_or("")
        };
        // LVM and unlocked volumes have a readable name of their own.
        let own = line(at.join("dm/name"));
        let path = if own.is_empty() {
            format!("/dev/{name}")
        } else {
            format!("/dev/mapper/{own}")
        };
        let mount = mounts
            .iter()
            .find(|m| m.device == path || m.number == number);
        let fs = mount.map_or(known("ID_FS_TYPE"), |m| m.fs);
        // An extended partition, which only holds others, shows as two sectors.
        if fs == "swap" || size <= 1024 {
            return None;
        }
        let label = unhex(known("ID_FS_LABEL_ENC"));
        let title = if !label.is_empty() {
            label
        } else if !own.is_empty() {
            own
        } else {
            name.to_string()
        };
        Some(SourceEntry {
            detail: format!(
                "{} · {}",
                fs_name(fs),
                mount.map_or("not mounted".into(), |m| m.folder.clone())
            ),
            path,
            mount: mount
                .map(|m| m.folder.clone())
                .filter(|f| !f.starts_with("/boot") && !f.starts_with("/efi")),
            kind: "volume",
            title,
            size,
            removable,
        })
    };

    let (mut disks, mut volumes) = (Vec::new(), Vec::new());
    for name in names {
        let at = block.join(&name);
        let skip = ["loop", "ram", "zram", "fd"].iter().any(|p| {
            name.strip_prefix(p)
                .is_some_and(|r| r.starts_with(|c: char| c.is_ascii_digit()))
        }) || name.contains("boot")
            || name.contains("rpmb")
            || line(at.join("hidden")) == "1";
        let size = line(at.join("size")).parse::<u64>().unwrap_or(0) * 512;
        if skip || size == 0 {
            continue;
        }
        if name.starts_with("dm-") {
            volumes.extend(volume(&name, &at, false));
            continue;
        }
        if name.starts_with("sr") {
            let info = line(udev.join(format!("b{}", line(at.join("dev")))));
            if info.lines().any(|l| l == "E:ID_CDROM_MEDIA=1") {
                volumes.extend(volume(&name, &at, true));
            }
            continue;
        }
        let real = at.canonicalize().unwrap_or_default();
        let real = real.to_string_lossy();
        let bus = if real.contains("/usb") {
            "USB"
        } else if name.starts_with("nvme") {
            "NVMe"
        } else if name.starts_with("mmcblk") {
            "Memory card"
        } else if name.starts_with("md") {
            "RAID array"
        } else if real.contains("/virtio") {
            "Virtual"
        } else if real.contains("/ata") {
            "SATA"
        } else {
            "Disk"
        };
        let removable = bus == "USB" || bus == "Memory card" || line(at.join("removable")) == "1";
        let mut parts: Vec<String> = std::fs::read_dir(&at)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().join("partition").exists())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        parts.sort_by_key(|n| (n.len(), n.clone()));
        let maker = line(at.join("device/vendor"));
        let model = line(at.join("device/model"));
        let model = match (model.as_str(), maker.as_str()) {
            ("", _) => line(at.join("device/name")),
            (m, v) if v.is_empty() || v == "ATA" || v.starts_with("0x") || m.starts_with(v) => {
                m.to_string()
            }
            (m, v) => format!("{v} {m}"),
        };
        disks.push(SourceEntry {
            path: format!("/dev/{name}"),
            mount: None,
            kind: "disk",
            title: if model.is_empty() {
                format!("{bus} {name}")
            } else {
                model
            },
            detail: format!("/dev/{name} · {bus} · {} partition(s)", parts.len()),
            size,
            removable,
        });
        if parts.is_empty() {
            // Many USB sticks hold one volume and no partition table.
            let info = line(udev.join(format!("b{}", line(at.join("dev")))));
            if info.lines().any(|l| l.starts_with("E:ID_FS_TYPE=")) {
                volumes.extend(volume(&name, &at, removable));
            }
        }
        for p in parts {
            volumes.extend(volume(&p, &at.join(&p), removable));
        }
    }
    disks.append(&mut volumes);
    disks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_copy_does_not_use_the_old_ones_files() {
        let own = "/tmp/.mount_Disk12";
        let path = "/tmp/.mount_Disk12/usr/bin:/usr/bin:/bin";
        assert_eq!(without_folder(path, own), "/usr/bin:/bin");
        assert_eq!(
            without_folder("unix:path=/run/bus", own),
            "unix:path=/run/bus"
        );
        assert_eq!(without_folder("/tmp/.mount_Disk12/x", own), "");
    }

    #[test]
    fn rights_are_read_from_the_status() {
        assert!(has_right(
            "Name:\tx\nCapEff:\t0000000000220002\n",
            SYS_ADMIN
        ));
        assert!(has_right("CapEff:\t000001ffffffffff\n", SYS_ADMIN));
        assert!(!has_right("CapEff:\t0000000000000000\n", SYS_ADMIN));
        assert!(!has_right("CapPrm:\t000001ffffffffff\n", SYS_ADMIN));
    }

    #[test]
    fn only_desktop_settings_are_passed_on() {
        for k in ["DISPLAY", "XDG_RUNTIME_DIR", "LC_ALL", "WAYLAND_DISPLAY"] {
            assert!(is_desktop_setting(k), "{k}");
        }
        for k in [
            "API_TOKEN",
            "LD_LIBRARY_PATH",
            "LD_PRELOAD",
            "APPDIR",
            "PWD",
        ] {
            assert!(!is_desktop_setting(k), "{k}");
        }
    }

    #[test]
    fn drives_and_volumes_are_listed() {
        let d = std::env::temp_dir().join(format!("dw-drives-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let put = |p: &str, text: &str| {
            let p = d.join(p);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        };
        for (n, dev, size) in [
            ("sda", "8:0", "2000"),
            ("sdaa", "65:160", "9000"),
            ("loop0", "7:0", "50"),
            ("sdb", "8:16", "0"),
            ("zram0", "252:0", "80"),
        ] {
            put(&format!("block/{n}/dev"), dev);
            put(&format!("block/{n}/size"), size);
        }
        put("block/sda/device/vendor", "ATA     \n");
        put("block/sda/device/model", "Samsung SSD 870 \n");
        put("block/sdaa/device/vendor", "SanDisk \n");
        put("block/sdaa/device/model", "Ultra\n");
        put("block/sdaa/removable", "1\n");
        for (n, dev, size) in [
            ("sda1", "8:1", "1000"),
            ("sda2", "8:2", "1500"),
            ("sda3", "8:3", "1600"),
            ("sda4", "8:4", "2"),
        ] {
            put(&format!("block/sda/{n}/partition"), "1");
            put(&format!("block/sda/{n}/dev"), dev);
            put(&format!("block/sda/{n}/size"), size);
        }
        put("block/dm-0/dev", "253:0");
        put("block/dm-0/size", "4000");
        put("block/dm-0/dm/name", "vg-home\n");
        put(
            "udev/b8:2",
            "S:disk\nE:ID_FS_TYPE=ntfs\nE:ID_FS_LABEL_ENC=My\\x20files\n",
        );
        put("udev/b8:3", "E:ID_FS_TYPE=swap\n");
        put("udev/b65:160", "E:ID_FS_TYPE=vfat\n");
        let mounts = "25 1 8:1 / / rw shared:1 - ext4 /dev/sda1 rw\n\
            30 25 0:41 /@home /home/my\\040data rw - btrfs /dev/mapper/vg-home rw\n";
        let all = drives_in(&d.join("block"), &d.join("udev"), mounts);
        std::fs::remove_dir_all(&d).unwrap();
        let got: Vec<_> = all
            .iter()
            .map(|e| {
                (
                    e.path.as_str(),
                    e.title.as_str(),
                    e.detail.as_str(),
                    e.mount.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                (
                    "/dev/sda",
                    "Samsung SSD 870",
                    "/dev/sda · Disk · 4 partition(s)",
                    None
                ),
                (
                    "/dev/sdaa",
                    "SanDisk Ultra",
                    "/dev/sdaa · Disk · 0 partition(s)",
                    None
                ),
                ("/dev/sda1", "sda1", "ext4 · /", Some("/")),
                ("/dev/sda2", "My files", "NTFS · not mounted", None),
                (
                    "/dev/mapper/vg-home",
                    "vg-home",
                    "Btrfs · /home/my data",
                    Some("/home/my data")
                ),
                ("/dev/sdaa", "sdaa", "FAT · not mounted", None),
            ]
        );
        assert!(all[1].removable && !all[0].removable);
        assert_eq!(all[0].size, 1_024_000);
    }
}
