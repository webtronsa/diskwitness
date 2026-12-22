<p align="center"><img src="site/mark.svg" width="72" alt=""></p>
<h1 align="center">DiskWitness</h1>
<p align="center"><b>Free software for getting lost files back</b><br>
Deleted files, formatted and damaged drives, and Windows ransomware. Windows, macOS and Linux.</p>
<p align="center">
<a href="https://diskwitness.openresilience.co.za/#download"><b>Download</b></a> ·
<a href="https://diskwitness.openresilience.co.za/">Website</a> ·
<a href="docs/ROADMAP.md">Roadmap</a> ·
<a href="https://github.com/webtronsa/diskwitness/issues">Report a problem</a>
</p>

[![CI](https://github.com/webtronsa/diskwitness/actions/workflows/ci.yml/badge.svg)](https://github.com/webtronsa/diskwitness/actions/workflows/ci.yml)
[![License: GPL v3 or later](https://img.shields.io/badge/license-GPL--3.0--or--later-blue.svg)](LICENSE)

> **Lost a file? Stop using that drive now.** Even ejecting it can overwrite deleted data. Install DiskWitness on a *different* drive and save recovered files to a different drive.

> **Preview release.** Phase 1 (core recovery) is built and Phase 2 (repair and more filesystems) is in progress. This page describes the current source code; the download may be one version behind. For valuable data, image the disk first and keep a backup.

## What it does

- **Brings back deleted files** with their names, folders and dates.
- **Finds files by content** when the filesystem is gone, for example after a format.
- **Copies failing disks** around bad sectors, and can resume.
- **Checks drive health** and says plainly whether to copy the drive first.
- **Repairs partition tables and boot sectors.** You see each change first, and any repair can be undone.
- **Supports investigations** with the core tools examiners use: E01 evidence images, whole-disk keyword search, timelines, hash lists and a tamper-evident case log.
- **Helps after ransomware** by recovering what can be recovered without the attacker's key.

Recovery never writes to the source drive. Nothing leaves your computer.

## Deleted-file recovery by filesystem

Each one is tested automatically: a real volume is created, files are written and deleted, and the recovered files must match the originals byte for byte.

| Filesystem | Used on | Status | Good to know |
|---|---|---|---|
| NTFS | Windows | Works | |
| FAT12/16/32 | USB sticks, memory cards | Works | FAT erases the first letter of short names |
| exFAT | Large cards and USB drives | Works | |
| ext4, ext3 | Linux | Works | Recent deletions only: names and locations are rebuilt from the journal, which is reused over time |
| APFS | Mac | Works | Not FileVault-encrypted volumes or macOS-compressed files yet |
| HFS+ | Older Macs | Works | Not macOS-compressed files yet |

On SSDs, TRIM can erase deleted data within minutes on any filesystem. If a file is not listed, a deep scan (`carve`) may still find its contents.

## Install

Get the Windows installer or the Mac disk image from the **[download page](https://diskwitness.openresilience.co.za/#download)**, which also lists SHA-256 checksums. The builds are not code-signed yet, so Windows and macOS show a warning on first launch. On Linux, build from source (below).

## Command line

| Command | What it does |
|---|---|
| `diskwitness undelete <disk or image> --out <folder>` | Recover deleted files with names and folders |
| `diskwitness carve <disk or image> <folder>` | Find files by content: JPEG, PNG, GIF, BMP, ZIP/DOCX/XLSX/PPTX/ODF, PDF, SQLite, 7z, EXE/DLL, MP4/MOV/HEIC, WAV/AVI/WEBP |
| `diskwitness image <disk> <file>` | Copy a disk around bad sectors; resumable, with a coverage map |
| `diskwitness health` | SMART and reliability counters with a plain verdict |
| `diskwitness info <disk or image>` | Partitions and filesystems, using the backup GPT if needed |
| `diskwitness find-partitions <disk>` | Search for lost Windows, Linux and Mac partitions |
| `diskwitness repair partitions <disk> --at <offset>` | Put lost partitions back into the table, with undo |
| `diskwitness repair check`, `apply`, `undo` | Repair GPT and NTFS/FAT32/exFAT boot sectors from their own backups. The only command that writes to a disk |
| `diskwitness search <disk or image> <words…>` | Find text in every sector, including deleted files and unused space |
| `diskwitness timeline <disk or image> <file.csv>` | When files were created and changed, live and deleted |
| `diskwitness hash-check <source> --flag <list>` | Flag files on a hash list; `--ignore` leaves out known-good ones |
| `diskwitness verify <image.E01>` | Check an evidence image against its stored hashes |
| `diskwitness case new`, `note`, `check`, `report` | Case record. Add `--case <folder>` to any command to log it |
| `diskwitness recycle-bin <folder>` | List and restore Windows Recycle Bin items with original names |
| `diskwitness ransom …` | Ransomware triage and recovery (below) |
| `diskwitness hash <file>` | SHA-256 and BLAKE3 |

Whole drives are `\\.\PhysicalDrive0` or `\\.\C:` on Windows (from an administrator prompt) and `/dev/sdX` on Linux. Run any command with `--help` for its options.

## Forensic use

- **E01 images** (EnCase, FTK Imager, `ewfacquire`), including split sets, open anywhere a disk image does. Repair refuses to write to them. Tested against images made by libewf.
- **Case log:** each entry is chained to the one before it, so edits, removals and reordering are detected. Someone who can rewrite the whole file could rebuild the chain, so record the *seal* (the last hash) somewhere else.
- **Keyword search** matches plain text and UTF-16. It does not look inside compressed files such as `.docx` and most PDFs.
- **Not included yet:** writing E01, Windows registry and browser history, photo location data, phones, and memory analysis.

DiskWitness has not been independently validated or certified for court use. Use a hardware write blocker on original evidence, and confirm important findings with a second tool.

## Ransomware recovery (Windows)

Strong ransomware (AES/ChaCha20 keys wrapped with RSA/ECC) **cannot be decrypted without the attacker's key**. No honest tool claims otherwise. DiskWitness goes after everything that *is* recoverable:

| Command | Recovers |
|---|---|
| `diskwitness ransom scan <folder>` | Finds encrypted and partly encrypted files (header check + entropy + χ² test), ransom notes and appended extensions; identifies the family; prints a step-by-step recovery plan |
| `diskwitness ransom shadows` | Lists surviving Volume Shadow Copies; `--copy <ID> <path> <dest>` restores from one |
| `diskwitness carve <disk image> <out>` | Deleted originals: many families write a new encrypted file and delete the original |
| `diskwitness ransom salvage <file/folder> <out>` | Intermittent/partial encryption (LockBit, BlackCat, Play, Black Basta…): writes intact regions and carves whole files out of VM disks, archives and databases |
| `diskwitness ransom keystream --original a --encrypted a.locked --apply <dir> --out <dir>` | Weak crypto: static XOR keys or keystream reuse; recovers the key from one known pair, decrypts the rest, verifies each output structurally |

Family hints live in [`signatures/ransomware.json`](signatures/ransomware.json) and point to free decryptors (No More Ransom, Emsisoft, Bitdefender, Avast, KISA…). Details and limits: [docs/RANSOMWARE.md](docs/RANSOMWARE.md).

## Build from source

You need stable [Rust](https://rustup.rs), plus the MSVC build tools on Windows.

```
cargo build --release -p diskwitness
cargo test --workspace
```

The desktop app is in `crates/rx-gui`. With the [Tauri CLI](https://tauri.app) installed, run `cargo tauri build` from that folder.

## How it is built

1. **Recovery is read-only; repair is reversible.** Repair saves the original sectors, writes, verifies, and can undo.
2. **Copy first.** Failing drives should be read once.
3. **Exact, not guessed.** Files come from filesystem records and checked structures, and damaged results are labelled.
4. **Evidence kept.** Recovered files are reported with source offset, SHA-256, BLAKE3 and method.

```
crates/
  rx-media      read-only disk access, E01 images, imaging, drive health
  rx-partition  MBR, EBR, GPT
  rx-fs         deleted-file recovery, Recycle Bin, boot sectors
  rx-carve      finding files by content
  rx-repair     previewed, undoable repair (the only code that writes to a disk)
  rx-forensic   case log, timeline, keyword search, hash lists
  rx-ransom     ransomware triage, shadow copies, salvage
  rx-evidence   hashes and reports
  rx-cli        the diskwitness command
  rx-gui        the desktop app (Tauri)
signatures/     ransomware family data
tests/          recovery and repair tests on real volumes
site/           the website
```

## Contributing

Bug reports from real drives are especially useful, but please don't post private data. See [CONTRIBUTING.md](CONTRIBUTING.md); commits need a sign-off (`git commit -s`). Report security problems as described in [SECURITY.md](SECURITY.md).

## Licence

Free software under the [GNU GPL, version 3 or later](LICENSE). "DiskWitness" is a working title until a trademark check is done.
