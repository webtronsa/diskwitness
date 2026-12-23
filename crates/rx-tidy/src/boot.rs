//! Why Windows does not start, and the Windows commands that repair it.
//!
//! The check only reads. Commands come from a fixed list: a person, or the AI
//! helper, chooses one by name and never writes one. Startup records are
//! copied before a command changes them.

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Disk {
    pub number: u32,
    pub name: String,
    /// `GPT`, `MBR` or `RAW`
    pub style: String,
    pub health: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Part {
    pub disk: u32,
    pub number: u32,
    pub letter: String,
    /// `\\?\Volume{…}\`
    pub path: String,
    pub gpt: String,
    pub active: bool,
    /// Holds the startup files of the running Windows
    pub system: bool,
    /// Holds the running Windows
    pub boot: bool,
    pub fs: String,
    pub health: String,
    pub free: u64,
    pub size: u64,
}

#[derive(Debug, Default, Deserialize)]
#[cfg_attr(not(windows), allow(dead_code))]
struct Layout {
    #[serde(default)]
    disks: Vec<Disk>,
    #[serde(default)]
    parts: Vec<Part>,
    error: Option<String>,
}

const ESP: &str = "c12a7328-f81f-11d2-ba4b-00a0c93ec93b";

/// What is wrong, by name, so that advice and tests do not depend on wording.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Problem {
    DiskFailing,
    NoBootPartition,
    BootFilesMissing,
    BootRecordsMissing,
    BootRecordsDamaged,
    SafeMode,
    VolumeErrors,
    WindowsFilesMissing,
    RegistryMissing,
    UpdateUnfinished,
    DiskFull,
}

#[derive(Debug, Clone, Serialize)]
pub struct Finding {
    pub problem: Problem,
    pub text: String,
}

/// One Windows installation, on this computer or on a drive from another one.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Install {
    /// Drive letter, such as `C`
    pub letter: String,
    pub this_pc: bool,
    pub disk: Disk,
    pub part: Part,
    /// Starts through UEFI, not the older BIOS way
    pub uefi: bool,
    /// Where its startup files are kept
    pub starts_from: Option<Part>,
    pub findings: Vec<Finding>,
}

impl Install {
    pub fn has(&self, p: Problem) -> bool {
        self.findings.iter().any(|f| f.problem == p)
    }
    fn add(&mut self, problem: Problem, text: impl Into<String>) {
        self.findings.push(Finding {
            problem,
            text: text.into(),
        });
    }
}

#[derive(Debug, Default, Serialize)]
pub struct Checkup {
    pub installs: Vec<Install>,
    /// Volumes that could not be read, for example while BitLocker locks them
    pub locked: Vec<String>,
}

// ---------------------------------------------------------------- commands

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Fix {
    CheckDisk,
    RepairDisk,
    RebuildBoot,
    BootCode,
    LeaveSafeMode,
    CheckFiles,
    RepairImage,
    RevertUpdate,
    EnableRecovery,
    OpenRecovery,
}

pub const FIXES: [Fix; 10] = [
    Fix::CheckDisk,
    Fix::RepairDisk,
    Fix::RebuildBoot,
    Fix::BootCode,
    Fix::LeaveSafeMode,
    Fix::CheckFiles,
    Fix::RepairImage,
    Fix::RevertUpdate,
    Fix::EnableRecovery,
    Fix::OpenRecovery,
];

