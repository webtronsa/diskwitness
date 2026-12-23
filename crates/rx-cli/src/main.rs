//! `diskwitness` — command-line front end. The GUI (Tauri) and the remote agent
//! call the same library crates, so results are identical across interfaces.

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use rx_evidence::{hash_bytes, hash_file, Method, RecoveredItem, Report};
use rx_media::{BlockSource, FileSource, SliceSource};
use std::path::{Path, PathBuf};

#[derive(Parser)]
#[command(
    name = "diskwitness",
    version,
    about = "DiskWitness — free software data recovery suite (read-only by design)"
)]
struct Cli {
    /// Case folder (from `case new`): record this command and its result in the case log
    #[arg(long, global = true, value_name = "FOLDER")]
    case: Option<PathBuf>,
    /// Open BitLocker, LUKS and FileVault volumes with this key file, or a text file holding the password,
    /// passphrase or recovery key; `-` asks for it, so it never appears in the command or the case log
    #[arg(long, global = true, value_name = "FILE")]
    unlock: Option<PathBuf>,
    /// Read the drive as it was in this Windows shadow copy; `snapshots` lists them
    #[arg(long, global = true, value_name = "NUMBER")]
    snapshot: Option<usize>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Show size, partition table and filesystems of a disk, device or image
    Info { source: PathBuf },
    /// Search a whole disk for lost partitions. Read-only.
    FindPartitions { source: PathBuf },
    /// Clone a disk or device to an image, skipping bad sectors (resumable).
    /// A name ending in .E01 makes a compressed evidence image with hashes inside
    Image {
        source: PathBuf,
        dest: PathBuf,
        /// E01: case number
        #[arg(long, default_value = "")]
        case_number: String,
        /// E01: evidence number
        #[arg(long, default_value = "")]
        evidence_number: String,
        /// E01: what this is
        #[arg(long, default_value = "")]
        description: String,
        /// E01: who made it
        #[arg(long, default_value = "")]
        examiner: String,
        /// E01: notes
        #[arg(long, default_value = "")]
        notes: String,
        /// E01: start a new file after this many MiB
        #[arg(long, default_value_t = 1500, value_parser = clap::value_parser!(u64).range(2..=2000))]
        split: u64,
        /// Progress map file (default: <dest>.map.json)
        #[arg(long)]
        map: Option<PathBuf>,
        #[arg(long, default_value_t = 1 << 20)]
        block_size: usize,
        /// Copy only this many bytes from the start, such as the real size of
        /// a drive that claims more than it has
        #[arg(long)]
        limit: Option<u64>,
    },
    /// Test whether a USB stick or memory card really has the size it claims.
    /// Writes small test blocks, then puts the original contents back
    Capacity {
        /// The whole drive (\\.\PhysicalDrive2, /dev/sdb)
        source: PathBuf,
        /// Folder on another drive for the original contents of those blocks
        #[arg(long)]
        journal: PathBuf,
        /// Really write to the drive
        #[arg(long)]
        yes: bool,
    },
    /// Carve files by signature and structure from a disk, image or file
    Carve {
        source: PathBuf,
        out_dir: PathBuf,
        /// Offset alignment: 512 for disks, 1 to search inside files
        #[arg(long, default_value_t = 512)]
        align: u64,
        /// Only these extensions (comma-separated, e.g. jpg,png,zip)
        #[arg(long)]
        types: Option<String>,
        /// Only list hits; don't write files
        #[arg(long)]
        dry_run: bool,
        /// Then look for JPEG, PNG and ZIP-based files (DOCX, XLSX, ODT...) that lie in two
        /// pieces, and join them where their own checks prove it right. Slower
        #[arg(long, conflicts_with = "dry_run")]
        pieces: bool,
        /// With --pieces: how many MiB before and after a file's start to look for its rest
        #[arg(long, default_value_t = 64, value_parser = clap::value_parser!(u64).range(1..=1024))]
        reach: u64,
    },
    /// Show what kind of data lies where on a disk or in a file: text, JPEG data,
    /// compressed, video, encrypted, empty. Read-only
    Kinds {
        source: PathBuf,
        /// Size of the blocks to judge
        #[arg(long, default_value_t = 4096, value_parser = clap::value_parser!(u64).range(512..=1048576))]
        block: u64,
        /// Also give the reason for the first block of each stretch
        #[arg(long)]
        why: bool,
    },
    /// Recover deleted files with names and folders: NTFS, ReFS, FAT, exFAT, ext2/3/4, XFS, Btrfs, HFS+, APFS
    Undelete {
        /// Volume (\\.\C:, /dev/sdb1), whole disk or image
        source: PathBuf,
        /// Copy the recovered files here, keeping the folder structure
        #[arg(long)]
        out: Option<PathBuf>,
        /// Only paths containing this text (case-insensitive)
        #[arg(long)]
        filter: Option<String>,
        /// Also list files that were not deleted
        #[arg(long)]
        all: bool,
        /// Write the listing as JSON
        #[arg(long)]
        json: Option<PathBuf>,
    },
    /// Read a whole drive once and show unreadable and unusually slow areas. Read-only
    Surface {
        source: PathBuf,
        /// Write the result as JSON
        #[arg(long)]
        json: Option<PathBuf>,
    },
    /// Drive health (SMART / reliability counters) and whether to image first
    Health {
        /// Print JSON instead of a table
        #[arg(long)]
        json: bool,
    },
    /// List (and optionally restore) Windows Recycle Bin items
    RecycleBin {
        /// A `$Recycle.Bin` folder, e.g. C:\$Recycle.Bin
        dir: PathBuf,
        /// Copy items with surviving data here, under their original names
        #[arg(long)]
        restore: Option<PathBuf>,
    },
    /// List file activity in time order (created and modified, live and deleted) as CSV
    Timeline {
        source: PathBuf,
        /// CSV file to write
        out: PathBuf,
        /// First day, YYYY-MM-DD (UTC)
        #[arg(long)]
        from: Option<String>,
        /// Last day, YYYY-MM-DD (UTC)
        #[arg(long)]
        to: Option<String>,
    },
    /// Find files stored more than once, by their contents. `--remove` moves the extra copies to the
    /// Recycle Bin or Trash. Not for a drive you still want to recover files from
    Duplicates {
        #[arg(required = true)]
        folders: Vec<PathBuf>,
        /// Leave out files smaller than this many bytes
        #[arg(long, default_value_t = 1)]
        min_size: u64,
        /// Remove the extra copies and keep this one of each
        #[arg(long, value_enum, value_name = "KEEP")]
        remove: Option<Keep>,
    },
    /// What starts by itself: programs, tasks and services (Windows); login items, agents and daemons (Mac)
    #[command(subcommand)]
    Startup(StartupCmd),
    /// Find out why Windows does not start, and repair it with Windows' own commands
    #[command(subcommand)]
    Boot(BootCmd),
    /// AI helper: runs on this computer, only advises, and is an optional 3.4 GB download
    Ai {
        #[command(subcommand)]
        action: AiCmd,
    },
    /// What was done on a computer: web history, downloads, USB drives, programs, opened files, photo details
    Activity {
        /// Disk, image, or a folder of copied files
        source: PathBuf,
        /// Only these kinds: web, download, usb, program, file, photo, system (comma-separated)
        #[arg(long)]
        only: Option<String>,
        /// Write everything as CSV
        #[arg(long)]
        csv: Option<PathBuf>,
    },
    /// Search every sector for words, including deleted space
    Search {
        source: PathBuf,
        /// Words or phrases (not case-sensitive for A-Z)
        #[arg(required = true)]
        words: Vec<String>,
        /// Don't open PDFs, Office files and ZIP archives to search inside them
        #[arg(long)]
        no_documents: bool,
        /// Stop after this many matches
        #[arg(long, default_value_t = 10_000)]
        limit: usize,
        /// Write all matches as CSV
        #[arg(long)]
        csv: Option<PathBuf>,
    },
    /// Compare files with hash lists (MD5, SHA-1 or SHA-256; text or CSV)
    HashCheck {
        /// Folder of files, or a disk or image (live and deleted files are checked)
        source: PathBuf,
        /// List of hashes to flag
        #[arg(long)]
        flag: Option<PathBuf>,
        /// List of known-good hashes to leave out of the results
        #[arg(long)]
        ignore: Option<PathBuf>,
        /// Write the results as CSV
        #[arg(long)]
        csv: Option<PathBuf>,
    },
    /// Check an E01 evidence image against the hashes stored inside it
    Verify { image: PathBuf },
    /// Case records with a tamper-evident log
    #[command(subcommand)]
    Case(CaseCmd),
    /// Show BitLocker, LUKS (Linux) and FileVault (Mac) volumes and what unlocks them. Add --unlock to check a key
    #[command(alias = "luks")]
    Bitlocker { source: PathBuf },
    /// List the Windows shadow copies on a drive or image, also deleted ones. Works on any computer
    Snapshots {
        source: PathBuf,
        /// Leave out deleted ones: finding those means reading the whole drive
        #[arg(long)]
        quick: bool,
    },
    /// Rebuild RAID arrays from their disks or disk images. Read-only.
    #[command(subcommand)]
    Raid(RaidCmd),
    /// Print SHA-256 and BLAKE3 of a file
    Hash { file: PathBuf },
    /// Ransomware triage and recovery
    #[command(subcommand)]
    Ransom(RansomCmd),
    /// Safe repair of a partition table or boot sector: preview, journal, verify and undo. Writes to the disk after confirmation
    #[command(subcommand)]
    Repair(RepairCmd),
    /// Copy a drive, partition or image to a virtual disk for VMware, VirtualBox or Hyper-V. Read-only
    ToVm {
        source: PathBuf,
        /// The new file, on another drive: .vmdk (VMware), .vdi (VirtualBox), .vhdx or .vhd (Hyper-V)
        out: PathBuf,
        /// vmdk, vdi, vhdx or vhd (default: from the file name)
        #[arg(long)]
        format: Option<String>,
        /// Copy only this partition, by its number in `info`
        #[arg(long)]
        partition: Option<usize>,
        /// Read the finished file back and compare it with what was read
        #[arg(long)]
        verify: bool,
        /// Mark the finished file read-only, to keep it as evidence
        #[arg(long)]
        read_only: bool,
        /// Start even if the file may not fit; it is removed if it does not
        #[arg(long)]
        try_anyway: bool,
    },
    /// Virtual machines: list them, and attach a virtual disk
    #[command(subcommand)]
    Vm(VmCmd),
    /// Read backup tapes and images of them: tar, LTFS, NTBackup and Backup Exec. Read-only
    #[command(subcommand)]
    Tape(TapeCmd),
}

