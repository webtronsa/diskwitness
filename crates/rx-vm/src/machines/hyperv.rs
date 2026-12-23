//! Hyper-V, through its PowerShell module.

use super::{App, Attached, Disk, Machine, State};
use crate::tools::{powershell, ps_quoted, windows_folder};
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

/// The service program is there only if Hyper-V itself is on, and the module
/// only with its management tools.
pub fn tool() -> Option<PathBuf> {
    let s = windows_folder().join("System32");
    let module = s.join(r"WindowsPowerShell\v1.0\Modules\Hyper-V");
    (cfg!(windows) && s.join("vmms.exe").is_file() && module.is_dir())
        .then(|| s.join(r"WindowsPowerShell\v1.0\powershell.exe"))
}

pub fn list() -> Result<Vec<Machine>> {
    let v = powershell(
        "@{vms=@(Get-VM | ForEach-Object { @{name=\"$($_.Name)\";id=\"$($_.Id)\";state=\"$($_.State)\"} })}",
        &[],
    )
    .context("asking Hyper-V for its virtual machines (this needs an administrator)")?;
    let text = |v: &serde_json::Value| v.as_str().unwrap_or_default().to_string();
    Ok(v["vms"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|m| Machine {
            app: App::HyperV,
            name: text(&m["name"]),
            id: text(&m["id"]),
            state: match m["state"].as_str() {
                Some("Off") => State::Off,
                Some("Running") => State::Running,
                _ => State::Other,
            },
        })
        .collect())
}

pub fn attach(m: Machine, disk: &Disk) -> Result<Attached> {
    let v = powershell(
        r#"
$vm = Get-VM -Id $env:DW_ID
if ("$($vm.State)" -ne 'Off') { throw 'the virtual machine is not switched off; nothing was changed' }
if (@($vm | Get-VMHardDiskDrive | Where-Object { $_.Path -eq $env:DW_DISK }).Count) { throw 'this disk is already attached to that virtual machine' }
$added = $false
if (-not @($vm | Get-VMScsiController).Count) { $vm | Add-VMScsiController; $added = $true }
$d = $vm | Add-VMHardDiskDrive -ControllerType SCSI -Path $env:DW_DISK -Passthru
@{added=$added;controller=[int]$d.ControllerNumber;place=[int]$d.ControllerLocation}
"#,
        &[("DW_ID", m.id.as_str()), ("DW_DISK", disk.text.as_str())],
    )
    .context("Hyper-V did not attach the disk")?;
    let mut done = Vec::new();
    if v["added"] == true {
        done.push("added a SCSI controller".into());
    }
    done.push(format!(
        "attached {} to \"{}\" at SCSI controller {}, position {}",
        disk.text, m.name, v["controller"], v["place"]
    ));
    Ok(Attached {
        undo: undo(&m.id, disk),
        machine: m,
        created: false,
        done,
        notes: vec![],
    })
}

fn undo(id: &str, disk: &Disk) -> Vec<String> {
    vec![
        "In Hyper-V Manager: Settings, choose this hard drive, Remove. Or in PowerShell as administrator:".into(),
        format!(
            "Get-VM -Id {id} | Get-VMHardDiskDrive | Where-Object Path -eq {} | Remove-VMHardDiskDrive",
            ps_quoted(&disk.text)
        ),
    ]
}

pub fn create(name: &str, memory: u32, folder: Option<&Path>, disk: &Disk) -> Result<Attached> {
    let folder = folder.map(|f| f.display().to_string()).unwrap_or_default();
    let mb = memory.to_string();
    let v = powershell(
        r#"
$more = @{}
if ($env:DW_FOLDER) { $more.Path = $env:DW_FOLDER }
$vm = New-VM -Name $env:DW_NAME -Generation ([int]$env:DW_GEN) -MemoryStartupBytes ([int64]$env:DW_MEM * 1MB) -VHDPath $env:DW_DISK @more
try {
  $vm | Set-VMProcessor -Count ([Math]::Min(2, [Environment]::ProcessorCount))
  if ($env:DW_GEN -eq '2') { $vm | Set-VMFirmware -EnableSecureBoot Off }
} catch { $vm | Remove-VM -Force; throw }
@{id="$($vm.Id)"}
"#,
        &[
            ("DW_NAME", name),
            ("DW_GEN", if disk.uefi { "2" } else { "1" }),
            ("DW_MEM", mb.as_str()),
            ("DW_DISK", disk.text.as_str()),
            ("DW_FOLDER", folder.as_str()),
        ],
    )
    .context("Hyper-V did not make the virtual machine")?;
    let id = v["id"].as_str().unwrap_or_default().to_string();
    let mut undo = undo(&id, disk);
    undo.push(format!(
        "Then, to remove the new machine: Get-VM -Id {id} | Remove-VM"
    ));
    let mut notes = Vec::new();
    if disk.uefi {
        notes.push("Secure Boot is off in the new machine, so that systems other than Windows start as well. You can turn it on in its settings.".into());
    } else {
        notes.push("Hyper-V starts BIOS disks from an IDE controller only. If Windows 7 or older stops with a blue screen, its IDE driver is switched off.".into());
    }
    Ok(Attached {
        machine: Machine {
            app: App::HyperV,
            name: name.into(),
            id,
            state: State::Off,
        },
        created: true,
        done: vec![format!(
            "made the virtual machine \"{name}\" (generation {}, {memory} MB memory) with {} as its disk",
            if disk.uefi { 2 } else { 1 },
            disk.text
        )],
        undo,
        notes,
    })
}
