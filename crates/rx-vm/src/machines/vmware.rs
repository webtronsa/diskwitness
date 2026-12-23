//! VMware Workstation, Player and Fusion. Their virtual machines are text
//! files (.vmx) with `name = "value"` lines, which are changed directly after
//! a copy is made; no VMware program can add an existing disk.

use super::{App, Attached, Disk, Machine, State};
use crate::tools::{find, program_folders, run};
use anyhow::{bail, ensure, Context, Result};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

pub fn tool() -> Option<PathBuf> {
    let mut places = Vec::new();
    for exe in ["vmrun.exe", "vmware.exe", "vmplayer.exe"] {
        for d in program_folders() {
            for sub in ["VMware Workstation", "VMware Player", "VMware VIX"] {
                places.push(d.join("VMware").join(sub).join(exe));
            }
        }
    }
    places.push("/Applications/VMware Fusion.app/Contents/Public/vmrun".into());
    places.push("/Applications/VMware Fusion.app/Contents/Library/vmrun".into());
    ["vmrun", "vmware", "vmplayer"]
        .iter()
        .find_map(|n| find(&places, n))
}

type Settings = BTreeMap<String, String>;

fn parse(text: &str) -> Settings {
    text.lines()
        .filter_map(|l| {
            let (k, v) = l.split_once('=')?;
            let k = k.trim();
            if k.is_empty() || k.starts_with('#') {
                return None;
            }
            // Special characters are stored as |22 and so on.
            let v = v.trim().trim_matches('"').replace("|22", "\"");
            Some((k.to_lowercase(), v.replace("|7C", "|").replace("|7c", "|")))
        })
        .collect()
}

fn value(s: &str) -> String {
    s.replace('|', "|7C").replace('"', "|22")
}

fn home() -> PathBuf {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var).map(PathBuf::from).unwrap_or_default()
}

/// Where VMware puts new virtual machines.
fn own_folder() -> PathBuf {
    home().join(if cfg!(windows) {
        "Documents/Virtual Machines"
    } else if cfg!(target_os = "macos") {
        "Virtual Machines.localized"
    } else {
        "vmware"
    })
}

fn same(a: &Path, b: &Path) -> bool {
    a == b
        || match (a.canonicalize(), b.canonicalize()) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        }
}

fn running(tool: &Path) -> Vec<PathBuf> {
    if !tool.file_stem().is_some_and(|n| n == "vmrun") {
        return vec![];
    }
    run(tool, &["list"])
        .unwrap_or_default()
        .lines()
        .skip(1)
        .map(|l| PathBuf::from(l.trim()))
        .collect()
}

/// The .vmx files VMware remembers, and those in its usual folder.
pub fn list(tool: &Path) -> Result<Vec<Machine>> {
    let mut files: BTreeSet<PathBuf> = BTreeSet::new();
    let lists = [
        std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join("VMware/inventory.vmls")),
        Some(home().join(".vmware/inventory.vmls")),
        Some(home().join("Library/Application Support/VMware Fusion/vmInventory")),
    ];
    for f in lists.into_iter().flatten() {
        let text = std::fs::read(f).unwrap_or_default();
        files.extend(
            parse(&String::from_utf8_lossy(&text))
                .into_values()
                .map(PathBuf::from),
        );
    }
    for d in std::fs::read_dir(own_folder())
        .into_iter()
        .flatten()
        .flatten()
    {
        for f in std::fs::read_dir(d.path()).into_iter().flatten().flatten() {
            files.insert(f.path());
        }
    }
    files.retain(|f| f.extension().is_some_and(|e| e == "vmx") && f.is_file());
    let mut all: Vec<Machine> = Vec::new();
    let on = running(tool);
    for f in files {
        if all.iter().any(|m| same(Path::new(&m.id), &f)) {
            continue;
        }
        if let Ok(mut m) = open(&f) {
            if on.iter().any(|r| same(r, &f)) {
                m.state = State::Running;
            }
            all.push(m);
        }
    }
    Ok(all)
}

