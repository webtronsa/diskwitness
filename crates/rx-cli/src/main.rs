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
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Show size, partition table and filesystems of a disk, device or image
    Info { source: PathBuf },
    /// Scan for lost partitions by looking for boot sectors
    FindPartitions {
        source: PathBuf,
        /// Step between probes in bytes (default 1 MiB)
        #[arg(long, default_value_t = 1 << 20)]
        step: u64,
    },
    /// Clone a disk or device to an image, skipping bad sectors (resumable)
    Image {
        source: PathBuf,
        dest: PathBuf,
        /// Progress map file (default: <dest>.map.json)
        #[arg(long)]
        map: Option<PathBuf>,
        #[arg(long, default_value_t = 1 << 20)]
        block_size: usize,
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
    },
    /// Recover deleted files with names and folders: NTFS, FAT, exFAT, ext2/3/4, HFS+, APFS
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
    /// Print SHA-256 and BLAKE3 of a file
    Hash { file: PathBuf },
    /// Ransomware triage and recovery
    #[command(subcommand)]
    Ransom(RansomCmd),
    /// Safe repair: preview, journal, verify and undo (the only command that writes to a disk)
    #[command(subcommand)]
    Repair(RepairCmd),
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
    /// Put back the original sectors recorded in a journal
    Undo {
        journal: PathBuf,
        /// Disk or image to undo on, if its path changed since the repair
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
    if let Err(e) = run(Cli::parse()) {
        eprintln!("error: {e:#}");
        std::process::exit(1);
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

fn run(cli: Cli) -> Result<()> {
    match cli.cmd {
        Cmd::Info { source } => {
            let src = FileSource::open(&source)
                .with_context(|| format!("opening {}", source.display()))?;
            println!("{}: {}", src.describe(), human(src.size()));
            let t = rx_partition::read_table(&src)?;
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
        Cmd::FindPartitions { source, step } => {
            let src = FileSource::open(&source)?;
            let found = rx_fs::bootsector::scan_volumes(&src, step, |_| {});
            if found.is_empty() {
                println!("no boot sectors found");
            }
            for f in found {
                println!(
                    "offset {:>14} (LBA {:>12}): {:?}  {}  {} sectors x {}  label/OEM '{}'",
                    f.offset,
                    f.offset / 512,
                    f.info.kind,
                    human(f.info.total_sectors * f.info.bytes_per_sector as u64),
                    f.info.total_sectors,
                    f.info.bytes_per_sector,
                    f.info.label_or_oem
                );
            }
        }
        Cmd::Image {
            source,
            dest,
            map,
            block_size,
        } => {
            guard_output(&source, &dest)?;
            let src = FileSource::open(&source)?;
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
        }
        Cmd::Carve {
            source,
            out_dir,
            align,
            types,
            dry_run,
        } => {
            guard_output(&source, &out_dir)?;
            let src = FileSource::open(&source)?;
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
            let mut report = Report::new();
            let size = src.size();
            let opts = rx_carve::ScanOptions {
                align,
                ..Default::default()
            };
            let n = std::cell::Cell::new(0usize);
            rx_carve::scan(
                &src,
                &carvers,
                &opts,
                |h| {
                    n.set(n.get() + 1);
                    if dry_run {
                        println!("{:>14}  {:>10}  {}", h.offset, human(h.len), h.format);
                        return;
                    }
                    let Ok(data) = src.read_vec(h.offset, h.len as usize) else {
                        return;
                    };
                    let name = format!("f{:012x}.{}", h.offset, h.ext);
                    let out = out_dir.join(&name);
                    if std::fs::write(&out, &data).is_ok() {
                        report.items.push(RecoveredItem {
                            output_path: name,
                            source: src.describe(),
                            source_offset: Some(h.offset),
                            length: h.len,
                            hashes: hash_bytes(&data),
                            method: Method::Carved {
                                signature: h.format.into(),
                                validated: true,
                            },
                            ai_assisted: false,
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
            if !dry_run {
                report.write_json(&out_dir.join("diskwitness-report.json"))?;
                println!(
                    "{} file(s) carved to {} (report: diskwitness-report.json)",
                    n.get(),
                    out_dir.display()
                );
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
                        println!("No shadow copies found. (Ransomware usually deletes them; Phase 2 will search disk images for VSS remnants.)");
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
    let src = FileSource::open(source).with_context(|| format!("opening {}", source.display()))?;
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
        bail!("no supported filesystem found: NTFS, FAT, exFAT, ext2/3/4, HFS+ or APFS (try `carve` for a signature scan)");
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
    let mut ok = 0usize;
    for e in picked.iter().filter(|e| !e.is_dir) {
        let mut rel = PathBuf::new();
        if multi {
            rel.push(format!("volume-{}", e.volume_offset));
        }
        rel.push(safe_rel(&e.path));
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
            Err(err) => eprintln!("  failed {}: {err:#}", e.path),
        }
    }
    report.write_json(&out.join("diskwitness-report.json"))?;
    println!("recovered {ok} file(s) to {}", out.display());
    Ok(())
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

fn repair(rc: RepairCmd) -> Result<()> {
    match rc {
        RepairCmd::Check { source } => {
            let src = FileSource::open(&source)?;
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
            let plans = rx_repair::diagnose(&FileSource::open(&source)?);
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
    }
    Ok(())
}
