//! VirtualBox, VMware and Hyper-V: find them, list their virtual machines and
//! attach a virtual disk. Machines are never started or stopped, a machine
//! that is not switched off is refused, and disks it already has stay as they
//! are.

mod hyperv;
mod vbox;
mod vmware;

use crate::format::Format;
use anyhow::{bail, ensure, Context, Result};
use rx_media::FileSource;
use rx_partition::{Partition, Scheme};
use serde::Serialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum App {
    VirtualBox,
    VMware,
    HyperV,
}

impl App {
    pub const ALL: [App; 3] = [App::VirtualBox, App::VMware, App::HyperV];

    pub fn name(self) -> &'static str {
        match self {
            App::VirtualBox => "VirtualBox",
            App::VMware => "VMware",
            App::HyperV => "Hyper-V",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        let s = s.replace('-', "");
        Self::ALL
            .into_iter()
            .find(|a| a.name().replace('-', "").eq_ignore_ascii_case(&s))
    }

    /// The best format for this program first, then others it can write to.
    pub fn formats(self) -> &'static [Format] {
        match self {
            App::VirtualBox => &[Format::Vdi, Format::Vmdk, Format::Vhd],
            App::VMware => &[Format::Vmdk],
            App::HyperV => &[Format::Vhdx, Format::Vhd],
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Detected {
    pub app: App,
    pub name: &'static str,
    /// Its command-line program, if the app is installed.
    pub tool: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Off,
    Running,
    /// Paused, asleep or in between: it may still hold its disks open.
    Other,
}

#[derive(Debug, Clone, Serialize)]
pub struct Machine {
    pub app: App,
    pub name: String,
    /// VirtualBox and Hyper-V: its identifier. VMware: the .vmx file.
    pub id: String,
    pub state: State,
}

/// Which virtual machine gets the disk.
#[derive(Debug, Clone)]
pub enum Target {
    /// Its id, or its name if only one has that name.
    Existing(String),
    New {
        name: String,
        memory_mb: u32,
        /// Where to keep it; `None` is the program's own folder.
        folder: Option<PathBuf>,
    },
}

/// Memory for a new machine unless the user chooses.
pub const MEMORY_MB: u32 = 4096;

/// What was done.
#[derive(Debug, Clone, Serialize)]
pub struct Attached {
    pub machine: Machine,
    /// The machine was made for this disk.
    pub created: bool,
    pub done: Vec<String>,
    /// How to detach the disk. The file itself is not deleted.
    pub undo: Vec<String>,
    pub notes: Vec<String>,
}

/// The disk to attach, as the parts for each program need it.
struct Disk {
    path: PathBuf,
    /// The same, as text.
    text: String,
    uefi: bool,
    windows: bool,
}

/// Which programs are installed.
pub fn detect() -> Vec<Detected> {
    App::ALL
        .into_iter()
        .map(|app| Detected {
            app,
            name: app.name(),
            tool: tool(app),
        })
        .collect()
}

fn tool(app: App) -> Option<PathBuf> {
    match app {
        App::VirtualBox => vbox::tool(),
        App::VMware => vmware::tool(),
        App::HyperV => hyperv::tool(),
    }
}

/// The virtual machines of one program.
pub fn list(app: App) -> Result<Vec<Machine>> {
    let tool =
        tool(app).with_context(|| format!("{} was not found on this computer", app.name()))?;
    match app {
        App::VirtualBox => vbox::list(&tool),
        App::VMware => vmware::list(&tool),
        App::HyperV => hyperv::list(),
    }
}

/// Attach the virtual disk `disk`. From then on the machine writes to that
/// file.
pub fn attach(disk: &Path, app: App, to: &Target) -> Result<Attached> {
    let (disk, mut notes) = look(disk, app)?;
    // VMware's machines are files, so they can be changed without it.
    let direct = match to {
        Target::Existing(m) if app == App::VMware => vmware::by_path(m)?,
        _ => None,
    };
    let found = match tool(app) {
        Some(t) => Some(t),
        None if direct.is_some() => None,
        None => bail!("{} was not found on this computer", app.name()),
    };
    let tool = found.as_deref().unwrap_or(Path::new(""));
    let mut done = match to {
        Target::Existing(who) => {
            let m = match direct {
                Some(m) => m,
                None => pick(list(app)?, who)?,
            };
            match m.state {
                State::Off => {}
                State::Running => bail!(
                    "\"{}\" is running. Shut it down first, then attach the disk; nothing was changed",
                    m.name
                ),
                State::Other => bail!(
                    "\"{}\" is not fully shut down: it is paused, asleep, or open in {}. Shut it down first, then attach the disk; nothing was changed",
                    m.name,
                    app.name()
                ),
            }
            match app {
                App::VirtualBox => vbox::attach(tool, m, &disk)?,
                App::VMware => vmware::attach(m, &disk)?,
                App::HyperV => hyperv::attach(m, &disk)?,
            }
        }
        Target::New {
            name,
            memory_mb,
            folder,
        } => {
            good_name(name)?;
            ensure!(
                (256..=1 << 20).contains(memory_mb) && memory_mb.is_multiple_of(4),
                "memory must be between 256 and 1048576 MB, in steps of 4"
            );
            ensure!(
                !list(app)?.iter().any(|m| m.name.eq_ignore_ascii_case(name)),
                "there is already a virtual machine named \"{name}\"; choose another name"
            );
            if let Some(f) = folder {
                ensure!(f.is_dir(), "the folder {} does not exist", f.display());
            }
            let folder = folder.as_deref().map(std::path::absolute).transpose()?;
            let made = match app {
                App::VirtualBox => vbox::create(tool, name, *memory_mb, folder.as_deref(), &disk)?,
                App::VMware => vmware::create(name, *memory_mb, folder.as_deref(), &disk)?,
                App::HyperV => hyperv::create(name, *memory_mb, folder.as_deref(), &disk)?,
            };
            notes.push(format!(
                "The new machine starts with {} and has its network cable unplugged, so that a copy of a computer does not meet the original on the network. Plug it in when you are ready.",
                if disk.uefi { "UEFI" } else { "BIOS" }
            ));
            made
        }
    };
    notes.push("The virtual machine writes to this file as soon as it runs, never to the original drive. To keep an unchanged copy, copy the file before the first start.".into());
    notes.append(&mut done.notes);
    done.notes = notes;
    Ok(done)
}

/// Check the file and see what a machine needs to start from it.
fn look(path: &Path, app: App) -> Result<(Disk, Vec<String>)> {
    let path = std::path::absolute(path)?;
    ensure!(path.is_file(), "{} was not found", path.display());
    let text = path
        .to_str()
        .context("the path of the virtual disk holds characters that cannot be passed on")?
        .to_string();
    ensure!(
        !text.contains(char::is_control),
        "the path of the virtual disk holds characters that cannot be passed on"
    );
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let format = Format::parse(ext);
    if !format.is_some_and(|f| app.formats().contains(&f)) {
        let ok: Vec<&str> = app.formats().iter().map(|f| f.name()).collect();
        bail!(
            "{} needs a {} file; convert the drive again to that format",
            app.name(),
            ok.join(" or ")
        );
    }
    ensure!(
        rx_media::vdisk::open(&path)?.is_some(),
        "{} is not a virtual disk",
        path.display()
    );
    ensure!(
        !path.metadata()?.permissions().readonly(),
        "{} is marked read-only, and a virtual machine must write to its disk. Keep this file as it is and attach a copy",
        path.display()
    );
    let src = FileSource::open_raw(&path)?;
    let table = rx_partition::read_table(&src)
        .map(|t| t.partitions)
        .unwrap_or_default();
    let efi = |p: &Partition| p.type_name == "EFI System";
    let mut notes = Vec::new();
    if !table
        .iter()
        .any(|p| p.bootable && p.scheme == Scheme::Mbr || efi(p))
    {
        notes.push("This disk holds no system to start; it only adds its files to a virtual machine that has one.".into());
    }
    let disk = Disk {
        uefi: table.iter().any(|p| p.scheme == Scheme::Gpt),
        windows: table
            .iter()
            .any(|p| p.type_name.starts_with("Microsoft") || p.type_id == "0x07"),
        path,
        text,
    };
    Ok((disk, notes))
}

fn pick(all: Vec<Machine>, who: &str) -> Result<Machine> {
    let mut hits: Vec<Machine> = all
        .into_iter()
        .filter(|m| m.name == who || m.id.eq_ignore_ascii_case(who))
        .collect();
    ensure!(
        hits.len() < 2,
        "more than one virtual machine is named \"{who}\"; use its id instead: {}",
        hits.iter()
            .map(|m| m.id.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    );
    hits.pop()
        .with_context(|| format!("there is no virtual machine named \"{who}\""))
}

/// Names become folder and file names.
fn good_name(n: &str) -> Result<()> {
    ensure!(
        !n.trim().is_empty() && n.chars().count() <= 80,
        "a name needs 1 to 80 characters"
    );
    ensure!(
        !n.contains(|c: char| c.is_control() || "\\/:*?\"<>|".contains(c)),
        "a name cannot contain \\ / : * ? \" < > |"
    );
    ensure!(
        !n.starts_with(['-', '.', ' ']) && !n.ends_with(['.', ' ']),
        "a name cannot start with a dash, or start or end with a dot or space"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(name: &str, id: &str) -> Machine {
        Machine {
            app: App::VirtualBox,
            name: name.into(),
            id: id.into(),
            state: State::Off,
        }
    }

    #[test]
    fn names() {
        for n in ["Old PC", "Anna's laptop (2)", "Büro", "a&b; $(x)"] {
            good_name(n).unwrap();
        }
        for n in [
            "", " ", "-x", "--ostype", "../up", "a\\b", "a\nb", "a\"b", "x.", ".x",
        ] {
            assert!(good_name(n).is_err(), "{n:?}");
        }
        assert_eq!(App::parse("hyperv"), Some(App::HyperV));
        assert_eq!(App::parse("Hyper-V"), Some(App::HyperV));
    }

    #[test]
    fn picking() {
        let all = vec![m("a", "1"), m("b", "2"), m("b", "3")];
        assert_eq!(pick(all.clone(), "a").unwrap().id, "1");
        assert_eq!(pick(all.clone(), "3").unwrap().name, "b");
        assert!(pick(all.clone(), "b")
            .unwrap_err()
            .to_string()
            .contains("2, 3"));
        assert!(pick(all, "*").is_err());
    }

    #[test]
    fn unsuitable_files() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("x.vmdk");
        std::fs::write(&p, b"nothing").unwrap();
        assert!(look(&p, App::VMware).is_err());
        assert!(look(&p, App::HyperV)
            .err()
            .unwrap()
            .to_string()
            .contains("vhdx"));
    }
}