/// The machine, if `who` is the path of a .vmx file.
pub fn by_path(who: &str) -> Result<Option<Machine>> {
    let p = Path::new(who);
    if !p.extension().is_some_and(|e| e.eq_ignore_ascii_case("vmx")) || !p.is_file() {
        return Ok(None);
    }
    let mut m = open(&std::path::absolute(p)?)?;
    if let Some(t) = tool() {
        if running(&t).iter().any(|r| same(r, p)) {
            m.state = State::Running;
        }
    }
    Ok(Some(m))
}

fn open(vmx: &Path) -> Result<Machine> {
    let text = std::fs::read(vmx).with_context(|| format!("reading {}", vmx.display()))?;
    let s = parse(&String::from_utf8_lossy(&text));
    let stem = vmx.file_stem().unwrap_or_default().to_string_lossy();
    // VMware keeps a .lck folder beside the files it has open.
    let locked = vmx
        .parent()
        .and_then(|d| std::fs::read_dir(d).ok())
        .into_iter()
        .flatten()
        .flatten()
        .any(|e| e.path().extension().is_some_and(|x| x == "lck"));
    let asleep = s.get("checkpoint.vmstate").is_some_and(|v| !v.is_empty());
    Ok(Machine {
        app: App::VMware,
        name: s.get("displayname").cloned().unwrap_or(stem.into()),
        id: vmx.display().to_string(),
        state: if locked || asleep {
            State::Other
        } else {
            State::Off
        },
    })
}

/// The lines that add a disk, and its place such as "sata0:1".
fn lines(s: &Settings, disk: &str) -> Result<(Vec<String>, String)> {
    ensure!(
        !s.keys().any(|k| k.starts_with("encryption.")),
        "this virtual machine is encrypted, so its settings can only be changed in VMware: Settings, Add, Hard Disk, Use an existing virtual disk"
    );
    let version: u32 = s
        .get("virtualhw.version")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    ensure!(
        version >= 10,
        "this virtual machine is of an old kind without SATA (hardware version {version}). In VMware choose Manage, Change Hardware Compatibility, then try again"
    );
    let on = |k: &str| s.get(k).is_some_and(|v| v.eq_ignore_ascii_case("true"));
    let any = |start: &str| s.keys().any(|k| k.starts_with(start));
    let mut out = Vec::new();
    let mut place = None;
    for c in 0..4 {
        if on(&format!("sata{c}.present")) {
            // A place with any setting at all is left alone.
            if let Some(p) = (0..30).find(|p| !any(&format!("sata{c}:{p}."))) {
                place = Some(format!("sata{c}:{p}"));
                break;
            }
        }
    }
    if place.is_none() {
        let c = (0..4)
            .find(|c| !any(&format!("sata{c}.")) && !any(&format!("sata{c}:")))
            .context("this virtual machine has no room for another SATA disk")?;
        out.push(format!("sata{c}.present = \"TRUE\""));
        place = Some(format!("sata{c}:0"));
    }
    let place = place.unwrap_or_default();
    out.push(format!("{place}.fileName = \"{}\"", value(disk)));
    out.push(format!("{place}.present = \"TRUE\""));
    Ok((out, place))
}

/// A new copy of the file beside it, never over an older one.
fn backup(vmx: &Path, bytes: &[u8]) -> Result<PathBuf> {
    use std::io::Write;
    for n in 1..1000 {
        let mut name = vmx.file_name().unwrap_or_default().to_os_string();
        name.push(format!(".backup{n}"));
        let to = vmx.with_file_name(name);
        match std::fs::File::create_new(&to) {
            Ok(mut f) => {
                f.write_all(bytes)?;
                f.sync_all()?;
                return Ok(to);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e).context("making a backup of the .vmx file"),
        }
    }
    bail!("there are too many backups beside {}", vmx.display())
}