impl Fix {
    pub fn id(self) -> &'static str {
        match self {
            Fix::CheckDisk => "check_disk",
            Fix::RepairDisk => "repair_disk",
            Fix::RebuildBoot => "rebuild_boot",
            Fix::BootCode => "boot_code",
            Fix::LeaveSafeMode => "leave_safe_mode",
            Fix::CheckFiles => "check_files",
            Fix::RepairImage => "repair_image",
            Fix::RevertUpdate => "revert_update",
            Fix::EnableRecovery => "enable_recovery",
            Fix::OpenRecovery => "open_recovery",
        }
    }
    pub fn from_id(id: &str) -> Option<Self> {
        FIXES.into_iter().find(|f| f.id() == id)
    }
    pub fn title(self) -> &'static str {
        match self {
            Fix::CheckDisk => "Check the drive for errors",
            Fix::RepairDisk => "Repair errors on the drive",
            Fix::RebuildBoot => "Rebuild the startup files",
            Fix::BootCode => "Rewrite the startup code (older BIOS PCs)",
            Fix::LeaveSafeMode => "Stop starting in safe mode",
            Fix::CheckFiles => "Check and repair Windows files",
            Fix::RepairImage => "Repair the Windows image",
            Fix::RevertUpdate => "Undo an unfinished update",
            Fix::EnableRecovery => "Switch the recovery tools on",
            Fix::OpenRecovery => "Open the recovery tools at the next restart",
        }
    }
    pub fn about(self) -> &'static str {
        match self {
            Fix::CheckDisk => "Reads the filesystem and lists errors. Changes nothing.",
            Fix::RepairDisk => "Corrects filesystem errors. Get lost files back first: a repair can make deleted files harder to recover.",
            Fix::RebuildBoot => "Copies fresh startup files from Windows and rebuilds the list of what to start. For 'no bootable device', a missing BCD, or errors such as 0xc000000f, 0xc0000034 and 0xc0000098. Does the work of bootrec /rebuildbcd. With BitLocker, have your recovery key ready: the next start may ask for it.",
            Fix::BootCode => "Writes standard startup code to the drive. For 'BOOTMGR is missing' or 'Missing operating system'. Does the work of bootrec /fixmbr and /fixboot. With BitLocker, have your recovery key ready.",
            Fix::LeaveSafeMode => "Removes the setting that makes Windows start in safe mode every time.",
            Fix::CheckFiles => "Compares Windows' own files with the originals and replaces damaged ones. For blue screens and crashes while starting. Takes 10 to 30 minutes.",
            Fix::RepairImage => "Repairs the store that damaged Windows files are replaced from, through Windows Update. Use it if the file check could not repair everything.",
            Fix::RevertUpdate => "Takes back an update that stopped halfway, for a PC that keeps restarting with 'undoing changes'.",
            Fix::EnableRecovery => "Turns on the recovery tools that Windows opens after failed starts.",
            Fix::OpenRecovery => "The next restart opens the blue recovery screen, with Startup Repair, System Restore and Command Prompt. Does not restart now. With BitLocker, have your recovery key ready.",
        }
    }
    pub fn changes(self) -> bool {
        self != Fix::CheckDisk
    }
    /// Changes the startup records, which are copied first.
    pub fn touches_boot(self) -> bool {
        matches!(self, Fix::RebuildBoot | Fix::BootCode | Fix::LeaveSafeMode)
    }
}

/// `S:` stands for the partition with the startup files, which gets a letter
/// only while the command runs.
pub fn command(fix: Fix, i: &Install) -> Option<Vec<String>> {
    let l = &i.letter;
    let part = i.starts_from.as_ref();
    let v = match (fix, i.this_pc) {
        (Fix::CheckDisk, _) => vec!["chkdsk".into(), format!("{l}:")],
        // A volume in use cannot be repaired the full way.
        (Fix::RepairDisk, true) => vec!["chkdsk".into(), format!("{l}:"), "/scan".into()],
        (Fix::RepairDisk, false) => vec!["chkdsk".into(), format!("{l}:"), "/f".into()],
        // Without /v, bcdboot does not say why it failed.
        (Fix::RebuildBoot, true) => {
            vec!["bcdboot".into(), format!("{l}:\\Windows"), "/v".into()]
        }
        (Fix::RebuildBoot, false) => {
            part?;
            vec![
                "bcdboot".into(),
                format!("{l}:\\Windows"),
                "/s".into(),
                "S:".into(),
                "/f".into(),
                if i.uefi { "UEFI" } else { "BIOS" }.into(),
                "/v".into(),
            ]
        }
        (Fix::BootCode, _) if i.uefi => return None,
        (Fix::BootCode, this_pc) => {
            part?;
            let to = if this_pc { "SYS" } else { "S:" };
            vec!["bootsect".into(), "/nt60".into(), to.into(), "/mbr".into()]
        }
        (Fix::LeaveSafeMode, true) => {
            if !i.has(Problem::SafeMode) {
                return None;
            }
            vec![
                "bcdedit".into(),
                "/deletevalue".into(),
                "{current}".into(),
                "safeboot".into(),
            ]
        }
        (Fix::CheckFiles, true) => vec!["sfc".into(), "/scannow".into()],
        (Fix::CheckFiles, false) => vec![
            "sfc".into(),
            "/scannow".into(),
            format!("/offbootdir={l}:\\"),
            format!("/offwindir={l}:\\Windows"),
        ],
        (Fix::RepairImage, true) => vec![
            "dism".into(),
            "/Online".into(),
            "/Cleanup-Image".into(),
            "/RestoreHealth".into(),
        ],
        // Undoing an update works only on a Windows that is not running.
        (Fix::RevertUpdate, false) => vec![
            "dism".into(),
            format!("/Image:{l}:\\"),
            "/Cleanup-Image".into(),
            "/RevertPendingActions".into(),
        ],
        (Fix::EnableRecovery, true) => vec!["reagentc".into(), "/enable".into()],
        (Fix::OpenRecovery, true) => vec!["reagentc".into(), "/boottore".into()],
        _ => return None,
    };
    Some(v)
}

