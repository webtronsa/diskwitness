<p align="center"><img src="site/mark.svg" width="72" alt=""></p>
<h1 align="center">DiskWitness</h1>
<p align="center"><b>Free software that gets lost files back</b><br>
Deleted files, formatted and damaged drives, RAID, locked drives and ransomware.<br>For Windows and Mac, and on Linux from source.</p>
<p align="center">
<a href="https://diskwitness.openresilience.co.za/#download"><b>Download for Windows or Mac</b></a> ·
<a href="https://diskwitness.openresilience.co.za/">Website</a> ·
<a href="docs/ROADMAP.md">Roadmap</a> ·
<a href="https://github.com/webtronsa/diskwitness/issues">Report a problem</a>
</p>

> [!WARNING]
> **Lost a file? Stop using that drive now.** Anything new written to it can overwrite deleted files. Install DiskWitness on a *different* drive, and save recovered files to a different drive.

[![CI](https://github.com/webtronsa/diskwitness/actions/workflows/ci.yml/badge.svg)](https://github.com/webtronsa/diskwitness/actions/workflows/ci.yml)
[![License: GPL v3 or later](https://img.shields.io/badge/license-GPL--3.0--or--later-blue.svg)](LICENSE)

Recovery never writes to the source drive, and nothing about your drive or files leaves your computer.

**This is a preview (version 0.7.0).** It is tested automatically on disk images, but not yet widely on real drives. If the data is valuable, copy the drive first and work on the copy. A drive that clicks, was dropped or got wet belongs in a recovery lab: running software on it can destroy what is left.

**On this page:** [Get your files back](#get-your-files-back) · [What it does](#what-it-does) · [Filesystems](#filesystems) · [Limits](#limits) · [Commands](#commands) · [Ransomware](#ransomware) · [Forensic use](#forensic-use) · [Build](#build-from-source)

## Get your files back

1. [Download DiskWitness](https://diskwitness.openresilience.co.za/#download) and install it on another drive. The builds are not code-signed yet, so Windows and macOS show a warning the first time. The download page explains the warning and [how to check that a file is genuine](https://diskwitness.openresilience.co.za/#check-download).
2. If the drive is failing, copy it first and scan the copy.
3. Open the app. It asks which drive to look at, checks it without writing to it, and suggests a way to recover.
4. Scan for deleted files. If yours is not listed, run a deep scan: it finds files by their contents, usually without their names.
5. Save what you find to a different drive.

## What it does

**Get files back**
- Recovers deleted files with their names, folders and dates.
- Finds files by content when the filesystem is gone, for example after a format: 72 file families, from photos, video and music to Office files, e-mail, books, drawings, password databases and virtual machine disks. Each is marked complete, damaged or cannot tell, with the reason.
- Can join JPEG, PNG, ZIP and Office files that lie in two pieces, where the file itself proves the join is right. In our tests that worked for all PNG and ZIP-based files within reach and 40% of JPEG photos, with no wrong joins.
- Reads Windows shadow copies from any drive or image, and shows the drive as it was on that day. It also looks for shadow copies that were deleted.
- After [ransomware](#ransomware), recovers what does not need the attacker's key.

**Damaged and failing drives**
- Copies failing drives around bad sectors, and can resume.
- Checks drive health, and scans the surface for bad and slow areas.
- Repairs partition tables and boot sectors, and puts lost partitions back. You see each change first and can undo it.
- Resizes, moves and converts partitions (Windows and Linux). **Not for a drive you still want to recover files from:** moving a partition overwrites deleted files for good.
- Finds out why Windows does not start, and runs Windows' own repair commands after you confirm.
- Tests USB sticks and cards for fake capacity, then puts their contents back.

**Harder cases**
- Rebuilds RAID 0, 1, 5, 6 and 10 from their disks, and works out the settings.
- Opens BitLocker, LUKS and FileVault drives with your own key. It never guesses passwords.
- Reads backup tapes and tape images: tar, LTFS, NTBackup and Backup Exec. Tested on images and a simulated drive, not yet on a physical one.
- Copies a drive to a virtual disk for VMware, VirtualBox or Hyper-V, and attaches it to a virtual machine.
- Opens VMDK, VHD, VHDX, QCOW2 and VDI virtual disks, with snapshots.
- Supports investigations: E01 images, word search, timelines, browser and Windows activity, hash lists.

**Looking after your computer**
- Finds duplicate files by their full contents and moves the extra copies to the Recycle Bin or Trash. Never use it on a drive you still want to recover files from.
- Shows what starts by itself on Windows or Mac, and switches it off without deleting it.

An optional **AI helper** explains results in plain language and sorts recovered documents. It is a 3.4 GB download, runs on your own computer, only advises and never touches a drive. It does not run on Intel Macs.

## Filesystems

Deleted-file recovery is tested on real volumes: files are written and deleted, and the recovered files must match the originals byte for byte.

| Filesystem | Used on | Good to know |
|---|---|---|
| NTFS | Windows | |
| FAT12/16/32 | USB sticks, memory cards | FAT erases the first letter of short names |
| exFAT | Large cards and USB drives | |
| ext4, ext3 | Linux | Recent deletions only: names and locations are rebuilt from the journal, which is reused over time |
| APFS | Mac | FileVault with your password or recovery key. The built-in drive of a Mac with a T2 or Apple chip opens only on that Mac |
| HFS+ | Older Macs | |
| XFS | Linux servers, NAS | Recent deletions only |
| Btrfs | Linux, NAS | From older copies of its records. Not volumes spread over several disks |
| ReFS | Windows Server | Version 3 (Server 2016 and later). Deleted files are found in old records and in the log Windows keeps, which only goes back so far |
| ISO 9660, UDF | CD, DVD, Blu-ray | Files from earlier sessions of the disc. Windows wipes most names of files deleted from UDF, so those come back with their contents but often without a name |

Volumes inside Linux LVM are found too, when they lie in one piece on one disk.

## Limits

- **Overwritten data is gone.** No software can bring it back.
- **SSDs:** TRIM can erase deleted data within minutes, on any filesystem.
- **Deleted shadow copies** come back less completely the more the drive was used since. After heavy use there may be nothing left. Files that may have been overwritten are saved in a separate folder, for you to check.
- **Files in three or more pieces**, progressive JPEG photos and videos in pieces are not joined.
- **Good ratings can be wrong.** On public NIST test images, 37 deleted files were rated good but had wrong contents. [All results](docs/VALIDATION.md).
- **New in 0.7.0** and not yet tried on physical drives: changing partitions, FileVault, tapes, deleted shadow copies and joining files.
- **Not supported:** recovery over a network, NetBackup tapes, phones and memory analysis.
- **Drive health** on macOS and Linux needs smartmontools (`smartctl`).

What is being built now, and what has passed its tests, is in the [roadmap](docs/ROADMAP.md).

## Commands

Everything below is typed after `diskwitness`, which you [build from source](#build-from-source). Add `--help` for options. `<disk>` is a whole drive, a volume or an image file: `\\.\PhysicalDrive0` or `\\.\C:` on Windows (from an administrator prompt), `/dev/sdX` on Linux.

Reading commands never write to the source. `repair` and `capacity` write to a disk only after you confirm it with an option, and save the original contents first. `boot`, `startup`, `duplicates --remove` and `vm attach` also make changes, and only when you ask for them.

<details>
<summary><b>Show all commands</b></summary>

**Recover**

| Command | What it does |
|---|---|
| `undelete <disk> --out <folder>` | Recover deleted files with names and folders |
| `carve <disk> <folder>` | Find files by content. Add `--pieces` to join files that lie in two pieces |
| `image <disk> <file>` | Copy a disk around bad sectors. Resumable, with a coverage map. A name ending in `.E01` makes an evidence image |
| `snapshots <disk>` | List Windows shadow copies, also deleted ones. Add `--snapshot <number>` to any command to read the drive as it was |
| `bitlocker <disk>` | Show BitLocker, LUKS and FileVault volumes. Add `--unlock <key file>` to any command to read them |
| `raid find`, `raid build` | Find how disks fit together and open them as one |
| `tape list`, `extract`, `image` | Read backup tapes and images of them |
| `recycle-bin <folder>` | List and restore Windows Recycle Bin items with their original names |
| `ransom scan <folder>` | Find encrypted files and ransom notes, name the family and print a recovery plan |
| `ransom shadows` | List or copy from the shadow copies left on this Windows PC |
| `ransom salvage <file or folder> <out>` | Save the intact parts of partly encrypted files |
| `ransom keystream` | Weak encryption only: work out the key from one file you have in both forms, and decrypt the rest |

**Check and repair**

| Command | What it does |
|---|---|
| `info <disk>` | Partitions and filesystems, using the backup GPT if needed |
| `health` | SMART and reliability counters with a plain verdict |
| `surface <disk>` | Read the whole drive and show bad and slow areas |
| `find-partitions <disk>` | Search for lost Windows, Linux and Mac partitions |
| `repair check`, `apply`, `undo` | Repair GPT and NTFS, FAT32 and exFAT boot sectors from their own backups |
| `repair partitions <disk> --at <offset>` | Put lost partitions back into the table |
| `repair resize`, `move`, `convert` | Change partitions, with a preview and an undo journal. Resizing moves the end of the partition; the volume inside is resized with its own system |
| `boot` | Find out why Windows does not start, and repair it |
| `startup` | Show and switch off what starts by itself |
| `duplicates <folders…>` | Find files stored more than once |
| `to-vm <disk>` | Copy a drive to a virtual disk |
| `vm list`, `attach` | Show virtual machines and attach a disk to one |
| `capacity <disk>` | Test a stick or card for fake capacity |

**Investigate**

| Command | What it does |
|---|---|
| `search <disk> <words…>` | Find text in every sector, including deleted files and unused space |
| `timeline <disk> <file.csv>` | When files were created and changed, live and deleted |
| `activity <disk or folder>` | Web history, downloads, USB drives, programs, opened files and photo details |
| `hash-check <disk or folder> --flag <list>` | Flag files on a hash list. `--ignore` leaves out known-good ones |
| `verify <image.E01>` | Check an evidence image against its stored hashes |
| `case new`, `note`, `check`, `report` | Case record. Add `--case <folder>` to any command to log it |
| `hash <file>` | SHA-256 and BLAKE3 |
| `ai setup`, `ask`, `sort` | The AI helper |

</details>

## Ransomware

Strong ransomware (AES or ChaCha20 keys wrapped with RSA or ECC) **cannot be decrypted without the attacker's key**. No honest tool claims otherwise. DiskWitness goes after what is still there: surviving shadow copies, deleted originals (many families write a new encrypted file and delete the old one), the intact parts of partly encrypted files, and files locked with weak encryption.

Start with `ransom scan`. First steps, how detection works and what cannot be done: [docs/RANSOMWARE.md](docs/RANSOMWARE.md). Family hints are in [signatures/ransomware.json](signatures/ransomware.json) and point to free decryptors.

## Forensic use

- **E01 images:** makes them with case details, split files, hashes and a list of unreadable sectors, and opens them anywhere a disk image is accepted. Repair refuses to write to them. Tested against libewf, an independent tool.
- **Case log:** each entry is chained to the one before it, so edits, removals and reordering are detected. Someone who can rewrite the whole file could rebuild the chain, so record the *seal* (the last hash) somewhere else.
- **Word search** matches plain text and UTF-16, and looks inside Office files, PDFs and ZIP archives. It does not read text in scanned pictures.
- **Recovered files** are listed with source offset, method, SHA-256 and BLAKE3.

DiskWitness has not been independently validated or certified for court use. Use a hardware write blocker on original evidence, and confirm important findings with a second tool.

## Build from source

You need stable [Rust](https://rustup.rs), plus the MSVC build tools on Windows. On Linux the app also needs the GUI libraries listed in [linux-app.yml](.github/workflows/linux-app.yml).

```
cargo build --release -p diskwitness
cargo test --workspace
```

The first line builds the command only. The desktop app is in `crates/rx-gui`: with the [Tauri CLI](https://tauri.app) installed, run `cargo tauri build` from that folder.

### Linux packages

From the next version there are ready-made packages for 64-bit Intel and AMD computers: a `.deb` (Debian, Ubuntu, Mint), an `.rpm` (Fedora) and an AppImage. To read drives, choose **Restart as administrator**: the system asks for your password, and the app then keeps running as you, with only the extra right to read drives, so recovered files belong to you. That needs `pkexec` and `setpriv`, which most desktops have. Startup items and Windows boot repair are not in the Linux app.

How the code is laid out, and the rules it follows: [docs/SOURCE.md](docs/SOURCE.md).

## Contributing

Bug reports from real drives are especially useful, but please don't post private data. See [CONTRIBUTING.md](CONTRIBUTING.md); commits need a sign-off (`git commit -s`). Report security problems as described in [SECURITY.md](SECURITY.md).

## Licence

Free software under the [GNU GPL, version 3 or later](LICENSE), without a warranty. "DiskWitness" is a working title until a trademark check is done.
