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
- [ ] Carvers: TIFF/RAW, DOC/XLS/PPT/MSG (OLE2), PST/OST, RAR, MP3, VMDK/VHDX
- [x] SMART / NVMe health
- [ ] Surface scan
- [x] Tauri GUI: scan pages, hex view, reports
- [ ] cargo-fuzz targets for every parser; golden-image suite

## Phase 2 — repair and more filesystems (current)

- [x] Journaled repair engine with preview, verification and undo
- [x] GPT and protective MBR repair; NTFS, FAT32 and exFAT boot-sector repair
- [x] ext2/3/4 deleted files from the journal
- [ ] HFS+ deleted files from the journal and catalog slack (built, in testing)
- [x] APFS deleted files from superseded tree nodes
- [ ] Put a lost partition back into the table
- [ ] Flash fake-capacity test
- [ ] XFS, Btrfs, ReFS, ISO/UDF
- [ ] VMDK, VHD/VHDX, QCOW2, VDI, E01
- [ ] VSS parsing from images

## Phase 3 — partition manager, RAID, encryption, tape
Resize/move/convert; RAID 0/1/5/6/10 with parameter detection; BitLocker, LUKS, FileVault with user keys; LTO/DLT drives, LTFS, tar, MTF, NetBackup.

## Phase 4 — AI and network
Fragment classifier and reassembly, quality scoring, content search, local recovery assistant, remote agent.

## Open decisions
- [ ] Licence: GPL-3.0 (current) or Apache-2.0/MIT
- [ ] Final name after trademark check
- [ ] GUI stack: Tauri (recommended) or Slint
- [ ] Is "DKT" DLT, or another tape family?
- [ ] First tape backup products after LTFS, tar, MTF, NetBackup