#[derive(Debug, Clone, Serialize)]
pub struct Step {
    pub fix: Fix,
    pub title: &'static str,
    pub about: &'static str,
    /// Exactly what will run
    pub command: String,
    pub changes: bool,
    /// Fits what the check found
    pub suggested: bool,
}

/// What can be done for this Windows, the best match for its problems first.
pub fn steps(i: &Install) -> Vec<Step> {
    use Problem::*;
    let mut want: Vec<Fix> = Vec::new();
    // Repairs strain a dying drive; it must be copied first.
    if !i.has(DiskFailing) {
        for (problem, fixes) in [
            (VolumeErrors, &[Fix::CheckDisk, Fix::RepairDisk][..]),
            (BootFilesMissing, &[Fix::RebuildBoot, Fix::BootCode]),
            (BootRecordsMissing, &[Fix::RebuildBoot]),
            (BootRecordsDamaged, &[Fix::RebuildBoot]),
            (SafeMode, &[Fix::LeaveSafeMode]),
            (UpdateUnfinished, &[Fix::RevertUpdate]),
            (WindowsFilesMissing, &[Fix::CheckFiles, Fix::RepairImage]),
        ] {
            if i.has(problem) {
                want.extend(fixes);
            }
        }
    }
    let mut out: Vec<(usize, Step)> = FIXES
        .into_iter()
        .filter_map(|fix| {
            let at = want.iter().position(|w| *w == fix);
            Some((
                at.unwrap_or(usize::MAX),
                Step {
                    fix,
                    title: fix.title(),
                    about: fix.about(),
                    command: command(fix, i)?.join(" "),
                    changes: fix.changes(),
                    suggested: at.is_some(),
                },
            ))
        })
        .collect();
    out.sort_by_key(|(n, _)| *n);
    out.into_iter().map(|(_, s)| s).collect()
}

/// What the check found, in words, for the AI helper.
pub fn facts(i: &Install) -> String {
    let mut s = format!(
        "Windows is on drive {}: ({}). Drive: {}, health {}. It starts through {}.\n",
        i.letter,
        if i.this_pc {
            "the PC that is running now, so it does start at present"
        } else {
            "a drive from another PC, connected to this one"
        },
        i.disk.name,
        i.disk.health,
        if i.uefi { "UEFI" } else { "BIOS" },
    );
    if i.findings.is_empty() {
        s.push_str("The files needed to start are all there.\n");
    }
    for f in &i.findings {
        s.push_str(&format!("Problem: {}\n", f.text));
    }
    for t in steps(i).iter().filter(|t| t.suggested) {
        s.push_str(&format!("Fits this problem: {}\n", t.fix.id()));
    }
    s
}

// ------------------------------------------------------------------ check

/// `\\?\Volume{…}` paths take no forward slashes.
fn under(at: &Path, file: &str) -> PathBuf {
    file.split('/').fold(at.to_path_buf(), |p, f| p.join(f))
}