#[derive(Subcommand)]
enum VmCmd {
    /// Show which programs are installed and their virtual machines
    List {
        #[arg(long)]
        json: bool,
    },
    /// Attach a virtual disk to a machine that is switched off, or to a new one
    #[command(group(clap::ArgGroup::new("machine").required(true).args(["vm", "new"])))]
    Attach {
        disk: PathBuf,
        /// virtualbox, vmware or hyperv
        #[arg(long)]
        app: String,
        /// Name or id of an existing machine; for VMware also its .vmx file
        #[arg(long, allow_hyphen_values = true)]
        vm: Option<String>,
        /// Make a new machine with this name
        #[arg(long)]
        new: Option<String>,
        /// New machine: memory in MB
        #[arg(long, default_value_t = rx_vm::machines::MEMORY_MB, requires = "new")]
        memory: u32,
        /// New machine: folder to keep it in (default: the program's own)
        #[arg(long, requires = "new")]
        folder: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum TapeCmd {
    /// List the files on a tape
    List {
        /// Drive (/dev/nst0, \\.\Tape0) or image (.tap, .bkf, .tar); tapes of one set in order
        #[arg(required = true)]
        source: Vec<PathBuf>,
        #[command(flatten)]
        pick: TapePick,
    },
    /// Copy files from a tape into a folder
    Extract {
        /// Drive (/dev/nst0, \\.\Tape0) or image (.tap, .bkf, .tar); tapes of one set in order
        #[arg(required = true)]
        source: Vec<PathBuf>,
        #[arg(long)]
        out: PathBuf,
        #[command(flatten)]
        pick: TapePick,
    },
    /// Copy a whole tape to a .tap image, going on past unreadable blocks
    Image { source: PathBuf, dest: PathBuf },
}

#[derive(clap::Args)]
struct TapePick {
    /// Only paths containing this text (case-insensitive)
    #[arg(long)]
    filter: Option<String>,
    /// LTFS: also files that were deleted or replaced later
    #[arg(long)]
    older: bool,
    /// Block size of an image that is not a .tap file
    #[arg(long, default_value_t = 65536)]
    block_size: usize,
}

#[derive(Subcommand)]
enum CaseCmd {
    /// Start a case in a new folder
    New {
        dir: PathBuf,
        #[arg(long)]
        number: String,
        #[arg(long)]
        examiner: String,
        #[arg(long, default_value = "")]
        agency: String,
        #[arg(long, default_value = "")]
        description: String,
    },
    /// Add a note to the log, e.g. who handed over a disk
    Note { dir: PathBuf, text: String },
    /// Check that the log has not been altered and print its seal
    Check { dir: PathBuf },
    /// Write a printable HTML report
    Report { dir: PathBuf, out: PathBuf },
}

#[derive(Subcommand)]
enum RaidCmd {
    /// Work out how the disks fit together: from Linux/NAS settings, or from the data
    Find {
        /// The array's disks or their images, in any order
        #[arg(required = true)]
        disks: Vec<PathBuf>,
        /// How many disks of the array you do not have
        #[arg(long, default_value_t = 0)]
        missing: usize,
        /// Don't trust settings stored on the disks; work them out from the data
        #[arg(long)]
        ignore_metadata: bool,
        /// Save the array as a .dwraid file that every other command can open
        #[arg(long)]
        save: Option<PathBuf>,
    },
    /// Describe an array whose settings you know
    Build {
        /// Disks or images in array order; write `missing` for a lost one
        #[arg(required = true)]
        disks: Vec<PathBuf>,
        /// linear, 0, 1, 4, 5, 6 or 10
        #[arg(long)]
        level: String,
        /// Chunk (stripe unit) size in KiB
        #[arg(long, default_value_t = 64)]
        chunk: u64,
        /// left-symmetric, left-asymmetric, right-symmetric or right-asymmetric
        #[arg(long, default_value = "left-symmetric")]
        layout: String,
        /// Bytes to skip at the start of every disk
        #[arg(long, default_value_t = 0)]
        offset: u64,
        /// The .dwraid file to write
        #[arg(long)]
        save: PathBuf,
    },
}

#[derive(Subcommand)]
enum RepairCmd {
    /// Look for damage that can be repaired. Read-only.
    Check { source: PathBuf },
    /// Apply repairs found by `check`. Saves a journal first so it can be undone.
    Apply {
        source: PathBuf,
        /// Repair id from `check`, or `all`
        #[arg(long)]
        id: String,
        /// Folder for the undo journal, on a different drive
        #[arg(long)]
        journal: PathBuf,
        /// Confirm that you want to write to this disk
        #[arg(long)]
        yes: bool,
    },
    /// Put lost partitions back into the partition table. Undoable.
    Partitions {
        source: PathBuf,
        /// Offset from `find-partitions` (repeatable), or `all` for every one that is clearly lost
        #[arg(long, required = true)]
        at: Vec<String>,
        /// Folder for the undo journal, on a different drive
        #[arg(long)]
        journal: PathBuf,
        /// Confirm that you want to write to this disk
        #[arg(long)]
        yes: bool,
    },
    /// Put back the original sectors recorded in a journal
    Undo {
        journal: PathBuf,
        /// Disk or image to undo on, if its path changed since the repair
        #[arg(long)]
        target: Option<PathBuf>,
        #[arg(long)]
        yes: bool,
    },
    /// Convert the partition table between MBR and GPT. Undoable
    Convert {
        disk: PathBuf,
        /// gpt or mbr
        #[arg(long, value_parser = ["gpt", "mbr"])]
        to: String,
        /// Folder for the undo journal, on a different drive
        #[arg(long)]
        journal: PathBuf,
        /// Confirm that you want to write to this disk
        #[arg(long)]
        yes: bool,
    },
    /// Move the end of a partition over free space. The volume inside keeps its size. Undoable
    Resize {
        disk: PathBuf,
        /// Partition number from `info`
        #[arg(long)]
        partition: usize,
        /// New size: bytes, or with a unit such as 170MB or 40GB (1 MB is 1,000,000 bytes, as the
        /// app shows sizes) or 160MiB or 40GiB (1 MiB is 1,048,576 bytes), rounded up to a whole
        /// MiB. `max` takes all free space after it, `min` just what its volume needs
        #[arg(long)]
        size: String,
        /// Folder for the undo journal, on a different drive
        #[arg(long)]
        journal: PathBuf,
        /// Confirm that you want to write to this disk
        #[arg(long)]
        yes: bool,
    },
    /// Move a partition with everything in it to another place on the drive. Undoable
    Move {
        disk: PathBuf,
        /// Partition number from `info`
        #[arg(long)]
        partition: usize,
        /// New start: bytes (a multiple of 1048576), or with a unit such as 40GB (1 GB is
        /// 1,000,000,000 bytes) or 64MiB (1 MiB is 1,048,576 bytes), rounded up to a whole MiB
        #[arg(long)]
        to: String,
        /// Folder for the undo journal, on a different drive
        #[arg(long)]
        journal: PathBuf,
        /// Confirm that you want to write to this disk
        #[arg(long)]
        yes: bool,
    },
    /// Finish a convert, resize or move that was interrupted, e.g. by a power cut
    Resume {
        journal: PathBuf,
        /// Disk or image to go on with, if its path changed
        #[arg(long)]
        target: Option<PathBuf>,
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Subcommand)]
enum RansomCmd {
    /// Scan a folder or drive: find encrypted files, ransom notes, the family, and a recovery plan
    Scan {
        dir: PathBuf,
        /// Write the full report as JSON
        #[arg(long)]
        json: Option<PathBuf>,
        /// Alternative ransomware signature database
        #[arg(long)]
        signatures: Option<PathBuf>,
        #[arg(long)]
        max_files: Option<usize>,
    },
    /// List Volume Shadow Copies, or copy files out of one (Windows, elevated)
    Shadows {
        /// Snapshot ID (or device path), path inside the volume, destination
        #[arg(long, num_args = 3, value_names = ["ID", "PATH", "DEST"])]
        copy: Option<Vec<String>>,
    },
    /// Recover intact regions and embedded files from partially encrypted files
    Salvage {
        path: PathBuf,
        out_dir: PathBuf,
        /// Smallest intact region to write out, in bytes
        #[arg(long, default_value_t = 65536)]
        min_region: u64,
    },
    /// Recover a weak-crypto key from one original + encrypted pair and decrypt other files
    Keystream {
        #[arg(long)]
        original: PathBuf,
        #[arg(long)]
        encrypted: PathBuf,
        /// Bytes the malware prepended to each encrypted file
        #[arg(long, default_value_t = 0)]
        header_skip: usize,
        /// File or folder of encrypted files to decrypt with the recovered key
        #[arg(long)]
        apply: Option<PathBuf>,
        #[arg(long)]
        out: Option<PathBuf>,
        /// Write outputs even when structural verification fails
        #[arg(long)]
        keep_unverified: bool,
    },
}

fn main() {
    // Windows gives the main thread 1 MiB of stack, which is too little for
    // all the commands together in a build without optimisation.
    let work = std::thread::Builder::new()
        .name("main".into())
        .stack_size(16 << 20)
        .spawn(|| run(Cli::parse()));
    match work.map(|t| t.join()) {
        Ok(Ok(Ok(()))) => {}
        Ok(Ok(Err(e))) => {
            eprintln!("error: {e:#}");
            std::process::exit(1);
        }
        // The panic has been reported already.
        Ok(Err(_)) => std::process::exit(101),
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
    }
}

fn human(n: u64) -> String {
    let u = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut f = n as f64;
    let mut i = 0;
    while f >= 1024.0 && i < u.len() - 1 {
        f /= 1024.0;
        i += 1;
    }
    format!("{f:.1} {}", u[i])
}

/// Refuse to write recovered data onto the device being recovered from.
fn guard_output(source: &Path, out: &Path) -> Result<()> {
    if rx_media::raid::is_config(source) {
        for m in rx_media::raid::RaidConfig::load(source)?
            .members
            .iter()
            .flatten()
        {
            guard_output(&m.path, out)?;
        }
    }
    if rx_repair::on_same_drive(&source.to_string_lossy(), out) {
        bail!(
            "output {} is on the drive being recovered; writing there could overwrite what you want back. Choose another drive",
            out.display()
        );
    }
    let s = source.to_string_lossy().to_ascii_uppercase();
    let o = std::path::absolute(out)
        .unwrap_or(out.to_path_buf())
        .to_string_lossy()
        .to_ascii_uppercase();
    // \\.\C: → C:
    if let Some(vol) = s.strip_prefix(r"\\.\") {
        if vol.len() == 2 && vol.ends_with(':') && o.starts_with(vol) {
            bail!(
                "output {} is on the volume being recovered ({vol}); choose another drive",
                out.display()
            );
        }
    }
    Ok(())
}

/// The password or key given with `--unlock`.
static SNAPSHOT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
static SECRET: std::sync::OnceLock<rx_crypt::Secret> = std::sync::OnceLock::new();

/// Open a source for recovery. BitLocker volumes on it are unlocked first when
/// a key was given, or when their protection is suspended.
fn open(path: &Path) -> Result<FileSource> {
    unlock(path)?;
    if let Some(&n) = SNAPSHOT.get() {
        let all = rx_fs::vss::list(path)?;
        if !all.iter().any(|s| s.shown) {
            if n > all.len() {
                find_deleted_snapshots(path)?;
            }
            let s = rx_fs::vss::show(path, n)?;
            eprintln!("showing shadow copy {n}, made {}", snapshot_date(&s));
            if s.deleted {
                eprintln!("this copy was deleted; {}% of it is left", s.complete);
            }
            if let Some(n) = &s.note {
                eprintln!("CAUTION: {n}");
            }
        }
    }
    Ok(FileSource::open(path)?)
}

fn find_deleted_snapshots(path: &Path) -> Result<()> {
    let mut p = progress_line();
    rx_fs::vss::search(path, &mut |done, total| {
        p("looking for deleted shadow copies", done, total)
    })?;
    eprintln!();
    Ok(())
}

fn snapshot_date(s: &rx_fs::vss::Snapshot) -> String {
    match s.created {
        0 => "at an unknown time".into(),
        t => rx_forensic::utc(t),
    }
}

fn unlock(path: &Path) -> Result<()> {
    if path.is_dir() || rx_crypt::find(path)?.is_empty() {
        return Ok(());
    }
    let secret = SECRET.get();
    let all = rx_crypt::unlock(path, secret)?;
    let any = all.iter().any(|(_, r)| r.is_ok());
    for (at, r) in &all {
        match r {
            Ok(()) => eprintln!("encrypted volume at byte {at} unlocked for this command"),
            Err(e) if secret.is_some() && !any => bail!("encrypted volume at byte {at}: {e:#}"),
            Err(e) => eprintln!("encrypted volume at byte {at} stays locked: {e:#} (see --unlock)"),
        }
    }
    Ok(())
}

fn read_secret(from: &Path) -> Result<rx_crypt::Secret> {
    if from.as_os_str() != "-" {
        let b = std::fs::read(from).with_context(|| format!("reading {}", from.display()))?;
        return Ok(rx_crypt::read_secret(b));
    }
    eprint!("Password, passphrase or recovery key (shown as you type): ");
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(rx_crypt::read_secret(line.into_bytes()))
}

fn run(cli: Cli) -> Result<()> {
    if let Some(f) = &cli.unlock {
        let _ = SECRET.set(read_secret(f)?);
    }
    if let Some(n) = cli.snapshot {
        let _ = SNAPSHOT.set(n);
    }
    let Some(dir) = &cli.case else {
        return run_cmd(cli.cmd);
    };
    let case = rx_forensic::case::Case::open(dir)?;
    let args: Vec<String> = std::env::args().skip(1).map(|a| format!("{a:?}")).collect();
    case.log("command started", &args.join(" "))?;
    let r = run_cmd(cli.cmd);
    match &r {
        Ok(()) => case.log("command finished", &NOTES.lock().unwrap().join("\n"))?,
        Err(e) => case.log("command failed", &format!("{e:#}"))?,
    };
    r
}

/// Results worth keeping in the case log.
static NOTES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Print a result line and keep it for the case log.
fn outcome(s: String) {
    println!("{s}");
    NOTES.lock().unwrap().push(s);
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum Keep {
    Oldest,
    Newest,
}

#[derive(Subcommand)]
enum StartupCmd {
    /// Show every item with its name for `set`
    List {
        #[arg(long)]
        json: bool,
    },
    /// Switch an item on or off for the next start: `enabled` or `disabled`; for Windows services
    /// `automatic`, `delayed`, `manual` or `disabled`
    Set { item: String, to: String },
}

#[derive(Subcommand)]
enum BootCmd {
    /// Look at every Windows on this computer's drives. Read-only
    Check {
        #[arg(long)]
        json: bool,
    },
    /// Run one of the commands that `check` lists. Startup records are copied first
    Run {
        /// Drive letter of the Windows to repair
        drive: String,
        command: String,
        /// Really run it; without this it is only shown
        #[arg(long)]
        yes: bool,
    },
    /// Ask the AI helper which command fits. It only advises
    Ask {
        /// What happens when the PC starts, with any error code
        question: String,
        /// Drive letter of the Windows, if there are several
        #[arg(long)]
        drive: Option<String>,
    },
    /// What to type in the Windows recovery tools on a PC that does not start
    Sheet,
}

fn duplicates(folders: &[PathBuf], min_size: u64, remove: Option<Keep>) -> Result<()> {
    use rx_tidy::dupes;
    let stop = std::sync::atomic::AtomicBool::new(false);
    let mut line = progress_line();
    let f = dupes::find(folders, min_size, &stop, |p| {
        if p.total > 0 {
            line(p.stage, p.done, p.total)
        }
    })?;
    eprintln!();
    for g in &f.groups {
        println!("{} x {}  {}", g.files.len(), human(g.size), &g.hash[..16]);
        for c in &g.files {
            println!("    {}", c.path.display());
        }
    }
    let extra: u64 = f.groups.iter().map(|g| g.extra()).sum();
    outcome(format!(
        "{} file(s) looked at, {} stored more than once, {} could be freed",
        f.files_seen,
        f.groups.len(),
        human(extra)
    ));
    for (n, what) in [
        (f.unreadable, "file(s) or folder(s) could not be read"),
        (f.online_only, "item(s) stored online only were left out"),
        (
            f.folders_skipped,
            "program or system folder(s) were left out",
        ),
    ] {
        if n > 0 {
            println!("{n} {what}");
        }
    }
    let Some(keep) = remove else { return Ok(()) };
    let jobs: Vec<_> = f
        .groups
        .into_iter()
        .map(|g| {
            let mut v: Vec<PathBuf> = g.files.into_iter().map(|c| c.path).collect();
            let keep = match keep {
                Keep::Oldest => v.remove(0),
                Keep::Newest => v.remove(v.len() - 1),
            };
            dupes::Removal { keep, remove: v }
        })
        .collect();
    let r = dupes::remove(&jobs, &stop, |_| {})?;
    outcome(format!(
        "{} extra copies moved to the Recycle Bin or Trash, {}",
        r.files,
        human(r.bytes)
    ));
    for (p, why) in &r.failed {
        println!("left alone: {}: {why}", p.display());
    }
    if !r.failed.is_empty() {
        bail!("{} file(s) were left alone", r.failed.len());
    }
    Ok(())
}

fn startup(c: StartupCmd) -> Result<()> {
    use rx_tidy::startup;
    let show = |i: &startup::Item| {
        let state = i
            .mode
            .as_deref()
            .unwrap_or(if i.enabled { "enabled" } else { "disabled" });
        let mark = match (i.system, i.missing) {
            (true, _) => "  [system]",
            (_, true) => "  [program is gone]",
            _ => "",
        };
        println!("{state:<10} {}  {}  {}{mark}", i.id, i.name, i.company);
    };
    match c {
        StartupCmd::List { json: true } => {
            println!("{}", serde_json::to_string_pretty(&startup::list()?)?)
        }
        StartupCmd::List { json: false } => {
            let l = startup::list()?;
            l.items.iter().for_each(show);
            for p in l.problems {
                println!("note: {p}");
            }
        }
        StartupCmd::Set { item, to } => show(&startup::set(&item, &to)?),
    }
    Ok(())
}

fn boot(c: BootCmd) -> Result<()> {
    use rx_tidy::boot::{self, Fix};
    match c {
        BootCmd::Sheet => println!("{}", boot::recovery_sheet()),
        BootCmd::Check { json: true } => {
            println!("{}", serde_json::to_string_pretty(&boot::check()?)?)
        }
        BootCmd::Check { json: false } => {
            let r = boot::check()?;
            for i in &r.installs {
                let place = if i.this_pc {
                    "this computer"
                } else {
                    "another drive"
                };
                println!("Windows on {}: ({place}, {})", i.letter, i.disk.name);
                for f in &i.findings {
                    println!("  problem: {}", f.text);
                }
                if i.findings.is_empty() {
                    println!("  no problem found in what it needs to start");
                }
                for s in boot::steps(i) {
                    let mark = if s.suggested { "suggested" } else { "possible" };
                    println!("  {mark}: {}  ({})  {}", s.fix.id(), s.command, s.title);
                }
            }
            for l in &r.locked {
                println!("{l} cannot be read; unlock it first if BitLocker protects it");
            }
            if r.installs.is_empty() {
                println!("no Windows was found on the drives of this computer");
            }
        }
        BootCmd::Run {
            drive,
            command,
            yes,
        } => {
            let fix = Fix::from_id(&command).context("no such command; see `boot check`")?;
            let drive = drive.trim_end_matches([':', '\\']);
            if !yes {
                let r = boot::check()?;
                let i = r
                    .installs
                    .iter()
                    .find(|i| i.letter.eq_ignore_ascii_case(drive))
                    .with_context(|| format!("no Windows was found on {drive}:"))?;
                let argv =
                    boot::command(fix, i).context("this command does not fit this Windows")?;
                println!("{}\nWould run: {}", fix.about(), argv.join(" "));
                println!("Add --yes to run it.");
                return Ok(());
            }
            let r = boot::run(drive, fix, |l| println!("  {l}"))?;
            if let Some(b) = &r.backup {
                println!("earlier startup records: {}", b.display());
            }
            outcome(r.text.clone());
            if !r.ok {
                bail!("{command} did not succeed");
            }
        }
        BootCmd::Ask { question, drive } => {
            let r = boot::check()?;
            let i = r
                .installs
                .iter()
                .find(|i| {
                    drive.as_ref().is_none_or(|d| {
                        i.letter
                            .eq_ignore_ascii_case(d.trim_end_matches([':', '\\']))
                    })
                })
                .context("no such Windows was found")?;
            let commands: Vec<_> = boot::steps(i)
                .iter()
                .map(|s| (s.fix.id().to_string(), s.about.to_string()))
                .collect();
            let stop = std::sync::atomic::AtomicBool::new(false);
            let h = rx_ai::Helper::start(&rx_ai::setup::folder()?, &stop)?;
            let a = h.boot_help(&boot::facts(i), &question, &commands, &stop)?;
            println!("{}", a.answer);
            for p in a.commands {
                println!("try: {}: {}", p.id, p.why);
            }
        }
    }
    Ok(())
}

#[derive(Subcommand)]
enum AiCmd {
    /// Download the AI helper. Choose a folder that is NOT on a drive you want to recover files from
    Setup {
        #[arg(long)]
        folder: Option<PathBuf>,
    },
    /// Ask about results, or what to do next
    Ask {
        question: String,
        /// Text file with results to explain, such as saved output of another command
        #[arg(long)]
        about: Option<PathBuf>,
    },
    /// Say what each recovered document in a folder is about, or find one
    Sort {
        folder: PathBuf,
        /// Only show documents that fit this description
        #[arg(long)]
        find: Option<String>,
        #[arg(long)]
        csv: Option<PathBuf>,
    },
}

fn ai(action: AiCmd) -> Result<()> {
    use rx_ai::{setup, Helper};
    let stop = std::sync::atomic::AtomicBool::new(false);
    let start = || {
        eprintln!("starting the AI helper…");
        Helper::start(&setup::folder()?, &stop)
    };
    match action {
        AiCmd::Setup { folder } => {
            let dir = folder.map_or_else(setup::folder, Ok)?;
            let mut p = progress_line();
            setup::install(&dir, |s, d, t| {
                p(s, d, t);
                true
            })?;
            eprintln!();
            println!("AI helper ready in {}", dir.display());
        }
        AiCmd::Ask { question, about } => {
            let facts = match about {
                Some(p) => std::fs::read_to_string(p)?,
                None => "Nothing has been scanned yet.".into(),
            };
            let a = start()?.explain(&facts, &question, &stop)?;
            if let Some(s) = a.safety {
                println!("{s}");
            }
            println!("{}", a.answer);
            for s in a.next_steps {
                println!("next: {}: {}", s.tool, s.why);
            }
        }
        AiCmd::Sort { folder, find, csv } => {
            let h = start()?;
            let mut p = progress_line();
            let r = h.sort(&folder, &stop, &mut p)?;
            eprintln!();
            let show: Vec<usize> = match &find {
                Some(w) => h.find(&r.files, w, &stop, |_, _| {})?,
                None => (0..r.files.len()).collect(),
            };
            for &i in &show {
                let f = &r.files[i];
                println!("{:<24} {}  {}", f.kind, f.path.display(), f.summary);
            }
            if show.is_empty() {
                println!("nothing found");
            }
            if r.failed > 0 {
                println!("{} document(s) could not be described", r.failed);
            }
            if let Some(out) = csv {
                use std::io::Write;
                let mut w = std::fs::File::create(out)?;
                writeln!(w, "kind,file,ai_summary")?;
                let c = rx_forensic::csv;
                for &i in &show {
                    let f = &r.files[i];
                    let path = f.path.display().to_string();
                    writeln!(w, "{},{},{}", c(&f.kind), c(&path), c(&f.summary))?;
                }
            }
        }
    }
    Ok(())
}

fn progress_line() -> impl FnMut(&str, u64, u64) {
    let mut last = std::time::Instant::now();
    move |phase, done, total| {
        if last.elapsed().as_millis() > 500 {
            last = std::time::Instant::now();
            eprint!(
                "\r{phase}: {:.1}%      ",
                done as f64 * 100.0 / total.max(1) as f64
            );
        }
    }
}

/// Every file on a source, live and deleted.
/// Make an E01 image, then read it back and check it.
fn make_e01(
    src: &dyn BlockSource,
    dest: &Path,
    info: &rx_media::ewf::EwfInfo,
    split: u64,
) -> Result<()> {
    let mut p = progress_line();
    let c = rx_media::ewf::write::create(src, dest, info, split, |d, _| {
        p("imaging", d, src.size());
        true
    })?
    .context("stopped")?;
    eprintln!();
    outcome(format!(
        "{} in {} file(s)  MD5 {}  SHA-1 {}",
        human(c.size),
        c.files.len(),
        c.md5,
        c.sha1
    ));
    for (o, n) in &c.bad {
        outcome(format!("unreadable: {n} bytes at offset {o}"));
    }
    let back = FileSource::open(dest)?;
    let v = back
        .evidence()
        .context("the new image does not open")?
        .verify(|d, t| p("checking", d, t));
    eprintln!();
    if v.matches != Some(true) || v.md5 != c.md5 || !v.damaged.is_empty() {
        bail!("the image was not written correctly; do not rely on it");
    }
    outcome("VERIFIED: the image was read back and matches".into());
    Ok(())
}

fn list_files(src: &FileSource) -> rx_fs::undelete::ScanResult {
    let opts = rx_fs::undelete::Options {
        include_live: true,
        cancel: None,
    };
    let r = rx_fs::undelete::scan_source(src, &opts, &mut progress_line());
    eprintln!();
    for v in &r.volumes {
        if let Some(e) = &v.error {
            outcome(format!(
                "volume @{} {} could not be read: {e}",
                v.offset, v.fs
            ));
        }
    }
    r
}

fn day(s: &Option<String>) -> Result<Option<i64>> {
    s.as_ref()
        .map(|s| {
            rx_forensic::timeline::parse_day(s)
                .with_context(|| format!("'{s}' is not a date like 2026-12-31"))
        })
        .transpose()
}

fn file_hash_note(what: &str, p: &Path) -> Result<()> {
    let (h, n) = hash_file(p)?;
    outcome(format!(
        "{what}: {} ({n} bytes) SHA-256 {}",
        p.display(),
        h.sha256
    ));
    Ok(())
}

fn hash_check(
    source: &Path,
    flag: Option<&Path>,
    ignore: Option<&Path>,
    csv: Option<&Path>,
) -> Result<()> {
    use rx_forensic::hashset::{check, write_csv, HashSetList};
    if flag.is_none() && ignore.is_none() {
        bail!("give at least one list: --flag or --ignore");
    }
    let flag = flag.map(HashSetList::load).transpose()?;
    let ignore = ignore.map(HashSetList::load).transpose()?;
    let mut p = progress_line();
    let c = check(source, flag.as_ref(), ignore.as_ref(), |s, d, t| {
        p(s, d, t);
        true
    })?;
    eprintln!();
    for r in c.rows.iter().filter(|r| r.flagged) {
        outcome(format!(
            "FLAGGED  {}{}  SHA-256 {}",
            r.path,
            if r.deleted { " (deleted)" } else { "" },
            r.digests.sha256
        ));
    }
    outcome(format!(
        "{} flagged, {} unknown, {} known-good left out, {} could not be read",
        c.flagged,
        c.rows.len() - c.flagged,
        c.known,
        c.failed.len()
    ));
    if let Some(p) = csv {
        write_csv(&c, std::fs::File::create(p)?)?;
        file_hash_note("results", p)?;
    }
    Ok(())
}

fn case_cmd(c: CaseCmd) -> Result<()> {
    use rx_forensic::case::{Case, Details};
    match c {
        CaseCmd::New {
            dir,
            number,
            examiner,
            agency,
            description,
        } => {
            Case::create(
                &dir,
                Details {
                    number,
                    examiner,
                    agency,
                    description,
                    created: String::new(),
                },
            )?;
            println!(
                "case started. Add --case \"{}\" to any command to log it.",
                dir.display()
            );
        }
        CaseCmd::Note { dir, text } => {
            let e = Case::open(&dir)?.log("note", &text)?;
            println!("entry {} added", e.seq);
        }
        CaseCmd::Check { dir } => {
            let c = Case::open(&dir)?.check();
            if let Some(p) = c.problem {
                bail!("THE CASE LOG HAS BEEN ALTERED: {p}");
            }
            println!("log intact: {} entries", c.events);
            println!("seal: {}", c.seal);
            println!("Write the seal down outside this folder; it proves the log was not rewritten later.");
        }
        CaseCmd::Report { dir, out } => {
            std::fs::write(&out, Case::open(&dir)?.report_html()?)?;
            println!("report written to {}", out.display());
        }
    }
    Ok(())
}

fn print_raid(c: &rx_media::raid::RaidConfig) {
    use rx_media::raid::Level;
    println!("  level   {}", c.level.name());
    if !matches!(c.level, Level::R1 | Level::Linear) {
        println!("  chunk   {}", human(c.chunk));
    }
    if matches!(c.level, Level::R5 | Level::R6) {
        println!("  layout  {}", c.layout.name());
    }
    for (i, m) in c.members.iter().enumerate() {
        match m {
            Some(m) => println!(
                "  disk {}  {} from byte {}",
                i + 1,
                m.path.display(),
                m.offset
            ),
            None => println!("  disk {}  missing, rebuilt from the others", i + 1),
        }
    }
}

fn save_raid(c: &rx_media::raid::RaidConfig, to: &Path) -> Result<()> {
    if to.exists() {
        bail!("{} already exists; choose another name", to.display());
    }
    let mut c = c.clone();
    for m in c.members.iter_mut().flatten() {
        m.path = std::path::absolute(&m.path)?;
    }
    let size = c.open()?.size();
    c.save(to)?;
    outcome(format!(
        "saved {} ({}); open it like a disk image, for example: diskwitness undelete {}",
        to.display(),
        human(size),
        to.display()
    ));
    Ok(())
}

fn raid_cmd(c: RaidCmd) -> Result<()> {
    use rx_media::raid::{Layout, Level, MemberConfig, RaidConfig};
    match c {
        RaidCmd::Find {
            disks,
            missing,
            ignore_metadata,
            save,
        } => {
            let mut configs = Vec::new();
            if !ignore_metadata {
                let (found, problems) = rx_fs::raidscan::find_md(&disks)?;
                for f in found {
                    println!("{}", f.name);
                    print_raid(&f.config);
                    f.notes.iter().for_each(|n| println!("  note: {n}"));
                    configs.push(f.config);
                }
                problems.iter().for_each(|p| println!("problem: {p}"));
                if configs.is_empty() && !problems.is_empty() {
                    bail!("the array's own settings could not be used; --ignore-metadata works them out from the data");
                }
            }
            if configs.is_empty() {
                println!("no settings stored on the disks; working them out from the data");
                let mut p = progress_line();
                let g = rx_fs::raidscan::guess(&disks, missing, |d, t| {
                    p("trying combinations", d, t);
                    true
                })?;
                eprintln!();
                if g.is_empty() {
                    bail!("no combination makes sense; check that every disk is listed and --missing is right");
                }
                if g.len() > 1 {
                    println!("{} combinations fit equally well:", g.len());
                }
                for x in g {
                    println!("possible array (score {})", x.score);
                    print_raid(&x.config);
                    configs.push(x.config);
                }
            }
            if let Some(to) = save {
                match &configs[..] {
                    [one] => save_raid(one, &to)?,
                    _ => bail!("more than one array fits, so nothing was saved; use `raid build` with the settings you want"),
                }
            }
        }
        RaidCmd::Build {
            disks,
            level,
            chunk,
            layout,
            offset,
            save,
        } => {
            let level = Level::parse(&level).context("unknown RAID level")?;
            let layout = Layout::parse(&layout).context("unknown layout")?;
            let mut members = Vec::new();
            for d in &disks {
                members.push(if d.as_os_str() == "missing" {
                    None
                } else {
                    let size = FileSource::open(d)
                        .with_context(|| format!("opening {}", d.display()))?
                        .size();
                    Some(MemberConfig {
                        path: d.clone(),
                        offset,
                        size: size.saturating_sub(offset),
                    })
                });
            }
            let c = RaidConfig {
                diskwitness_raid: 1,
                level,
                chunk: chunk * 1024,
                layout,
                members,
            };
            print_raid(&c);
            if let Some(f) = c.open()?.consistency(400) {
                println!(
                    "  check   parity or copies agree on {:.0}% of samples",
                    f * 100.0
                );
            }
            save_raid(&c, &save)?;
        }
    }
    Ok(())
}

fn to_vm(o: &rx_vm::Options) -> Result<()> {
    if o.decrypted {
        unlock(&o.source)?;
    }
    if let Some(&n) = SNAPSHOT.get() {
        rx_fs::vss::show(&o.source, n)?;
    }
    let mut p = progress_line();
    let r = rx_vm::convert(o, |s, d, t| {
        p(s, d, t);
        true
    });
    eprintln!();
    let c = r?.context("stopped")?;
    outcome(format!(
        "{}: a disk of {} in a file of {}",
        c.path.display(),
        human(c.disk_size),
        human(c.file_size)
    ));
    outcome(format!("SHA-256 of the disk inside: {}", c.sha256));
    for (at, n) in &c.unreadable {
        outcome(format!("unreadable: {n} bytes at offset {at}"));
    }
    if c.unreadable_ranges > c.unreadable.len() as u64 {
        outcome(format!(
            "… and {} more unreadable places",
            c.unreadable_ranges - c.unreadable.len() as u64
        ));
    }
    for n in &c.notes {
        outcome(format!("note: {}", n.text));
    }
    if c.verified {
        outcome("VERIFIED: the file was read back and matches what was read".into());
    }
    Ok(())
}

fn vm_cmd(c: VmCmd) -> Result<()> {
    use rx_vm::{App, Target};
    match c {
        VmCmd::List { json } => {
            let mut all = Vec::new();
            for d in rx_vm::detect() {
                let (machines, error) = match d.tool.as_ref().map(|_| rx_vm::list(d.app)) {
                    Some(Ok(m)) => (m, None),
                    Some(Err(e)) => (vec![], Some(format!("{e:#}"))),
                    None => (vec![], None),
                };
                if !json {
                    match (&d.tool, &error) {
                        (None, _) => println!("{}: not found", d.name),
                        (_, Some(e)) => println!("{}: {e}", d.name),
                        _ => println!("{}: {} virtual machine(s)", d.name, machines.len()),
                    }
                    for m in &machines {
                        let state = format!("{:?}", m.state).to_lowercase();
                        println!("  {:<8} {}  [{}]", state, m.name, m.id);
                    }
                }
                all.push(serde_json::json!({
                    "app": d.app, "name": d.name, "tool": d.tool, "machines": machines, "error": error,
                }));
            }
            if json {
                println!("{}", serde_json::to_string_pretty(&all)?);
            }
        }
        VmCmd::Attach {
            disk,
            app,
            vm,
            new,
            memory,
            folder,
        } => {
            let app = App::parse(&app).context("--app must be virtualbox, vmware or hyperv")?;
            let to = match (vm, new) {
                (Some(m), _) => Target::Existing(m),
                (_, Some(name)) => Target::New {
                    name,
                    memory_mb: memory,
                    folder,
                },
                _ => bail!("choose --vm or --new"),
            };
            let a = rx_vm::attach(&disk, app, &to)?;
            for l in &a.done {
                outcome(l.clone());
            }
            for l in &a.notes {
                outcome(format!("note: {l}"));
            }
            println!("To undo:");
            for l in &a.undo {
                println!("  {l}");
            }
        }
    }
    Ok(())
}

fn run_cmd(cmd: Cmd) -> Result<()> {
    match cmd {
        Cmd::Case(c) => case_cmd(c)?,
        Cmd::Raid(c) => raid_cmd(c)?,
        Cmd::Vm(c) => vm_cmd(c)?,
        Cmd::ToVm {
            source,
            out,
            format,
            partition,
            verify,
            read_only,
            try_anyway,
        } => {
            let name = format
                .or_else(|| Some(out.extension()?.to_str()?.to_string()))
                .unwrap_or_default();
            let format = rx_vm::Format::parse(&name).context(
                "choose --format vmdk (VMware), vdi (VirtualBox), vhdx or vhd (Hyper-V)",
            )?;
            let o = rx_vm::Options {
                partition,
                verify,
                read_only,
                decrypted: SECRET.get().is_some(),
                even_if_tight: try_anyway,
                ..rx_vm::Options::new(source, out, format)
            };
            to_vm(&o)?
        }
        Cmd::Snapshots { source, quick } => {
            unlock(&source)?;
            if !quick {
                find_deleted_snapshots(&source)?;
            }
            let all = rx_fs::vss::list(&source)?;
            for s in &all {
                println!(
                    "{:>3}  {}  volume at byte {}  {}  {}{}",
                    s.number,
                    snapshot_date(s),
                    s.volume,
                    human(s.size),
                    s.id,
                    if s.deleted {
                        format!("  DELETED, {}% left", s.complete)
                    } else {
                        String::new()
                    }
                );
                if let Some(n) = &s.note {
                    println!("     {n}");
                }
            }
            let deleted = all.iter().filter(|s| s.deleted).count();
            println!("{} shadow copies, {deleted} of them deleted", all.len());
            if !quick {
                println!("A deleted copy whose own list was overwritten cannot be found, so there may have been more.");
            }
            if !all.is_empty() {
                println!("To get files back as they were: diskwitness --snapshot <number> undelete {} --all --out <folder on another drive>", source.display());
            }
        }
        Cmd::Bitlocker { source } => {
            let found = rx_crypt::find(&source)?;
            if found.is_empty() {
                println!("no BitLocker, LUKS or FileVault volumes found");
            }
            for v in &found {
                println!(
                    "{} volume at byte {}  {}  {}  {}",
                    v.kind,
                    v.offset,
                    human(v.length),
                    v.method,
                    v.label
                );
                if let Some(e) = &v.error {
                    println!("  problem: {e}");
                }
                for p in &v.protectors {
                    println!("  unlocks with: {}", p.name());
                }
                for id in &v.recovery_ids {
                    println!("  recovery key ID: {id}");
                }
            }
            if SECRET.get().is_some() && !found.is_empty() {
                unlock(&source)?;
                outcome("the key fits".into());
            }
        }
        Cmd::HashCheck {
            source,
            flag,
            ignore,
            csv,
        } => {
            unlock(&source)?;
            hash_check(&source, flag.as_deref(), ignore.as_deref(), csv.as_deref())?
        }
        Cmd::Verify { image } => {
            let src = FileSource::open(&image)?;
            let Some(e) = src.evidence() else {
                bail!("{} is not an E01 evidence image", image.display());
            };
            let i = &e.info;
            for (k, v) in [
                ("case number", &i.case_number),
                ("evidence number", &i.evidence_number),
                ("description", &i.description),
                ("examiner", &i.examiner),
                ("notes", &i.notes),
            ] {
                if !v.is_empty() {
                    println!("{k}: {v}");
                }
            }
            println!("{} in {} segment file(s)", human(e.size()), i.segments);
            let mut p = progress_line();
            let v = e.verify(|d, t| p("verifying", d, t));
            eprintln!();
            let stored = |s: &Option<String>| s.clone().unwrap_or_else(|| "not stored".into());
            outcome(format!(
                "MD5   computed {}  stored {}",
                v.md5,
                stored(&i.stored_md5)
            ));
            outcome(format!(
                "SHA-1 computed {}  stored {}",
                v.sha1,
                stored(&i.stored_sha1)
            ));
            for (o, n) in &v.damaged {
                outcome(format!("damaged: {n} bytes at offset {o}"));
            }
            match v.matches {
                Some(true) => {
                    outcome("VERIFIED: the data matches the hashes stored in the image".into())
                }
                Some(false) => {
                    bail!("NOT VERIFIED: the data does not match the hashes stored in the image")
                }
                None => {
                    outcome("the image holds no hash, so there is nothing to compare with".into())
                }
            }
        }
        Cmd::Timeline {
            source,
            out,
            from,
            to,
        } => {
            guard_output(&source, &out)?;
            let (from, to) = (day(&from)?, day(&to)?.map(|t| t + 86399));
            let src = open(&source)?;
            let r = list_files(&src);
            if r.volumes.is_empty() {
                bail!("no supported filesystem found");
            }
            let ev = rx_forensic::timeline::build(&r.entries, from, to);
            let mut w = std::io::BufWriter::new(std::fs::File::create(&out)?);
            rx_forensic::timeline::write_csv(&ev, &mut w)?;
            std::io::Write::flush(&mut w)?;
            outcome(format!("{} events", ev.len()));
            if ev.iter().any(|e| e.fs.starts_with("FAT")) {
                outcome("FAT stores local time, so its times are not true UTC".into());
            }
            file_hash_note("timeline", &out)?;
        }
        Cmd::Ai { action } => ai(action)?,
        Cmd::Duplicates {
            folders,
            min_size,
            remove,
        } => duplicates(&folders, min_size, remove)?,
        Cmd::Startup(c) => startup(c)?,
        Cmd::Boot(c) => boot(c)?,
        Cmd::Activity { source, only, csv } => {
            use rx_forensic::activity::{collect, write_csv, Kind};
            unlock(&source)?;
            let mut kinds = Kind::ALL.to_vec();
            if let Some(o) = &only {
                kinds.clear();
                for w in o.split(',') {
                    let k = Kind::ALL.into_iter().find(|k| k.name() == w.trim());
                    kinds.push(k.with_context(|| format!("unknown kind {w}"))?);
                }
            }
            let mut p = progress_line();
            let f = collect(&source, &kinds, |s, d, t| {
                p(s, d, t);
                true
            })?;
            eprintln!();
            for i in f.items.iter().take(200) {
                println!(
                    "{:<20}  {:<8}  {:<10}  {}  [{}]{}",
                    i.time.map(rx_forensic::utc).unwrap_or_else(|| "-".into()),
                    i.kind.name(),
                    i.user,
                    i.what,
                    i.detail,
                    if i.deleted {
                        " (from a deleted file)"
                    } else {
                        ""
                    }
                );
            }
            if f.items.len() > 200 {
                println!("… {} more; use --csv for all of them", f.items.len() - 200);
            }
            for x in &f.failed {
                outcome(format!("not read: {x}"));
            }
            for k in &kinds {
                let n = f.items.iter().filter(|i| i.kind == *k).count();
                outcome(format!("{}: {n}", k.name()));
            }
            if let Some(p) = csv {
                write_csv(&f, std::fs::File::create(&p)?)?;
                file_hash_note("results", &p)?;
            }
        }
        Cmd::Search {
            source,
            words,
            no_documents,
            limit,
            csv,
        } => {
            let src = open(&source)?;
            let r = list_files(&src);
            let mut p = progress_line();
            let mut f = rx_forensic::search::search(&src, &words, &r.entries, limit, |d, t| {
                p("searching", d, t);
                true
            })?;
            if !no_documents && !f.truncated {
                let e = &r.entries;
                rx_forensic::search::documents(&src, &words, e, limit, &mut f, |d, t| {
                    p("opening documents", d, t);
                    true
                })?;
            }
            eprintln!();
            for h in f.hits.iter().take(200) {
                println!(
                    "{:>14}  {:<6}  {}{}  |{}|",
                    h.offset,
                    h.encoding,
                    h.file
                        .as_deref()
                        .unwrap_or("(no file: unallocated or system area)"),
                    if h.deleted { " (deleted)" } else { "" },
                    h.context
                );
            }
            if f.hits.len() > 200 {
                println!("… {} more; use --csv for all of them", f.hits.len() - 200);
            }
            outcome(format!(
                "{} match(es){}",
                f.hits.len(),
                if f.truncated {
                    "; stopped at the limit, there are more"
                } else {
                    ""
                }
            ));
            if !no_documents {
                outcome(format!(
                    "{} document(s) and archive(s) opened, {} without readable text",
                    f.opened,
                    f.closed.len()
                ));
            }
            for (o, n) in &f.unreadable {
                outcome(format!("not searched: {n} unreadable bytes at offset {o}"));
            }
            if let Some(p) = csv {
                rx_forensic::search::write_csv(&f, std::fs::File::create(&p)?)?;
                file_hash_note("results", &p)?;
            }
        }
        Cmd::Info { source } => {
            let src = open(&source).with_context(|| format!("opening {}", source.display()))?;
            println!("{}: {}", src.describe(), human(src.size()));
            let t = rx_partition::volumes(&src)?;
            for w in &t.warnings {
                println!("  warning: {w}");
            }
            if t.partitions.is_empty() {
                println!("  no partition table; checking for a bare filesystem");
                if let Some(b) = rx_fs::bootsector::identify(&src.read_vec(0, 512)?) {
                    println!("  filesystem at offset 0: {:?} {}", b.kind, b.label_or_oem);
                }
            }
            for p in &t.partitions {
                let slice = SliceSource {
                    inner: &src,
                    start: p.offset(),
                    len: p.len(),
                };
                let fs = slice
                    .read_vec(0, 512)
                    .ok()
                    .and_then(|b| rx_fs::bootsector::identify(&b))
                    .map(|b| format!("{:?}", b.kind))
                    .unwrap_or_else(|| "-".into());
                println!(
                    "  #{:<2} {:?} start LBA {:>12}  {:>10}  {:<22} fs={fs} {}{}",
                    p.index,
                    p.scheme,
                    p.start_lba,
                    human(p.len()),
                    p.type_name,
                    p.name,
                    if p.bootable { " [boot]" } else { "" }
                );
            }
        }
        Cmd::FindPartitions { source } => {
            let src = FileSource::open_raw(&source)?;
            let found = rx_repair::lost::find(&src, |_| {});
            if found.is_empty() {
                println!("no intact volumes found");
            }
            for v in &found {
                print_volume(v);
            }
            if found.iter().any(|v| v.restorable) {
                println!("To put lost partitions back: diskwitness repair partitions {} --at <offset> --journal <folder on another drive>", source.display());
            }
        }
        Cmd::Image {
            source,
            dest,
            case_number,
            evidence_number,
            description,
            examiner,
            notes,
            split,
            map,
            block_size,
            limit,
        } => {
            guard_output(&source, &dest)?;
            let whole = open(&source)?;
            let src = rx_media::SliceSource {
                len: limit.unwrap_or(u64::MAX).min(whole.size()),
                start: 0,
                inner: &whole,
            };
            if dest
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("e01"))
            {
                let info = rx_media::ewf::EwfInfo {
                    case_number,
                    evidence_number,
                    description,
                    examiner,
                    notes,
                    ..Default::default()
                };
                return make_e01(&src, &dest, &info, split << 20);
            }
            let map = map.unwrap_or_else(|| PathBuf::from(format!("{}.map.json", dest.display())));
            let opts = rx_media::imaging::ImagingOptions {
                block_size,
                ..Default::default()
            };
            let m = rx_media::imaging::image(&src, &dest, &map, &opts, |m| {
                eprint!(
                    "\r{:5.1}%  good {}  bad {}   ",
                    m.next_offset as f64 * 100.0 / m.size.max(1) as f64,
                    human(m.good_bytes),
                    human(m.bad_bytes())
                );
            })?;
            eprintln!();
            println!(
                "image complete: {} good, {} unreadable in {} range(s); map {}",
                human(m.good_bytes),
                human(m.bad_bytes()),
                m.bad.len(),
                map.display()
            );
            file_hash_note("image", &dest)?;
        }
        Cmd::Capacity {
            source,
            journal,
            yes,
        } => {
            if !yes {
                bail!("nothing written. This test writes small blocks all over {} and puts the original contents back. Copy anything important off it first, then add --yes.", source.display());
            }
            guard_output(&source, &journal)?;
            let c = rx_repair::capacity::test(
                &source.to_string_lossy(),
                &journal,
                |i, n| eprint!("\rround {} of up to {n}   ", i + 1),
                &std::sync::atomic::AtomicBool::new(false),
            )?;
            eprintln!();
            use rx_repair::capacity::Verdict;
            match c.verdict {
                Verdict::Genuine => println!(
                    "GENUINE: {} claimed, and data survives everywhere it was tested ({} blocks)",
                    human(c.claimed),
                    c.tested
                ),
                Verdict::Fake => {
                    println!(
                        "FAKE: claims {}, really holds about {}",
                        human(c.claimed),
                        human(c.real)
                    );
                    if c.wraps {
                        println!("Files saved past that point overwrite earlier files.");
                    }
                    println!("To save what is on it: diskwitness image {} <file on another drive> --limit {}", source.display(), c.real);
                }
                Verdict::Faulty => println!(
                    "FAULTY: {} of {} tested blocks lost their data; do not trust this drive",
                    c.failed, c.tested
                ),
            }
            println!("real bytes: {}", c.real);
            if !c.restored {
                bail!("some original contents could not be put back; try: diskwitness repair undo {} --yes", c.journal.display());
            }
        }
        Cmd::Carve {
            source,
            out_dir,
            align,
            types,
            dry_run,
            pieces,
            reach,
        } => {
            guard_output(&source, &out_dir)?;
            let src = open(&source)?;
            let mut carvers = rx_carve::default_carvers();
            if let Some(t) = &types {
                let want: Vec<String> = t
                    .split(',')
                    .map(|s| s.trim().to_ascii_lowercase())
                    .collect();
                carvers.retain(|c| {
                    want.iter()
                        .any(|w| w == c.ext() || c.name().to_ascii_lowercase().contains(w.as_str()))
                });
                if carvers.is_empty() {
                    bail!("no carver matches --types {t}");
                }
            }
            if !dry_run {
                std::fs::create_dir_all(&out_dir)?;
            }
            let size = src.size();
            let opts = rx_carve::ScanOptions {
                align,
                ..Default::default()
            };
            use rx_carve::join::{Broken, Piece, Range};
            use rx_carve::quality::Verdict;
            let mut report = Report::new();
            // What was found out about each item of the report, in order.
            let mut notes = Vec::new();
            let mut counts = [0usize; 3];
            let mut save = |p: &Piece| {
                let name = format!("f{:012x}.{}", p.ranges[0].offset, p.ext);
                if std::fs::write(out_dir.join(&name), &p.data).is_err() {
                    return;
                }
                counts[p.quality.verdict as usize] += 1;
                notes.push((p.quality.clone(), p.ranges.clone()));
                report.items.push(RecoveredItem {
                    output_path: name,
                    source: src.describe(),
                    source_offset: Some(p.ranges[0].offset),
                    length: p.data.len() as u64,
                    hashes: hash_bytes(&p.data),
                    method: Method::Carved {
                        signature: p.format.into(),
                        validated: p.quality.verdict != Verdict::Damaged,
                    },
                    ai_assisted: false,
                });
            };
            let n = std::cell::Cell::new(0usize);
            let broken = std::cell::RefCell::new(Vec::new());
            let mut whole = Vec::new();
            rx_carve::scan_all(
                &src,
                &carvers,
                &opts,
                |h| {
                    if dry_run {
                        n.set(n.get() + 1);
                        println!("{:>14}  {:>10}  {}", h.offset, human(h.len), h.format);
                        return true;
                    }
                    let quality = rx_carve::quality::check(&src, h);
                    if pieces && quality.verdict == Verdict::Damaged && Broken::joinable(h.format) {
                        broken.borrow_mut().push(Broken {
                            offset: h.offset,
                            format: h.format,
                            hit: Some((h.clone(), quality)),
                        });
                        return false;
                    }
                    n.set(n.get() + 1);
                    let range = Range {
                        offset: h.offset,
                        length: h.len,
                    };
                    if quality.verdict == Verdict::Complete {
                        whole.push(range);
                    }
                    if let Ok(data) = src.read_vec(h.offset, h.len as usize) {
                        save(&Piece {
                            format: h.format,
                            ext: h.ext,
                            ranges: vec![range],
                            data,
                            quality,
                        });
                    }
                    true
                },
                |offset, format| {
                    if pieces && Broken::joinable(format) {
                        broken.borrow_mut().push(Broken {
                            offset,
                            format,
                            hit: None,
                        });
                    }
                },
                |pos| {
                    eprint!(
                        "\r{:5.1}%  {} file(s)   ",
                        pos as f64 * 100.0 / size.max(1) as f64,
                        n.get()
                    )
                },
            );
            eprintln!();
            let mut joined = 0;
            if pieces {
                let opts = rx_carve::join::JoinOptions {
                    reach: reach << 20,
                    ..Default::default()
                };
                rx_carve::join::rejoin(
                    &src,
                    broken.into_inner(),
                    &whole,
                    &opts,
                    |p| {
                        n.set(n.get() + 1);
                        joined += (p.ranges.len() == 2) as usize;
                        save(&p);
                    },
                    |i, all| eprint!("\rlooking for second pieces: {i} of {all}   "),
                );
                eprintln!();
            }
            if !dry_run {
                let mut json = serde_json::to_value(&report)?;
                let items = json["items"].as_array_mut().into_iter().flatten();
                for (item, (quality, ranges)) in items.zip(&notes) {
                    item["quality"] = serde_json::to_value(quality)?;
                    item["ranges"] = serde_json::to_value(ranges)?;
                }
                std::fs::write(
                    out_dir.join("diskwitness-report.json"),
                    serde_json::to_vec_pretty(&json)?,
                )?;
                println!(
                    "{} file(s) carved to {} (report: diskwitness-report.json)",
                    n.get(),
                    out_dir.display()
                );
                println!(
                    "{} complete, {} damaged, {} cannot tell; the report says why for each",
                    counts[0], counts[1], counts[2]
                );
                if pieces {
                    println!("{joined} of them joined from two pieces");
                }
            }
        }
        Cmd::Kinds { source, block, why } => {
            let src = open(&source)?;
            let mut from = 0;
            let mut last: Option<(rx_carve::classify::Kind, String)> = None;
            let mut follower = rx_carve::classify::Follower::default();
            let show = |from: u64, to: u64, k: &(rx_carve::classify::Kind, String)| {
                print!("{from:>14}  {:>10}  {}", human(to - from), k.0);
                println!(
                    "{}",
                    if why {
                        format!(": {}", k.1)
                    } else {
                        String::new()
                    }
                );
            };
            for at in (0..src.size()).step_by(block as usize) {
                let Ok(b) = src.read_vec(at, block as usize) else {
                    continue;
                };
                let k = follower.judge(&b);
                if last.as_ref().is_none_or(|l| l.0 != k.0) {
                    if let Some(l) = &last {
                        show(from, at, l);
                    }
                    from = at;
                    last = Some(k);
                }
            }
            if let Some(l) = &last {
                show(from, src.size(), l);
            }
        }
        Cmd::RecycleBin { dir, restore } => {
            let items = rx_fs::recyclebin::scan_dir(&dir);
            if items.is_empty() {
                println!("no $I records found under {}", dir.display());
            }
            let mut report = Report::new();
            for it in &items {
                println!(
                    "{}  {:>10}  deleted@{}  {}",
                    if it.r_file.is_some() {
                        "DATA  "
                    } else {
                        "ORPHAN"
                    },
                    human(it.size),
                    it.deleted_unix,
                    it.original_path
                );
                if let (Some(dest), Some(r)) = (&restore, &it.r_file) {
                    if r.is_dir() {
                        continue; // folders: Phase 1 lists them; recursive restore next
                    }
                    let fname = it
                        .original_path
                        .rsplit(['\\', '/'])
                        .next()
                        .unwrap_or("restored");
                    std::fs::create_dir_all(dest)?;
                    let mut to = dest.join(fname);
                    let mut k = 1;
                    while to.exists() {
                        to = dest.join(format!("{k}_{fname}"));
                        k += 1;
                    }
                    std::fs::copy(r, &to)?;
                    let (h, len) = hash_file(&to)?;
                    report.items.push(RecoveredItem {
                        output_path: to.display().to_string(),
                        source: r.display().to_string(),
                        source_offset: None,
                        length: len,
                        hashes: h,
                        method: Method::RecycleBin {
                            original_path: it.original_path.clone(),
                        },
                        ai_assisted: false,
                    });
                }
            }
            if let Some(dest) = restore {
                report.write_json(&dest.join("diskwitness-report.json"))?;
                println!(
                    "restored {} file(s) to {}",
                    report.items.len(),
                    dest.display()
                );
            }
        }
        Cmd::Undelete {
            source,
            out,
            filter,
            all,
            json,
        } => undelete(
            &source,
            out.as_deref(),
            filter.as_deref(),
            all,
            json.as_deref(),
        )?,
        Cmd::Surface { source, json } => {
            let src = FileSource::open_raw(&source)?;
            let mut p = progress_line();
            let s = rx_media::surface::scan(&src, |s| {
                p("reading", s.done, s.size);
                true
            });
            eprintln!();
            for (name, list) in [("unreadable", &s.bad), ("slow", &s.slow)] {
                for (o, n) in list.iter().take(200) {
                    println!("{name}: {n} bytes at offset {o}");
                }
            }
            println!(
                "1 MiB takes {:.1} ms on average, {:.0} ms at worst",
                s.average_ms, s.worst_ms
            );
            outcome(if s.bad.is_empty() && s.slow.is_empty() {
                format!("GOOD: all {} read without trouble", human(s.size))
            } else if s.bad.is_empty() {
                format!(
                    "CAUTION: everything can be read, but {} very slowly. Image this drive soon",
                    human(s.slow_bytes())
                )
            } else {
                format!(
                    "BAD: {} cannot be read. Image this drive before anything else",
                    human(s.bad_bytes())
                )
            });
            if let Some(p) = json {
                std::fs::write(&p, serde_json::to_vec_pretty(&s)?)?;
            }
        }
        Cmd::Health { json } => {
            let disks = rx_media::health::query();
            if json {
                println!("{}", serde_json::to_string_pretty(&disks)?);
            } else if disks.is_empty() {
                println!("No health data. On macOS/Linux install smartmontools (smartctl); on Windows run elevated for full counters.");
            }
            for d in &disks {
                if json {
                    break;
                }
                println!(
                    "{}  {}  {} {}  {}",
                    d.device,
                    d.model,
                    d.media,
                    human(d.size),
                    format!(
                        "{:?}",
                        d.verdict.unwrap_or(rx_media::health::Verdict::Unknown)
                    )
                    .to_uppercase()
                );
                let opt = |v: Option<i64>| v.map(|x| x.to_string()).unwrap_or_else(|| "-".into());
                println!(
                    "    reported: {}  temp: {}°C  hours: {}  wear: {}%  realloc: {}  pending: {}  uncorrectable: {}",
                    if d.reported.is_empty() { "-" } else { &d.reported },
                    opt(d.temperature_c),
                    opt(d.power_on_hours),
                    opt(d.wear_percent),
                    opt(d.reallocated_sectors),
                    opt(d.pending_sectors),
                    opt(d.uncorrectable_errors)
                );
                for r in &d.reasons {
                    println!("    - {r}");
                }
            }
        }
        Cmd::Hash { file } => {
            let (h, n) = hash_file(&file)?;
            println!("size    {n}\nsha256  {}\nblake3  {}", h.sha256, h.blake3);
        }
        Cmd::Ransom(rc) => ransom(rc)?,
        Cmd::Repair(rc) => repair(rc)?,
        Cmd::Tape(c) => tape(c)?,
    }
    Ok(())
}

fn tape(c: TapeCmd) -> Result<()> {
    let (sources, out, pick) = match c {
        TapeCmd::List { source, pick } => (source, None, pick),
        TapeCmd::Extract { source, out, pick } => (source, Some(out), pick),
        TapeCmd::Image { source, dest } => return tape_image(&source, &dest),
    };
    let mut reels = Vec::new();
    for s in &sources {
        if let Some(out) = &out {
            guard_output(s, out)?;
        }
        reels.extend(rx_tape::open(s, pick.block_size)?);
    }
    // Names from a tape could hold codes that control the terminal.
    let plain = |s: &str| s.replace(char::is_control, "?");
    let filter = pick.filter.map(|f| f.to_lowercase());
    let source = sources[0].display().to_string();
    let mut report = Report::new();
    let (mut files, mut problems, mut unsaved, mut bytes) = (0u64, 0u64, 0u64, 0u64);
    let mut save = rx_tape::Save::new(
        out.as_deref(),
        |e| {
            filter
                .as_ref()
                .is_none_or(|f| e.path.to_lowercase().contains(f))
        },
        |e, problem, saved| {
            use rx_tape::Kind;
            let is_file = matches!(e.kind, Kind::File | Kind::Hardlink);
            files += is_file as u64;
            bytes = bytes.saturating_add(e.size);
            problems += problem.is_some() as u64;
            unsaved += (saved.is_none() && is_file) as u64;
            let size = match e.kind {
                Kind::File => human(e.size),
                Kind::Folder => "<dir>".into(),
                Kind::Symlink | Kind::Hardlink => "<link>".into(),
                Kind::Other => "<device>".into(),
            };
            let mut line = format!("{size:>10}  {}", plain(&e.path));
            if let Some(l) = &e.link {
                line += &format!(" -> {}", plain(l));
            }
            if let Some(n) = e.older {
                line += &format!("  (older, index {n})");
            }
            if let Some(p) = problem {
                line += &format!("  [{p}]");
            }
            println!("{line}");
            if let Some((hashes, length)) = saved.and_then(|p| hash_file(p).ok()) {
                report.items.push(RecoveredItem {
                    output_path: saved.map_or(String::new(), |p| p.display().to_string()),
                    source: source.clone(),
                    source_offset: None,
                    length,
                    hashes,
                    method: Method::Undeleted {
                        filesystem: format!("{} tape", e.format),
                        original_path: e.path.clone(),
                        intact_percent: if problem.is_some() { 0 } else { 100 },
                    },
                    ai_assisted: false,
                });
            }
        },
        |n| println!("note: {}", plain(&n)),
    )?;
    let options = rx_tape::Options { older: pick.older };
    let r = rx_tape::read(&mut reels, &options, &mut save);
    drop(save);
    outcome(format!(
        "{files} file(s), {}, {problems} with problems",
        human(bytes)
    ));
    if let Some(out) = &out {
        let list = out.join("diskwitness-report.json");
        report.write_json(&list)?;
        outcome(format!(
            "saved {} file(s) to {}{}",
            files - unsaved,
            out.display(),
            match unsaved {
                0 => String::new(),
                n => format!("; {n} could not be saved"),
            }
        ));
        file_hash_note("recovery report", &list)?;
    }
    r
}

fn tape_image(source: &Path, dest: &Path) -> Result<()> {
    guard_output(source, dest)?;
    let mut last = std::time::Instant::now();
    for (i, reel) in rx_tape::open(source, 65536)?.iter_mut().enumerate() {
        let dest = match i {
            0 => dest.to_path_buf(),
            n => dest.with_extension(format!("p{n}.tap")),
        };
        let c = rx_tape::copy(reel.as_mut(), &dest, &mut |blocks, bytes| {
            if last.elapsed().as_millis() > 500 {
                last = std::time::Instant::now();
                eprint!("\r{blocks} blocks, {}      ", human(bytes));
            }
        })?;
        eprintln!();
        for (partition, block) in c.unreadable.iter().take(100) {
            outcome(format!(
                "unreadable: block {block} of partition {partition}"
            ));
        }
        for n in &c.notes {
            outcome(format!("note: {n}"));
        }
        outcome(format!(
            "{} blocks, {}, {} unreadable",
            c.blocks,
            human(c.bytes),
            c.unreadable.len()
        ));
        for f in &c.files {
            file_hash_note("tape image", f)?;
        }
    }
    Ok(())
}

fn ransom(rc: RansomCmd) -> Result<()> {
    use rx_ransom::*;
    match rc {
        RansomCmd::Scan {
            dir,
            json,
            signatures,
            max_files,
        } => {
            let db = match signatures {
                Some(p) => families::Db::load(&p)?,
                None => families::Db::builtin(),
            };
            let opts = scan::ScanOptions {
                max_files: max_files.unwrap_or(usize::MAX),
                ..Default::default()
            };
            let r = scan::scan(&dir, &db, &opts, |n, _| {
                if n % 500 == 0 {
                    eprint!("\r{n} files scanned   ");
                }
            });
            eprintln!();
            println!(
                "Scanned {} files under {}",
                r.files_scanned,
                r.root.display()
            );
            for (k, v) in &r.status_counts {
                println!("  {k:?}: {v}");
            }
            if !r.appended_exts.is_empty() {
                let mut e: Vec<_> = r.appended_exts.iter().collect();
                e.sort_by(|a, b| b.1.cmp(a.1));
                println!(
                    "Appended extensions: {}",
                    e.iter()
                        .take(8)
                        .map(|(k, v)| format!(".{k} ({v})"))
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
            for n in r.ransom_notes.iter().take(5) {
                println!("Possible ransom note: {}", n.display());
            }
            if r.candidates.is_empty() {
                println!("Family: not identified");
            }
            for c in r.candidates.iter().take(3) {
                println!(
                    "Family candidate: {} (score {}) — {}",
                    c.family.name,
                    c.score,
                    c.evidence.join("; ")
                );
            }
            let shadows = if cfg!(windows) {
                shadow::list().ok().map(|v| v.len())
            } else {
                None
            };
            println!("\nRecovery plan:");
            for (i, s) in plan::recommend(&r, shadows).iter().enumerate() {
                println!("{}. {}\n   {}", i + 1, s.title, s.why);
                if let Some(c) = &s.command {
                    println!("   > {c}");
                }
            }
            if let Some(j) = json {
                std::fs::write(&j, serde_json::to_vec_pretty(&r)?)?;
                println!("\nfull report: {}", j.display());
            }
        }
        RansomCmd::Shadows { copy } => {
            let list = shadow::list()?;
            match copy {
                None => {
                    if list.is_empty() {
                        println!("No shadow copies found. (Ransomware usually deletes them. For another drive or an image: diskwitness snapshots <drive or image>)");
                    }
                    for s in &list {
                        println!(
                            "{}  {}  {}\n    {}",
                            s.id, s.created, s.original_volume, s.device
                        );
                    }
                }
                Some(v) => {
                    let (id, rel, dest) = (&v[0], &v[1], PathBuf::from(&v[2]));
                    let dev = if id.starts_with(r"\\?\") {
                        id.clone()
                    } else {
                        list.iter()
                            .find(|s| {
                                s.id.trim_matches(['{', '}'])
                                    .eq_ignore_ascii_case(id.trim_matches(['{', '}']))
                            })
                            .map(|s| s.device.clone())
                            .context("no shadow copy with that ID")?
                    };
                    let files = shadow::copy_out(&dev, rel, &dest)?;
                    println!("copied {} file(s) to {}", files.len(), dest.display());
                }
            }
        }
        RansomCmd::Salvage {
            path,
            out_dir,
            min_region,
        } => {
            let files: Vec<PathBuf> = if path.is_dir() {
                walkdir::WalkDir::new(&path)
                    .into_iter()
                    .filter_map(Result::ok)
                    .filter(|e| e.file_type().is_file())
                    .map(|e| e.into_path())
                    .collect()
            } else {
                vec![path.clone()]
            };
            let mut summary = Vec::new();
            for f in files {
                let v = scan::analyze_file(&f)?;
                if !matches!(
                    v.status,
                    scan::Status::PartiallyEncrypted | scan::Status::Encrypted
                ) {
                    continue;
                }
                let sub = out_dir.join(f.file_name().unwrap_or_default());
                let r = salvage::salvage_file(&f, &sub, min_region)?;
                println!(
                    "{}: {:.0}% intact, {} carved file(s), {} region(s)",
                    f.display(),
                    r.intact_ratio() * 100.0,
                    r.carved.len(),
                    r.regions.len()
                );
                summary.push(r);
            }
            if summary.is_empty() {
                println!(
                    "no encrypted or partly encrypted files found at {}",
                    path.display()
                );
            } else {
                std::fs::create_dir_all(&out_dir)?;
                std::fs::write(
                    out_dir.join("salvage-report.json"),
                    serde_json::to_vec_pretty(&summary)?,
                )?;
            }
        }
        RansomCmd::Keystream {
            original,
            encrypted,
            header_skip,
            apply,
            out,
            keep_unverified,
        } => {
            let ks = keystream::derive(
                &std::fs::read(&original)?,
                &std::fs::read(&encrypted)?,
                header_skip,
            );
            println!(
                "keystream: {:?}, period {:?}, encrypted prefix {} bytes",
                ks.kind, ks.period, ks.encrypted_prefix
            );
            match ks.kind {
                keystream::KeystreamKind::NotEncrypted => {
                    println!("the two files are identical over their common length: wrong pair, or header_skip needed");
                    return Ok(());
                }
                keystream::KeystreamKind::Stream => println!(
                    "non-repeating keystream: works only if this family reuses key+nonce across files. Testing on other files will tell."
                ),
                keystream::KeystreamKind::RepeatingKey => println!("repeating XOR key of {} bytes found — weak crypto, recoverable", ks.bytes.len()),
            }
            let Some(target) = apply else { return Ok(()) };
            let out = out.context("--out is required with --apply")?;
            std::fs::create_dir_all(&out)?;
            let files: Vec<PathBuf> = if target.is_dir() {
                walkdir::WalkDir::new(&target)
                    .into_iter()
                    .filter_map(Result::ok)
                    .filter(|e| e.file_type().is_file())
                    .map(|e| e.into_path())
                    .collect()
            } else {
                vec![target]
            };
            let (mut ok, mut bad) = (0, 0);
            let mut report = Report::new();
            for f in files {
                let name = f
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();
                let (orig_ext, appended) = scan::split_exts(&name);
                let data = std::fs::read(&f)?;
                let dec = ks.apply(
                    &data,
                    header_skip,
                    ks.kind == keystream::KeystreamKind::RepeatingKey,
                );
                let good = orig_ext
                    .as_deref()
                    .is_some_and(|e| keystream::verify(e, &dec));
                if good || keep_unverified {
                    let out_name = match &appended {
                        Some(a) => name
                            .strip_suffix(&format!(".{a}"))
                            .unwrap_or(&name)
                            .to_string(),
                        None => name.clone(),
                    };
                    let to = out.join(&out_name);
                    std::fs::write(&to, &dec)?;
                    report.items.push(RecoveredItem {
                        output_path: out_name,
                        source: f.display().to_string(),
                        source_offset: None,
                        length: dec.len() as u64,
                        hashes: hash_bytes(&dec),
                        method: Method::Decrypted {
                            decryptor: format!(
                                "keystream-{:?}{}",
                                ks.kind,
                                if good { "" } else { "-unverified" }
                            ),
                        },
                        ai_assisted: false,
                    });
                }
                if good {
                    ok += 1
                } else {
                    bad += 1
                }
            }
            report.write_json(&out.join("diskwitness-report.json"))?;
            println!("{ok} file(s) decrypted and verified, {bad} failed verification");
            if ok == 0 {
                println!("No file verified: this family most likely uses per-file keys. Try salvage and carving instead.");
            }
        }
    }
    Ok(())
}

/// Make a recovered path safe to create on any OS.
fn safe_rel(path: &str) -> PathBuf {
    let mut p = PathBuf::new();
    for comp in path.split(['/', '\\']).filter(|c| !c.is_empty()) {
        let mut c: String = comp
            .chars()
            .map(|ch| {
                if "<>:\"|?*".contains(ch) || ch.is_control() {
                    '_'
                } else {
                    ch
                }
            })
            .collect();
        if c == "." || c == ".." {
            c = "_".into();
        }
        p.push(
            c.trim_end_matches(['.', ' ']).to_string()
                + if c.ends_with(['.', ' ']) { "_" } else { "" },
        );
    }
    p
}

fn undelete(
    source: &Path,
    out: Option<&Path>,
    filter: Option<&str>,
    all: bool,
    json: Option<&Path>,
) -> Result<()> {
    use rx_fs::undelete::{recover, scan_source, Options};
    let src = open(source).with_context(|| format!("opening {}", source.display()))?;
    let opts = Options {
        include_live: all,
        cancel: None,
    };
    let mut last = std::time::Instant::now();
    let result = scan_source(&src, &opts, &mut |phase, done, total| {
        if last.elapsed().as_millis() > 500 {
            last = std::time::Instant::now();
            eprint!("\r{phase}: {done}/{total}      ");
        }
    });
    eprintln!();
    if result.volumes.is_empty() {
        bail!("no supported filesystem found: NTFS, ReFS, FAT, exFAT, ext2/3/4, XFS, Btrfs, HFS+ or APFS (try `carve` for a signature scan)");
    }
    for v in &result.volumes {
        match &v.error {
            Some(e) => println!("volume @{}  {}  ERROR: {e}", v.offset, v.fs),
            None => println!(
                "volume @{}  {}  \"{}\"  {} entries",
                v.offset, v.fs, v.label, v.files
            ),
        }
    }
    let f = filter.map(|f| f.to_lowercase());
    let picked: Vec<&rx_fs::undelete::Entry> = result
        .entries
        .iter()
        .filter(|e| f.as_ref().is_none_or(|f| e.path.to_lowercase().contains(f)))
        .collect();
    for e in &picked {
        println!(
            "{:>4}  {:<9}  {:>10}  {}{}{}",
            e.id,
            format!("{:?}", e.chance).to_lowercase(),
            if e.is_dir {
                "<dir>".to_string()
            } else {
                human(e.size)
            },
            e.path,
            if e.deleted { "" } else { "  (live)" },
            e.note
                .as_ref()
                .map(|n| format!("  [{n}]"))
                .unwrap_or_default()
        );
    }
    println!("{} item(s)", picked.len());
    if let Some(j) = json {
        std::fs::write(j, serde_json::to_vec_pretty(&result)?)?;
    }
    let Some(out) = out else { return Ok(()) };
    guard_output(source, out)?;
    std::fs::create_dir_all(out)?;
    let mut report = Report::new();
    let multi = result.volumes.len() > 1;
    let (mut ok, mut failed, mut unsure) = (0usize, 0usize, 0usize);
    for e in picked.iter().filter(|e| !e.is_dir) {
        let mut rel = PathBuf::new();
        if multi {
            rel.push(format!("volume-{}", e.volume_offset));
        }
        rel.push(safe_rel(&e.path));
        if e.trust != rx_media::overlay::Trust::Good {
            rel = Path::new("not-certain").join(rel);
            unsure += 1;
        }
        let mut dest = out.join(&rel);
        if let Some(p) = dest.parent() {
            std::fs::create_dir_all(p)?;
        }
        let mut k = 1;
        while dest.exists() {
            dest = out.join(format!("{}.{k}", rel.display()));
            k += 1;
        }
        let mut w = std::io::BufWriter::new(std::fs::File::create(&dest)?);
        match recover(&src, e, &mut w) {
            Ok(_) => {
                drop(w);
                let (hashes, length) = hash_file(&dest)?;
                report.items.push(RecoveredItem {
                    output_path: dest.display().to_string(),
                    source: src.describe(),
                    source_offset: e.extents.first().map(|x| e.volume_offset + x.offset),
                    length,
                    hashes,
                    method: Method::Undeleted {
                        filesystem: e.fs.to_string(),
                        original_path: e.path.clone(),
                        intact_percent: e.intact_percent,
                    },
                    ai_assisted: false,
                });
                ok += 1;
            }
            Err(err) => {
                eprintln!("  failed {}: {err:#}", e.path);
                failed += 1;
            }
        }
    }
    report.write_json(&out.join("diskwitness-report.json"))?;
    outcome(format!("recovered {ok} file(s) to {}", out.display()));
    if unsure > 0 {
        outcome(format!(
            "CAUTION: {unsure} file(s) may not hold their old contents, because the drive was used after the shadow copy was deleted. They are in {}. Check each one",
            out.join("not-certain").display()
        ));
    }
    if failed > 0 {
        outcome(format!(
            "{failed} file(s) could not be read to the end and are not complete"
        ));
    }
    file_hash_note("recovery report", &out.join("diskwitness-report.json"))?;
    Ok(())
}

fn print_volume(v: &rx_repair::lost::Volume) {
    use rx_repair::lost::Status;
    let status = match v.status {
        Status::InTable => "in table",
        Status::Lost => "LOST",
        Status::Covered => "overwritten in table",
    };
    println!(
        "offset {:>14} (LBA {:>12}): {:<6} {:>10}  {status}  {}",
        v.offset,
        v.offset / 512,
        v.fs,
        human(v.len),
        v.label
    );
    if !v.note.is_empty() {
        println!("    {}", v.note);
    }
}

fn print_plan(p: &rx_repair::Plan) {
    println!(
        "[{}] {}  ({})",
        p.id,
        p.title,
        if p.severity == rx_repair::Severity::Critical {
            "critical"
        } else {
            "advisory"
        }
    );
    println!("    problem: {}", p.problem);
    println!("    fix:     {}", p.fix);
    for w in &p.writes {
        println!(
            "    write {} bytes at offset {} (LBA {}), {} byte(s) change: {}",
            w.len,
            w.offset,
            w.offset / 512,
            w.bytes_changed,
            w.what
        );
    }
}

/// Show a change to a disk's partitions and, with `yes`, carry it out.
fn change_partitions(
    disk: &Path,
    op: rx_repair::partition::Op,
    journal: &Path,
    yes: bool,
) -> Result<()> {
    let target = disk.to_string_lossy();
    let change = rx_repair::partition::preview(&target, &op)?;
    println!("{}", change.title);
    for s in &change.steps {
        println!("  - {s}");
    }
    for w in &change.warnings {
        println!("  ! {w}");
    }
    if !yes {
        bail!("nothing written. Add --yes to make this change.");
    }
    guard_output(disk, journal)?;
    let o = rx_repair::partition::apply(&target, &op, &change, journal, &mut move_progress())?;
    print_outcome("done", &o);
    Ok(())
}

fn print_outcome(what: &str, o: &rx_repair::change::Outcome) {
    println!("{what}  (undo journal: {})", o.journal.display());
    if o.restart {
        println!("The system still uses the old partition table. Reconnect the drive or restart the computer before using it.");
    }
}

fn print_journal(path: &Path) -> Result<()> {
    let j = rx_repair::change::Log::open(path)?;
    println!(
        "journal: {} on {} (state: {})",
        j.head.change.title,
        j.head.target,
        j.state()
    );
    Ok(())
}

/// Reports every fifth percent.
fn move_progress() -> impl FnMut(u64, u64) {
    let mut last = 0;
    move |done, total| {
        let p = (done as f64 / total.max(1) as f64 * 20.0) as u64 * 5;
        if p != last {
            last = p;
            eprintln!("  {p}%");
        }
    }
}

fn repair(rc: RepairCmd) -> Result<()> {
    match rc {
        RepairCmd::Check { source } => {
            let src = FileSource::open_raw(&source)?;
            let plans = rx_repair::diagnose(&src);
            if plans.is_empty() {
                println!("No repairable damage found in partition tables or boot sectors.");
            }
            for p in &plans {
                print_plan(p);
                println!();
            }
            if !plans.is_empty() {
                println!("Nothing has been written. To repair: diskwitness repair apply {} --id <id|all> --journal <folder on another drive> --yes", source.display());
            }
        }
        RepairCmd::Apply {
            source,
            id,
            journal,
            yes,
        } => {
            let path = source.to_string_lossy().to_string();
            let plans = rx_repair::diagnose(&FileSource::open_raw(&source)?);
            let picked: Vec<_> = plans.iter().filter(|p| id == "all" || p.id == id).collect();
            if picked.is_empty() {
                bail!("no repair with id '{id}' (run `diskwitness repair check` first)");
            }
            for p in &picked {
                print_plan(p);
            }
            if !yes {
                bail!("nothing written. Add --yes to apply the repair(s) above.");
            }
            guard_output(&source, &journal)?;
            for p in picked {
                let j = rx_repair::apply(&path, p, &journal)?;
                println!("repaired: {}  (undo journal: {})", p.title, j.display());
            }
        }
        RepairCmd::Partitions {
            source,
            at,
            journal,
            yes,
        } => {
            let src = FileSource::open_raw(&source)?;
            let offsets: Vec<u64> = if at.iter().any(|a| a == "all") {
                rx_repair::lost::find(&src, |_| {})
                    .iter()
                    .filter(|v| v.restorable && !v.conflict)
                    .map(|v| v.offset)
                    .collect()
            } else {
                at.iter()
                    .map(|a| {
                        a.parse()
                            .with_context(|| format!("'{a}' is not an offset in bytes"))
                    })
                    .collect::<Result<_>>()?
            };
            if offsets.is_empty() {
                bail!("no lost partition can be put back automatically (run `diskwitness find-partitions` to see why)");
            }
            let plan = rx_repair::lost::plan(&src, &offsets)?;
            drop(src);
            print_plan(&plan);
            if !yes {
                bail!("nothing written. Add --yes to put the partition(s) back.");
            }
            guard_output(&source, &journal)?;
            let j = rx_repair::apply(&source.to_string_lossy(), &plan, &journal)?;
            println!("done: {}  (undo journal: {})", plan.title, j.display());
        }
        RepairCmd::Undo {
            journal,
            target,
            yes,
        } if rx_repair::change::is_journal(&journal) => {
            print_journal(&journal)?;
            if !yes {
                bail!("nothing written. Add --yes to take this change back.");
            }
            let t = target.map(|t| t.to_string_lossy().to_string());
            let o = rx_repair::change::undo(&journal, t.as_deref(), &mut move_progress())?;
            print_outcome("undone", &o);
        }
        RepairCmd::Undo {
            journal,
            target,
            yes,
        } => {
            let j = rx_repair::load_journal(&journal)?;
            println!("journal: {} on {} (state: {})", j.title, j.target, j.state);
            if !yes {
                bail!("nothing written. Add --yes to restore the original sectors.");
            }
            let t = target.map(|t| t.to_string_lossy().to_string());
            let r = rx_repair::undo(&journal, t.as_deref())?;
            println!(
                "undone: {} range(s) restored, {} already original",
                r.restored, r.already_original
            );
        }
        RepairCmd::Convert {
            disk,
            to,
            journal,
            yes,
        } => {
            use rx_repair::partition::Op;
            let op = if to == "gpt" { Op::ToGpt } else { Op::ToMbr };
            change_partitions(&disk, op, &journal, yes)?;
        }
        RepairCmd::Resize {
            disk,
            partition,
            size,
            journal,
            yes,
        } => {
            use rx_repair::partition::{Op, Size};
            let size = match size.as_str() {
                "max" => Size::Max,
                "min" => Size::Min,
                n => Size::Bytes(rx_repair::partition::parse_size(n)?),
            };
            let op = Op::Resize {
                index: partition,
                size,
            };
            change_partitions(&disk, op, &journal, yes)?;
        }
        RepairCmd::Move {
            disk,
            partition,
            to,
            journal,
            yes,
        } => {
            let op = rx_repair::partition::Op::Move {
                index: partition,
                to: rx_repair::partition::parse_size(&to)?,
            };
            change_partitions(&disk, op, &journal, yes)?;
        }
        RepairCmd::Resume {
            journal,
            target,
            yes,
        } => {
            print_journal(&journal)?;
            if !yes {
                bail!("nothing written. Add --yes to finish this change.");
            }
            let t = target.map(|t| t.to_string_lossy().to_string());
            let o = rx_repair::change::resume(&journal, t.as_deref(), &mut move_progress())?;
            print_outcome("finished", &o);
        }
    }
    Ok(())
}
