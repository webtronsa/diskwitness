//! VirtualBox, through its VBoxManage program.

use super::{App, Attached, Disk, Machine, State};
use crate::tools::{find, program_folders, quoted, run};
use anyhow::{ensure, Context, Result};
use std::path::{Path, PathBuf};

pub fn tool() -> Option<PathBuf> {
    let mut places: Vec<PathBuf> = ["VBOX_MSI_INSTALL_PATH", "VBOX_INSTALL_PATH"]
        .iter()
        .filter_map(std::env::var_os)
        .map(|d| PathBuf::from(d).join("VBoxManage.exe"))
        .collect();
    for d in program_folders() {
        places.push(d.join(r"Oracle\VirtualBox\VBoxManage.exe"));
    }
    places.push("/Applications/VirtualBox.app/Contents/MacOS/VBoxManage".into());
    find(&places, "VBoxManage")
}

/// `"name" {id}` lines.
fn parse_list(out: &str) -> Vec<(String, String)> {
    out.lines()
        .filter_map(|l| {
            let (name, id) = l.trim().rsplit_once(" {")?;
            let name = name.strip_prefix('"')?.strip_suffix('"')?;
            Some((name.to_string(), id.strip_suffix('}')?.to_string()))
        })
        .collect()
}

/// `key="value"` lines; keys may have quotes too.
fn parse_info(out: &str) -> Vec<(String, String)> {
    let bare = |s: &str| {
        let s = s.trim();
        s.strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or(s)
            .to_string()
    };
    out.lines()
        .filter_map(|l| {
            // A controller's name in a key can hold an equals sign.
            let i = if l.starts_with('"') {
                l.find("\"=")? + 1
            } else {
                l.find('=')?
            };
            Some((bare(&l[..i]), bare(&l[i + 1..])))
        })
        .collect()
}

fn info(tool: &Path, id: &str) -> Result<Vec<(String, String)>> {
    Ok(parse_info(&run(
        tool,
        &["showvminfo", id, "--machinereadable"],
    )?))
}

fn get<'a>(info: &'a [(String, String)], key: &str) -> Option<&'a str> {
    info.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

pub fn list(tool: &Path) -> Result<Vec<Machine>> {
    Ok(parse_list(&run(tool, &["list", "vms"])?)
        .into_iter()
        .map(|(name, id)| {
            let i = info(tool, &id).unwrap_or_default();
            let state = match get(&i, "VMState") {
                Some("poweroff" | "aborted") => State::Off,
                Some("running") => State::Running,
                _ => State::Other,
            };
            Machine {
                app: App::VirtualBox,
                name,
                id,
                state,
            }
        })
        .collect())
}

/// Where a disk can go: controller, port, and whether that port is still to
/// be added.
#[derive(Debug, PartialEq)]
enum Slot {
    Free(String, u32),
    Grow(String, u32),
    /// There is no usable SATA controller; make one with this name.
    None(String),
}

fn slot(info: &[(String, String)]) -> Slot {
    const MOST: u32 = 30;
    let mut names = Vec::new();
    for i in 0..64 {
        let Some(name) = get(info, &format!("storagecontrollername{i}")) else {
            break;
        };
        names.push(name);
        if get(info, &format!("storagecontrollertype{i}")) != Some("IntelAhci") {
            continue;
        }
        let ports = get(info, &format!("storagecontrollerportcount{i}"))
            .and_then(|p| p.parse().ok())
            .unwrap_or(0)
            .min(MOST);
        let free = |p: &u32| {
            matches!(
                get(info, &format!("{name}-{p}-0")),
                None | Some("none" | "")
            )
        };
        if let Some(p) = (0..ports).find(free) {
            return Slot::Free(name.into(), p);
        }
        if ports < MOST {
            return Slot::Grow(name.into(), ports);
        }
    }
    let name = (1..)
        .map(|n| match n {
            1 => "SATA".to_string(),
            n => format!("SATA {n}"),
        })
        .find(|n| !names.iter().any(|x| x.eq_ignore_ascii_case(n)))
        .unwrap_or_default();
    Slot::None(name)
}