/// Looks at the files of one installation. `at` is its drive, `boot` the
/// partition it starts from.
fn look(i: &mut Install, at: &Path, boot: Option<&Path>) {
    let has = |p: &Path| std::fs::metadata(p).is_ok_and(|m| m.len() > 0);
    let win = at.join("Windows");
    let sys = win.join("System32");
    if !matches!(i.disk.health.as_str(), "" | "Healthy" | "Unknown") {
        i.add(
            Problem::DiskFailing,
            "The drive reports that it is failing. Make a full copy of it before anything else.",
        );
    }
    if !matches!(i.part.health.as_str(), "" | "Healthy" | "Unknown") {
        i.add(
            Problem::VolumeErrors,
            "Windows has marked this volume as having errors.",
        );
    }
    let loader = if i.uefi { "winload.efi" } else { "winload.exe" };
    let gone: Vec<&str> = [loader, "ntoskrnl.exe", "hal.dll"]
        .into_iter()
        .filter(|f| !has(&sys.join(f)))
        .collect();
    if !gone.is_empty() {
        i.add(
            Problem::WindowsFilesMissing,
            format!("Windows files are missing: {}.", gone.join(", ")),
        );
    }
    let hives: Vec<&str> = ["SYSTEM", "SOFTWARE"]
        .into_iter()
        .filter(|h| !has(&sys.join("config").join(h)))
        .collect();
    if !hives.is_empty() {
        i.add(Problem::RegistryMissing, format!(
            "Parts of the Windows registry are missing or empty: {}. No command here can bring them back; use System Restore from the recovery tools, or a backup.",
            hives.join(", ")
        ));
    }
    if !i.this_pc && has(&win.join("WinSxS").join("pending.xml")) {
        i.add(
            Problem::UpdateUnfinished,
            "A Windows update stopped halfway.",
        );
    }
    if i.part.size > 0 && i.part.free < 500_000_000 {
        i.add(
            Problem::DiskFull,
            "The Windows drive is almost full, which can stop Windows from starting.",
        );
    }
    let Some(boot) = boot else {
        i.add(Problem::NoBootPartition, if i.uefi {
            "The small partition that starts Windows (EFI System Partition) was not found on this drive. Look for lost partitions first."
        } else {
            "No partition on this drive is marked active, so an older BIOS PC cannot start from it."
        });
        return;
    };
    let (manager, store) = if i.uefi {
        ("EFI/Microsoft/Boot/bootmgfw.efi", "EFI/Microsoft/Boot/BCD")
    } else {
        ("bootmgr", "Boot/BCD")
    };
    if !has(&under(boot, manager)) {
        i.add(
            Problem::BootFilesMissing,
            "The program that starts Windows (boot manager) is missing.",
        );
    }
    let store = under(boot, store);
    if !has(&store) {
        i.add(
            Problem::BootRecordsMissing,
            "The list of what to start (BCD) is missing.",
        );
    } else if !i.this_pc {
        // The running Windows keeps its own list locked; it is asked instead.
        let mut head = [0u8; 4];
        let read = std::fs::File::open(&store)
            .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut head));
        if read.is_ok() && &head != b"regf" {
            i.add(
                Problem::BootRecordsDamaged,
                "The list of what to start (BCD) is damaged.",
            );
        }
    }
}

fn starts_from<'a>(me: &Part, gpt: bool, this_pc: bool, parts: &'a [Part]) -> Option<&'a Part> {
    if this_pc {
        if let Some(p) = parts.iter().find(|p| p.system) {
            return Some(p);
        }
    }
    parts
        .iter()
        .find(|p| p.disk == me.disk && if gpt { p.gpt == ESP } else { p.active })
}

#[cfg_attr(not(windows), allow(dead_code))]
fn installs(l: &Layout, mut open: impl FnMut(&Part) -> PathBuf) -> Checkup {
    let mut out = Checkup::default();
    for p in l.parts.iter().filter(|p| !p.letter.is_empty()) {
        if p.fs.is_empty() || p.fs == "Unknown" {
            out.locked.push(format!("{}:", p.letter));
            continue;
        }
        let at = open(p);
        if !under(&at, "Windows/System32").is_dir() {
            continue;
        }
        let disk = l.disks.iter().find(|d| d.number == p.disk);
        let disk = disk.cloned().unwrap_or_default();
        // Windows starts from GPT disks through UEFI only, and from MBR disks through BIOS.
        let gpt = disk.style == "GPT";
        let from = starts_from(p, gpt, p.boot, &l.parts).cloned();
        let boot = from.as_ref().map(&mut open);
        let mut i = Install {
            letter: p.letter.clone(),
            this_pc: p.boot,
            disk,
            part: p.clone(),
            uefi: gpt,
            starts_from: from,
            findings: vec![],
        };
        look(&mut i, &at, boot.as_deref());
        out.installs.push(i);
    }
    out.installs.sort_by_key(|i| !i.this_pc);
    out
}

/// For a PC that does not start at all: what to type in the Command Prompt of
/// the Windows recovery environment, the only place that has `bootrec`.
pub fn recovery_sheet() -> &'static str {
    include_str!("recovery-sheet.txt")
}

#[derive(Debug, Serialize)]
pub struct Outcome {
    pub ok: bool,
    /// What it means, in plain words
    pub text: String,
    /// The last lines the command printed
    pub output: Vec<String>,
    /// Where the earlier startup records were kept
    pub backup: Option<PathBuf>,
}