pub fn attach(m: Machine, disk: &Disk) -> Result<Attached> {
    let vmx = PathBuf::from(&m.id);
    let old = std::fs::read(&vmx).with_context(|| format!("reading {}", vmx.display()))?;
    let s = parse(&String::from_utf8_lossy(&old));
    let dir = vmx.parent().unwrap_or(Path::new(""));
    let used = s
        .iter()
        .any(|(k, v)| k.ends_with(".filename") && same(&dir.join(v), &disk.path));
    ensure!(!used, "this disk is already attached to \"{}\"", m.name);
    let utf8 = s
        .get(".encoding")
        .is_some_and(|e| e.eq_ignore_ascii_case("utf-8"));
    ensure!(
        utf8 || disk.text.is_ascii(),
        "this virtual machine's file cannot hold the path of the disk; move the disk to a folder whose name has only plain letters"
    );
    let (add, place) = lines(&s, &disk.text)?;

    let end = if old.windows(2).any(|w| w == b"\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut new = old.clone();
    if !new.is_empty() && !new.ends_with(b"\n") {
        new.extend(end.as_bytes());
    }
    for l in &add {
        new.extend(l.as_bytes());
        new.extend(end.as_bytes());
    }
    let saved = backup(&vmx, &old)?;
    if let Err(e) = std::fs::write(&vmx, &new) {
        let _ = std::fs::write(&vmx, &old);
        return Err(e).with_context(|| {
            format!(
                "changing {}; the original is in {}",
                vmx.display(),
                saved.display()
            )
        });
    }
    Ok(Attached {
        done: vec![
            format!("saved a backup of the settings: {}", saved.display()),
            format!("attached {} to \"{}\" at {place}", disk.text, m.name),
        ],
        undo: vec![
            "In VMware: Settings, choose this hard disk, Remove. Or, with VMware closed:".into(),
            format!("remove these lines from {}: {}", m.id, add.join("; ")),
        ],
        machine: m,
        created: false,
        notes: vec![],
    })
}

fn new_settings(name: &str, memory: u32, disk: &Disk) -> String {
    let mut s = String::new();
    let mut set = |k: &str, v: &str| s.push_str(&format!("{k} = \"{}\"\n", value(v)));
    set(".encoding", "UTF-8");
    set("config.version", "8");
    set("virtualHW.version", "16");
    set("displayName", name);
    set(
        "guestOS",
        if disk.windows {
            "windows9-64"
        } else {
            "other5xlinux-64"
        },
    );
    set("firmware", if disk.uefi { "efi" } else { "bios" });
    set("memsize", &memory.to_string());
    set("numvcpus", "2");
    set("pciBridge0.present", "TRUE");
    for n in 4..8 {
        set(&format!("pciBridge{n}.present"), "TRUE");
        set(&format!("pciBridge{n}.virtualDev"), "pcieRootPort");
        set(&format!("pciBridge{n}.functions"), "8");
    }
    set("vmci0.present", "TRUE");
    set("hpet0.present", "TRUE");
    set("usb.present", "TRUE");
    set("ehci.present", "TRUE");
    set("ethernet0.present", "TRUE");
    set("ethernet0.virtualDev", "e1000e");
    set("ethernet0.connectionType", "nat");
    set("ethernet0.startConnected", "FALSE");
    set("sata0.present", "TRUE");
    set("sata0:0.fileName", &disk.text);
    set("sata0:0.present", "TRUE");
    s
}

pub fn create(name: &str, memory: u32, folder: Option<&Path>, disk: &Disk) -> Result<Attached> {
    let base = folder.map_or_else(own_folder, Path::to_path_buf);
    std::fs::create_dir_all(&base)?;
    let dir = base.join(name);
    std::fs::create_dir(&dir).with_context(|| format!("making the folder {}", dir.display()))?;
    let vmx = dir.join(format!("{name}.vmx"));
    if let Err(e) = std::fs::write(&vmx, new_settings(name, memory, disk)) {
        let _ = std::fs::remove_file(&vmx);
        let _ = std::fs::remove_dir(&dir);
        return Err(e).with_context(|| format!("writing {}", vmx.display()));
    }
    crate::place::give_to_user(&dir);
    crate::place::give_to_user(&vmx);
    let id = vmx.display().to_string();
    Ok(Attached {
        done: vec![format!(
            "made the virtual machine \"{name}\" ({memory} MB memory, 2 processors) with {} as its disk",
            disk.text
        )],
        undo: vec![format!(
            "Remove the hard disk in the machine's settings in VMware, or delete the folder {}",
            dir.display()
        )],
        notes: vec![format!("Open it in VMware with File, Open: {id}")],
        machine: Machine {
            app: App::VMware,
            name: name.into(),
            id,
            state: State::Off,
        },
        created: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const VMX: &str = "#!/usr/bin/vmware\r\n.encoding = \"UTF-8\"\r\nconfig.version = \"8\"\r\n\
        virtualHW.version = \"19\"\r\ndisplayName = \"Old |22PC|22\"\r\nscsi0.present = \"TRUE\"\r\n\
        scsi0:0.fileName = \"Old PC.vmdk\"\r\nscsi0:0.present = \"TRUE\"\r\nsata0.present = \"TRUE\"\r\n\
        sata0:1.present = \"TRUE\"\r\nsata0:1.deviceType = \"cdrom-raw\"\r\ncheckpoint.vmState = \"\"\r\n";

    fn disk(dir: &Path, name: &str) -> Disk {
        let path = dir.join(name);
        std::fs::write(&path, b"x").unwrap();
        Disk {
            text: path.to_str().unwrap().into(),
            path,
            uefi: true,
            windows: true,
        }
    }

    #[test]
    fn adds_a_disk_and_keeps_the_rest() {
        let t = tempfile::tempdir().unwrap();
        let vmx = t.path().join("a.vmx");
        std::fs::write(&vmx, VMX).unwrap();
        let d = disk(t.path(), "new disk.vmdk");
        let m = by_path(vmx.to_str().unwrap()).unwrap().unwrap();
        assert_eq!((m.name.as_str(), m.state), ("Old \"PC\"", State::Off));
        let a = attach(m.clone(), &d).unwrap();
        let new = std::fs::read_to_string(&vmx).unwrap();
        assert_eq!(
            new,
            format!(
                "{VMX}sata0:0.fileName = \"{}\"\r\nsata0:0.present = \"TRUE\"\r\n",
                d.text
            )
        );
        assert_eq!(
            std::fs::read_to_string(t.path().join("a.vmx.backup1")).unwrap(),
            VMX
        );
        assert!(a.undo[1].contains("sata0:0"));
        assert!(attach(m.clone(), &d).is_err(), "the same disk twice");
        attach(m, &disk(t.path(), "b.vmdk")).unwrap();
        let s = parse(&std::fs::read_to_string(&vmx).unwrap());
        assert!(s["sata0:2.filename"].ends_with("b.vmdk"));
        assert!(t.path().join("a.vmx.backup2").exists());
    }

    #[test]
    fn a_controller_is_added_if_needed() {
        let s = parse("virtualHW.version = \"10\"\nsata0.present = \"FALSE\"\n");
        let (l, p) = lines(&s, "/x|\"y.vmdk").unwrap();
        assert_eq!(p, "sata1:0");
        assert_eq!(l[0], "sata1.present = \"TRUE\"");
        assert_eq!(l[1], "sata1:0.fileName = \"/x|7C|22y.vmdk\"");
        assert!(lines(&parse("virtualHW.version = \"8\"\n"), "x").is_err());
        let s = parse("virtualHW.version = \"19\"\nencryption.keySafe = \"x\"\n");
        assert!(lines(&s, "x")
            .unwrap_err()
            .to_string()
            .contains("encrypted"));
    }

    #[test]
    fn open_or_sleeping_machines_are_not_off() {
        let t = tempfile::tempdir().unwrap();
        let vmx = t.path().join("a.vmx");
        std::fs::write(&vmx, VMX.replace("vmState = \"\"", "vmState = \"a.vmss\"")).unwrap();
        assert_eq!(open(&vmx).unwrap().state, State::Other);
        std::fs::write(&vmx, VMX).unwrap();
        std::fs::create_dir(t.path().join("a.vmx.lck")).unwrap();
        assert_eq!(open(&vmx).unwrap().state, State::Other);
    }

    #[test]
    fn new_machines() {
        let t = tempfile::tempdir().unwrap();
        let d = disk(t.path(), "n.vmdk");
        let a = create("Büro & co", 2048, Some(t.path()), &d).unwrap();
        let s = parse(&std::fs::read_to_string(&a.machine.id).unwrap());
        assert_eq!(s["displayname"], "Büro & co");
        assert_eq!(
            (s["firmware"].as_str(), s["memsize"].as_str()),
            ("efi", "2048")
        );
        assert_eq!(s["ethernet0.startconnected"], "FALSE");
        assert_eq!(s["sata0:0.filename"], d.text);
        assert!(create("Büro & co", 2048, Some(t.path()), &d).is_err());
    }
}