pub fn attach(tool: &Path, m: Machine, disk: &Disk) -> Result<Attached> {
    let i = info(tool, &m.id)?;
    let used = i
        .iter()
        .any(|(k, v)| !k.contains("ImageUUID") && Path::new(v) == disk.path && !v.is_empty());
    ensure!(!used, "this disk is already attached to \"{}\"", m.name);
    let mut done = Vec::new();
    let (name, port) = match slot(&i) {
        Slot::Free(name, port) => (name, port),
        Slot::Grow(name, port) => {
            let n = (port + 1).to_string();
            run(
                tool,
                &["storagectl", &m.id, "--name", &name, "--portcount", &n],
            )
            .context("adding a port to the SATA controller")?;
            done.push(format!("gave the controller \"{name}\" one more port"));
            (name, port)
        }
        Slot::None(name) => {
            add_sata(tool, &m.id, &name)?;
            done.push(format!("added a SATA controller named \"{name}\""));
            (name, 0)
        }
    };
    let at = port.to_string();
    let place = |medium| {
        [
            "storageattach",
            &m.id,
            "--storagectl",
            &name,
            "--port",
            &at,
            "--device",
            "0",
            "--type",
            "hdd",
            "--medium",
            medium,
        ]
    };
    run(tool, &place(&disk.text)).context("VirtualBox did not attach the disk")?;
    done.push(format!(
        "attached {} to \"{}\" at {name}, port {port}",
        disk.text, m.name
    ));
    let t = quoted(&tool.display().to_string());
    let undo = vec![
        "In VirtualBox: Settings, Storage, choose this disk, Remove attachment. Or as commands:"
            .into(),
        format!(
            "{t} storageattach {} --storagectl {} --port {port} --device 0 --medium none",
            m.id,
            quoted(&name)
        ),
        format!("{t} closemedium disk {}", quoted(&disk.text)),
    ];
    Ok(Attached {
        machine: m,
        created: false,
        done,
        undo,
        notes: vec![],
    })
}

fn add_sata(tool: &Path, id: &str, name: &str) -> Result<()> {
    run(
        tool,
        &[
            "storagectl",
            id,
            "--name",
            name,
            "--add",
            "sata",
            "--controller",
            "IntelAhci",
            "--portcount",
            "1",
        ],
    )
    .context("adding a SATA controller")?;
    Ok(())
}

pub fn create(
    tool: &Path,
    name: &str,
    memory: u32,
    folder: Option<&Path>,
    disk: &Disk,
) -> Result<Attached> {
    let kind = if disk.windows {
        "Windows10_64"
    } else {
        "Linux26_64"
    };
    let mut args = vec!["createvm", "--name", name, "--ostype", kind, "--register"];
    let folder = folder.map(|f| f.display().to_string());
    if let Some(f) = &folder {
        args.extend(["--basefolder", f]);
    }
    run(tool, &args).context("VirtualBox did not make the virtual machine")?;
    let m = super::pick(list(tool)?, name)?;
    let fill = || -> Result<Attached> {
        let memory = memory.to_string();
        run(
            tool,
            &[
                "modifyvm",
                &m.id,
                "--memory",
                &memory,
                "--cpus",
                "2",
                "--vram",
                "64",
                "--ioapic",
                "on",
                "--firmware",
                if disk.uefi { "efi64" } else { "bios" },
                "--nic1",
                "nat",
                "--cableconnected1",
                "off",
            ],
        )
        .context("setting up the virtual machine")?;
        attach(tool, m.clone(), disk)
    };
    let mut a = fill().inspect_err(|_| {
        // Only the empty machine: the disk was never attached to it.
        let _ = run(tool, &["unregistervm", &m.id, "--delete"]);
    })?;
    a.created = true;
    a.done.insert(
        0,
        format!("made the virtual machine \"{name}\" ({memory} MB memory, 2 processors)"),
    );
    a.undo.push(format!(
        "Then, to remove the new machine: {} unregistervm {}",
        quoted(&tool.display().to_string()),
        m.id
    ));
    Ok(a)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists() {
        let v = parse_list("\"Old \"PC\" {x}\" {1-2}\r\n\"b\" {3}\nnoise\n");
        assert_eq!(v[0], ("Old \"PC\" {x}".into(), "1-2".into()));
        assert_eq!(v[1], ("b".into(), "3".into()));
        assert_eq!(v.len(), 2);
    }

    #[test]
    fn finding_a_port() {
        let base = "name=\"x\"\nstoragecontrollername0=\"IDE\"\nstoragecontrollertype0=\"PIIX4\"\n\
            storagecontrollerportcount0=\"2\"\n";
        assert_eq!(slot(&parse_info(base)), Slot::None("SATA".into()));
        let sata = format!(
            "{base}storagecontrollername1=\"SA=TA\"\nstoragecontrollertype1=\"IntelAhci\"\n\
             storagecontrollerportcount1=\"2\"\n\"SA=TA-0-0\"=\"C:\\a.vdi\"\n\"SA=TA-ImageUUID-0-0\"=\"1\"\n"
        );
        let with = |s: &str| slot(&parse_info(&format!("{sata}\"SA=TA-1-0\"=\"{s}\"\n")));
        assert_eq!(with("none"), Slot::Free("SA=TA".into(), 1));
        assert_eq!(with("emptydrive"), Slot::Grow("SA=TA".into(), 2));
    }
}
