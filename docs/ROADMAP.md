# Roadmap

Phases are not tied to dates. A box is ticked only when the feature is built and its automated tests pass. Everything ticked is in version 0.7.0, unless it says *(in the next version)*.

The website shows the same state, in the feature lists of `site/index.html`: change both together. It groups small items, so its counts differ from the ones here.

## Phase 1 — working recovery tool

- [x] Read-only media layer (files, Windows `\\.\PhysicalDriveN`, Linux block devices)
- [x] Bad-sector-aware, resumable imaging
- [x] MBR / EBR / GPT parsing with backup GPT fallback
- [x] Lost-partition scan (NTFS, FAT, exFAT boot sectors)
- [x] Signature carving with structural length (first 11 format families)
- [x] Recycle Bin `$I` v1/v2 parsing and restore
- [x] Evidence reports (SHA-256 + BLAKE3, offsets, method)
- [x] Ransomware triage, shadow copies, partial salvage, keystream recovery
- [x] NTFS MFT walk, path rebuild, `$Bitmap` overwrite check
- [x] FAT12/16/32 deleted entries with LFN rebuild
- [x] exFAT deleted file sets
- [x] 15 more carvers: TIFF and camera RAW, DOC/XLS/PPT/MSG (OLE2), PST/OST, RAR, MP3, OGG, MKV, VMDK/VHDX/QCOW2 and others
- [x] 46 more carvers: FLAC, AAC, MPEG, AVCHD, FLV, MXF, JPEG 2000, JPEG XL, SVG, HTML, e-mail, Kindle, InDesign, DXF, STEP, Blender, fonts, TAR, GZ, XZ, ZSTD, CAB, KeePass and others *(in the next version)*
- [ ] AutoCAD DWG, OneNote files saved by Microsoft 365, binary STL
- [x] SMART / NVMe health
- [x] Surface scan
- [x] Tauri GUI: scan pages, hex view, reports
- [x] Fuzzing of the disk, image and file readers, on each pull request that changes them and weekly
- [ ] A 24-hour run of damaged data through the readers

## Phase 2 — repair and more filesystems

- [x] Journaled repair engine with preview, verification and undo
- [x] GPT and protective MBR repair; NTFS, FAT32 and exFAT boot-sector repair
- [x] ext2/3/4 deleted files from the journal
- [x] HFS+ deleted files from the journal and catalog slack
- [x] APFS deleted files from superseded tree nodes
- [x] Put lost partitions back into the table (GPT and MBR, with undo)
- [x] Flash fake-capacity test
- [x] XFS, Btrfs, ReFS 3, ISO/UDF
- [x] VMDK, VHD/VHDX, QCOW2, VDI
- [x] Shadow copies (VSS) from drives and images, without Windows
- [x] Shadow copies that were deleted, with how much is left of each. Files whose space may have been used since are kept apart as not certain; a copy whose own list was overwritten cannot be found
- [x] macOS-compressed files (APFS and HFS+)

### Forensic tools
Modelled on what police and corporate examiners use (EnCase, FTK, X-Ways, Magnet AXIOM, Autopsy).

- [x] Read and verify E01 evidence images, including split sets
- [x] Case record with a tamper-evident log and printable report
- [x] Whole-disk keyword search, matched to live and deleted files
- [x] File activity timeline
- [x] Hash lists: flag known files, leave out known-good ones
- [x] Create E01 images
- [x] Photo details: camera, time and location (EXIF)
- [x] Windows activity: registry, USB history, programs run, recent files
- [ ] Reading Windows event logs (a deep scan finds the files, but the app does not read what is in them)
- [x] Browser history and downloads
- [x] Search inside documents and archives
- [x] Results checked against public NIST test images: [the numbers](VALIDATION.md) (a test, not a certificate)

## Phase 3 — partition manager, RAID, encryption, tape (current)

- [x] RAID 0, 1, 5, 6 and 10, with the settings worked out from the disks
- [x] BitLocker with the owner's password, recovery key or key file
- [x] LUKS 1 and 2 with the owner's passphrase or key file
- [x] Linux LVM volumes that lie in one piece on one disk
- [ ] Linux app as .deb, .rpm and AppImage *(in the next version)*
- [x] FileVault, with the owner's password or recovery key. Not the built-in drive of a Mac with a T2 or Apple chip, which only that Mac can open
- [x] Resize, move and convert partitions, with a preview, an undo journal, and a way to finish after a power cut. Resizing moves the end of the partition; the volume inside is made bigger or smaller with its own system. Not for a drive you still want to recover files from
- [x] Backup tapes and tape images: tar, LTFS, NTBackup and Backup Exec (MTF). Tested on images and a simulated drive, not yet on a physical one
- [ ] NetBackup tapes

## Phase 4 — AI and network

- [x] Files in two pieces, up to 1 GiB apart: JPEG, PNG, ZIP and Office files are joined only where their own checks prove it right. In our test every PNG and ZIP-based file within reach was joined and 14 of 35 JPEG photos (40%), none of them wrongly
- [ ] Files in three or more pieces, progressive JPEG photos and videos in pieces
- [x] Condition of every file from a deep scan: complete, damaged or cannot tell, with the reason
- [ ] Work over a network (planned, not started)

### AI helper (brought forward)
Runs on the user's own computer; nothing about the drive leaves it. It only advises: it never writes to a drive, starts a repair or changes a result.

- [x] Explain scan results in plain language and suggest the next step
- [x] Sort and search recovered files by what they contain

## Extras — looking after your computer
Small tools beside data recovery. They are not part of the phases.

- [x] Start wizard: choose the drive, look at it without writing, choose the recovery
- [x] Duplicate file remover (Windows, Mac): compares full contents, moves extra copies to the Recycle Bin or Trash, always keeps one. Not for a drive you still want to recover files from
- [x] Startup items and services (Windows: programs, Startup folder, Store apps, tasks, services; Mac: login items, agents, daemons): switches off, never deletes
- [x] Drive to virtual machine: copies a drive or partition to a virtual disk for VMware, VirtualBox or Hyper-V, and attaches it to a virtual machine. The original is only read
- [x] Fix Windows boot: checks why Windows does not start, on this PC or a drive from another PC, and runs the right Windows command after confirmation, chosen with the AI helper if wanted
- [x] Printable sheet of Windows recovery commands

## Open decisions
- [ ] Licence: GPL-3.0 (current) or Apache-2.0/MIT
- [ ] Final name after trademark check
- [ ] Is "DKT" DLT, or another tape family?
- [ ] First tape backup products after LTFS, tar, MTF, NetBackup
