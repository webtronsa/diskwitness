# Roadmap

Phases are not tied to dates; each ships only when its gate passes (golden images on all three OSes, no new fuzzer crash in 24 h).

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
- [x] SMART / NVMe health
- [x] Surface scan
- [x] Tauri GUI: scan pages, hex view, reports
- [x] Fuzzing of every reader, on each change and weekly
- [ ] A 24-hour fuzz run; golden-image suite

## Phase 2 — repair and more filesystems (current)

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
- [ ] Shadow copies that were deleted
- [ ] macOS-compressed files

### Forensic tools
Modelled on what police and corporate examiners use (EnCase, FTK, X-Ways, Magnet AXIOM, Autopsy).

- [x] Read and verify E01 evidence images, including split sets
- [x] Case record with a tamper-evident log and printable report
- [x] Whole-disk keyword search, matched to live and deleted files
- [x] File activity timeline
- [x] Hash lists: flag known files, leave out known-good ones
- [x] Create E01 images
- [x] Photo details: camera, time and location (EXIF)
- [x] Windows activity: registry, event logs, USB history, recent files
- [x] Browser history and downloads
- [x] Search inside documents and archives
- [ ] Independent validation against public NIST test images

## Phase 3 — partition manager, RAID, encryption, tape

- [x] RAID 0, 1, 5, 6 and 10, with the settings worked out from the disks
- [x] BitLocker with the owner's password, recovery key or key file
- [x] LUKS 1 and 2 with the owner's passphrase or key file
- [x] Linux LVM volumes that lie in one piece on one disk
- [ ] FileVault
- [ ] Resize, move and convert partitions
- [ ] Tape: LTO/DLT drives, LTFS, tar, MTF, NetBackup

## Phase 4 — AI and network
Fragment classifier and reassembly, quality scoring, content search, remote agent.

### AI helper (brought forward)
Runs on the user's own computer; nothing about the drive leaves it. It only advises: it never writes to a drive, starts a repair or changes a result.

- [x] Explain scan results in plain language and suggest the next step
- [x] Sort and search recovered files by what they contain

## Open decisions
- [ ] Licence: GPL-3.0 (current) or Apache-2.0/MIT
- [ ] Final name after trademark check
- [ ] GUI stack: Tauri (recommended) or Slint
- [ ] Is "DKT" DLT, or another tape family?
- [ ] First tape backup products after LTFS, tar, MTF, NetBackup