/// Exit codes of these tools are not all errors.
#[cfg_attr(not(windows), allow(dead_code))]
fn verdict(program: &str, code: i32) -> (bool, String) {
    match (program, code) {
        ("chkdsk", 0) => (true, "No errors were found.".into()),
        ("chkdsk", 1) => (true, "Errors were found and repaired.".into()),
        ("chkdsk", 2 | 3) => (false, "The drive has errors that were not repaired, or it could not be checked. Read the output.".into()),
        ("dism", 3010) => (true, "Done. Restart to finish.".into()),
        ("sfc", 0) => (true, "The check finished. Read the output for what it found.".into()),
        (_, 0) => (true, "Done.".into()),
        _ => (false, format!("The command failed (code {code}). Read the output.")),
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use anyhow::Context;
    use std::io::Read;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    fn system32() -> PathBuf {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        PathBuf::from(root).join("System32")
    }

    fn tool(program: &str) -> Command {
        let mut c = Command::new(system32().join(format!("{program}.exe")));
        c.creation_flags(CREATE_NO_WINDOW).stdin(Stdio::null());
        c
    }

    fn quick(program: &str, args: &[&str]) -> Result<String> {
        let o = tool(program).args(args).output()?;
        let text = clean(&[o.stdout, o.stderr].concat());
        if !o.status.success() {
            bail!("{program}: {}", text.trim());
        }
        Ok(text)
    }

    /// Some of these tools print UTF-16 into a pipe; their text is plain enough.
    fn clean(b: &[u8]) -> String {
        let b: Vec<u8> = b.iter().copied().filter(|b| *b != 0).collect();
        String::from_utf8_lossy(&b).into_owned()
    }

    fn layout() -> Result<Layout> {
        let o = Command::new(system32().join(r"WindowsPowerShell\v1.0\powershell.exe"))
            .args(["-NoProfile", "-NonInteractive", "-Command"])
            .arg(include_str!("boot.ps1"))
            .env_remove("PSModulePath")
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .context("PowerShell could not be started")?;
        let l: Layout = serde_json::from_slice(&o.stdout).with_context(|| {
            format!(
                "Windows gave no usable answer. {}",
                String::from_utf8_lossy(&o.stderr).trim()
            )
        })?;
        match l.error {
            Some(e) => bail!("Windows could not list the drives: {e}"),
            None => Ok(l),
        }
    }

    /// Startup records are readable only to administrators.
    fn need_admin() -> Result<()> {
        let opens = |n| std::fs::File::open(format!(r"\\.\PhysicalDrive{n}")).is_ok();
        if !(0..16).any(opens) {
            bail!("Checking and repairing the startup files needs administrator rights.");
        }
        Ok(())
    }

    pub fn check() -> Result<Checkup> {
        need_admin()?;
        let l = layout()?;
        let mut c = installs(&l, |p| match p.path.as_str() {
            "" => format!("{}:\\", p.letter).into(),
            g => g.into(),
        });
        if let Some(i) = c.installs.iter_mut().find(|i| i.this_pc) {
            match quick("bcdedit", &["/enum", "{current}"]) {
                Ok(t) if t.to_lowercase().contains("safeboot") => i.add(
                    Problem::SafeMode,
                    "Windows is set to start in safe mode every time.",
                ),
                Ok(_) => {}
                Err(_) => i.add(
                    Problem::BootRecordsDamaged,
                    "Windows cannot read its list of what to start (BCD).",
                ),
            }
        }
        Ok(c)
    }

    /// A drive letter for the startup partition, given back when done.
    struct Letter(Option<String>, String);
    impl Letter {
        fn new(p: &Part) -> Result<Self> {
            if !p.letter.is_empty() {
                return Ok(Self(None, format!("{}:", p.letter)));
            }
            if p.path.is_empty() {
                bail!("Windows does not offer the startup partition for use");
            }
            // An empty card reader has a letter but no files, so trying is the test.
            ('E'..='Z')
                .rev()
                .map(|c| format!("{c}:"))
                .filter(|l| !Path::new(&format!("{l}\\")).exists())
                .find(|l| quick("mountvol", &[l, &p.path]).is_ok())
                .map(|l| Self(Some(l.clone()), l))
                .context("no drive letter could be given to the startup partition")
        }
    }
    impl Drop for Letter {
        fn drop(&mut self) {
            if let Some(l) = &self.0 {
                let _ = quick("mountvol", &[l, "/D"]);
            }
        }
    }

    fn read_start(device: &str, len: usize) -> Result<Vec<u8>> {
        let mut b = vec![0; len];
        std::fs::File::open(device)
            .and_then(|mut f| f.read_exact(&mut b))
            .with_context(|| format!("cannot read {device}"))?;
        Ok(b)
    }

    /// Copies what a startup repair changes. Nothing runs if this fails.
    fn back_up(i: &Install, fix: Fix, boot: Option<&Path>) -> Result<PathBuf> {
        let base = std::env::var_os("LOCALAPPDATA").context("no place for the backup")?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs();
        let dir = PathBuf::from(base)
            .join("DiskWitness")
            .join("startup-backups")
            .join(format!("{}-{now}", i.letter));
        std::fs::create_dir_all(&dir)?;
        if i.this_pc && !i.has(Problem::BootRecordsMissing) && !i.has(Problem::BootRecordsDamaged) {
            quick(
                "bcdedit",
                &["/export", &dir.join("BCD").display().to_string()],
            )?;
        } else if let Some(b) = boot {
            for f in [
                "EFI/Microsoft/Boot/BCD",
                "EFI/Microsoft/Boot/bootmgfw.efi",
                "EFI/Boot/bootx64.efi",
                "Boot/BCD",
                "bootmgr",
            ] {
                let from = under(b, f);
                if from
                    .try_exists()
                    .with_context(|| format!("cannot look at {}", from.display()))?
                {
                    std::fs::copy(&from, dir.join(f.replace('/', "_")))
                        .with_context(|| format!("cannot copy {}", from.display()))?;
                }
            }
        }
        if fix == Fix::BootCode {
            let disk = format!(r"\\.\PhysicalDrive{}", i.disk.number);
            std::fs::write(dir.join("disk-start.bin"), read_start(&disk, 1 << 20)?)?;
            if let Some(p) = &i.starts_from {
                let dev = p.path.trim_end_matches('\\');
                std::fs::write(dir.join("partition-start.bin"), read_start(dev, 8192)?)?;
            }
        }
        Ok(dir)
    }

    fn boot_root(p: &Part) -> PathBuf {
        match p.path.as_str() {
            "" => PathBuf::from(format!("{}:\\", p.letter)),
            g => PathBuf::from(g),
        }
    }

    /// A damaged list of what to start, moved out of the way. It goes back when
    /// this is dropped, unless a new list took its place.
    struct Aside {
        list: PathBuf,
        moved: PathBuf,
    }

    impl Aside {
        fn new(boot: &Path, uefi: bool) -> Result<Self> {
            let list = under(
                boot,
                if uefi {
                    "EFI/Microsoft/Boot/BCD"
                } else {
                    "Boot/BCD"
                },
            );
            let moved = list.with_file_name("BCD.damaged");
            std::fs::rename(&list, &moved)
                .context("The damaged list of what to start could not be moved aside, so nothing was changed")?;
            Ok(Aside { list, moved })
        }
        /// The new list works; the backup still has the damaged one.
        fn done(self) {
            let _ = std::fs::remove_file(&self.moved);
        }
    }

    impl Drop for Aside {
        fn drop(&mut self) {
            if self.moved.exists() {
                let _ = std::fs::rename(&self.moved, &self.list);
            }
        }
    }

    pub fn run(letter: &str, fix: Fix, mut line: impl FnMut(&str)) -> Result<Outcome> {
        // Look again: drives and letters may have changed since the list was shown.
        let c = check()?;
        let i = c
            .installs
            .iter()
            .find(|i| i.letter.eq_ignore_ascii_case(letter))
            .with_context(|| format!("no Windows was found on {letter}:"))?;
        let mut argv = command(fix, i).context("this command does not fit this Windows")?;
        if fix.changes() && i.has(Problem::DiskFailing) {
            bail!("This drive reports that it is failing. Repairs can finish it off: make a full copy first (Disk imaging), then repair the copy.");
        }
        let mount = match &i.starts_from {
            Some(p) if argv.iter().any(|a| a == "S:") => Some(Letter::new(p)?),
            _ => None,
        };
        if let Some(m) = &mount {
            for a in argv.iter_mut().filter(|a| *a == "S:") {
                a.clone_from(&m.1);
            }
        }
        let backup = if fix.touches_boot() {
            let boot = i.starts_from.as_ref().map(boot_root);
            Some(
                back_up(i, fix, boot.as_deref())
                    .context("The startup records could not be copied, so nothing was changed")?,
            )
        } else {
            None
        };

        // bcdboot stops at a damaged list instead of replacing it.
        let aside = match (&backup, &i.starts_from) {
            (Some(_), Some(p)) if fix == Fix::RebuildBoot && i.has(Problem::BootRecordsDamaged) => {
                Some(Aside::new(&boot_root(p), i.uefi)?)
            }
            _ => None,
        };
        let mut child = tool(&argv[0])
            .args(&argv[1..])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("{} is not on this computer", argv[0]))?;
        let mut err = child.stderr.take().context("no output")?;
        let errors = std::thread::spawn(move || {
            let mut b = Vec::new();
            let _ = err.read_to_end(&mut b);
            b
        });
        let mut out = child.stdout.take().context("no output")?;
        let mut output: Vec<String> = Vec::new();
        let mut now = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            let n = out.read(&mut buf)?;
            for &b in &buf[..n] {
                match b {
                    0 => {}
                    // Progress is redrawn on one line; keep only whole lines.
                    b'\r' | b'\n' => {
                        let t = String::from_utf8_lossy(&now).trim().to_string();
                        if !t.is_empty() {
                            line(&t);
                            if b == b'\n' || output.last() != Some(&t) {
                                output.push(t);
                            }
                        }
                        now.clear();
                    }
                    b => now.push(b),
                }
            }
            if output.len() > 400 {
                output.drain(..200);
            }
            if n == 0 {
                break;
            }
        }
        let code = child.wait()?.code().unwrap_or(-1);
        output.push(String::from_utf8_lossy(&now).trim().to_string());
        output.extend(
            clean(&errors.join().unwrap_or_default())
                .lines()
                .map(|l| l.trim().to_string()),
        );
        output.retain(|l| !l.is_empty());
        output.dedup();
        let skip = output.len().saturating_sub(40);
        let (ok, text) = verdict(&argv[0], code);
        if let (true, Some(a)) = (ok, aside) {
            a.done();
        }
        Ok(Outcome {
            ok,
            text,
            output: output.split_off(skip),
            backup,
        })
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;
    pub fn check() -> Result<Checkup> {
        bail!("Windows startup repair runs on Windows")
    }
    pub fn run(_: &str, _: Fix, _: impl FnMut(&str)) -> Result<Outcome> {
        bail!("Windows startup repair runs on Windows")
    }
}

/// Finds every Windows on this computer's drives and what stops it from
/// starting. Only reads.
pub fn check() -> Result<Checkup> {
    imp::check()
}

/// Runs one command from the list for the Windows on drive `letter`, and calls
/// `line` with each line it prints. A repair must not be cut off, so there is
/// no way to stop it.
pub fn run(letter: &str, fix: Fix, line: impl FnMut(&str)) -> Result<Outcome> {
    if letter.len() != 1 || !letter.bytes().all(|b| b.is_ascii_alphabetic()) {
        bail!("give the drive letter of the Windows to repair, such as C");
    }
    imp::run(letter, fix, line)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn part(disk: u32, letter: &str) -> Part {
        Part {
            disk,
            letter: letter.into(),
            fs: "NTFS".into(),
            health: "Healthy".into(),
            free: 1 << 40,
            size: 1 << 41,
            ..Default::default()
        }
    }

    /// A drive from another PC: Windows on `E`, its startup partition beside it.
    fn other_pc(dir: &Path, gpt: bool) -> Layout {
        for (f, data) in [
            ("E/Windows/System32/winload.efi", "x"),
            ("E/Windows/System32/winload.exe", "x"),
            ("E/Windows/System32/ntoskrnl.exe", "x"),
            ("E/Windows/System32/hal.dll", "x"),
            ("E/Windows/System32/config/SYSTEM", "x"),
            ("E/Windows/System32/config/SOFTWARE", "x"),
            ("esp/EFI/Microsoft/Boot/bootmgfw.efi", "x"),
            ("esp/EFI/Microsoft/Boot/BCD", "regf"),
            ("esp/bootmgr", "x"),
            ("esp/Boot/BCD", "regf"),
        ] {
            let p = dir.join(f);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, data).unwrap();
        }
        let boot = Part {
            gpt: if gpt { ESP.into() } else { String::new() },
            active: !gpt,
            path: "esp".into(),
            ..part(1, "")
        };
        Layout {
            disks: vec![Disk {
                number: 1,
                name: "USB".into(),
                style: if gpt { "GPT" } else { "MBR" }.into(),
                health: "Healthy".into(),
            }],
            parts: vec![boot, part(1, "E")],
            ..Default::default()
        }
    }
    fn check_in(dir: &Path, l: &Layout) -> Install {
        let c = installs(l, |p| {
            dir.join(if p.path.is_empty() {
                &p.letter
            } else {
                &p.path
            })
        });
        c.installs.into_iter().next().unwrap()
    }
    fn suggested(i: &Install) -> Vec<Fix> {
        let s = steps(i);
        s.iter().filter(|s| s.suggested).map(|s| s.fix).collect()
    }

    #[test]
    fn healthy_drive_has_no_findings() {
        for gpt in [true, false] {
            let t = tempfile::tempdir().unwrap();
            let i = check_in(t.path(), &other_pc(t.path(), gpt));
            assert!(i.findings.is_empty(), "{:?}", i.findings);
            assert_eq!(i.uefi, gpt);
            assert!(suggested(&i).is_empty() && !steps(&i).is_empty());
        }
    }

    #[test]
    fn missing_startup_files_are_rebuilt() {
        let t = tempfile::tempdir().unwrap();
        let l = other_pc(t.path(), true);
        fs::remove_dir_all(t.path().join("esp/EFI")).unwrap();
        let i = check_in(t.path(), &l);
        assert!(i.has(Problem::BootFilesMissing) && i.has(Problem::BootRecordsMissing));
        assert_eq!(suggested(&i), [Fix::RebuildBoot]);
        let c = &steps(&i)[0].command;
        assert_eq!(c, r"bcdboot E:\Windows /s S: /f UEFI /v");
        // No startup code on a UEFI PC, and nothing that needs it to be running.
        for f in [Fix::BootCode, Fix::RepairImage, Fix::OpenRecovery] {
            assert_eq!(command(f, &i), None);
        }
    }

    #[test]
    fn bios_drives_get_startup_code_too() {
        let t = tempfile::tempdir().unwrap();
        let l = other_pc(t.path(), false);
        fs::remove_file(t.path().join("esp/bootmgr")).unwrap();
        let i = check_in(t.path(), &l);
        assert_eq!(suggested(&i), [Fix::RebuildBoot, Fix::BootCode]);
        assert_eq!(command(Fix::BootCode, &i).unwrap()[2], "S:");
    }

    #[test]
    fn damaged_list_and_unfinished_update() {
        let t = tempfile::tempdir().unwrap();
        let l = other_pc(t.path(), true);
        fs::write(t.path().join("esp/EFI/Microsoft/Boot/BCD"), "junk junk").unwrap();
        fs::create_dir_all(t.path().join("E/Windows/WinSxS")).unwrap();
        fs::write(t.path().join("E/Windows/WinSxS/pending.xml"), "<x/>").unwrap();
        let i = check_in(t.path(), &l);
        assert_eq!(suggested(&i), [Fix::RebuildBoot, Fix::RevertUpdate]);
    }

    #[test]
    fn a_failing_drive_gets_no_repairs() {
        let t = tempfile::tempdir().unwrap();
        let mut l = other_pc(t.path(), true);
        l.disks[0].health = "Unhealthy".into();
        fs::remove_dir_all(t.path().join("esp/EFI")).unwrap();
        let i = check_in(t.path(), &l);
        assert!(i.has(Problem::DiskFailing) && suggested(&i).is_empty());
    }

    #[test]
    fn no_startup_partition_and_locked_volumes() {
        let t = tempfile::tempdir().unwrap();
        let mut l = other_pc(t.path(), true);
        l.parts.remove(0);
        l.parts.push(Part {
            fs: String::new(),
            ..part(2, "F")
        });
        let i = check_in(t.path(), &l);
        assert!(i.has(Problem::NoBootPartition));
        assert_eq!(command(Fix::RebuildBoot, &i), None);
        let c = installs(&l, |_| t.path().into());
        assert_eq!(c.locked, ["F:"]);
    }

    #[test]
    fn names_are_stable() {
        for f in FIXES {
            assert_eq!(Fix::from_id(f.id()), Some(f));
            assert_eq!(serde_json::to_value(f).unwrap(), f.id());
        }
        assert_eq!(Fix::from_id("format c:"), None);
        assert!(run("C: & del", Fix::CheckDisk, |_| {}).is_err());
    }
}
