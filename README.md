# DiskWitness

**Free software data recovery suite** for disks, partitions, filesystems, virtual disks, RAID and tape, with first-class **ransomware recovery** for Windows. Licensed GPL-3.0-or-later.

> Status: **Phase 1, early development.** The Rust core and CLI are in place; the Tauri GUI, NTFS/FAT/exFAT deleted-file engines and SMART health come next. See [docs/ROADMAP.md](docs/ROADMAP.md).
>
> "DiskWitness" is a working title pending a trademark check.

## Principles

1. **Recovery is read-only; repair is reversible.** Sources are opened read-only. Repair (Phase 2) uses one journaled write path with an undo file and serial-number confirmation.
2. **Image first.** Failing drives and worn tapes are read once.
3. **Deterministic core, AI on top.** Parsers and carvers are exact; AI only ranks and explains, and is always labelled.
4. **Evidence-grade output.** Every recovered file carries its source offset, SHA-256 + BLAKE3 and recovery method.
5. **Offline and private.** Nothing leaves the machine unless you opt in.
6. **Plugin-first.** Filesystems, carvers, tape formats, ransomware signatures and AI models are plugins.

## What works today

| Command | What it does |
|---|---|
| `diskwitness info <disk/image>` | Size, MBR/EBR/GPT partitions (with backup-GPT fallback), filesystem per partition |
| `diskwitness find-partitions <disk>` | Lost-partition scan for NTFS, FAT12/16/32 and exFAT boot sectors |
| `diskwitness image <disk> <file>` | Bad-sector-aware, resumable imaging with a JSON coverage map |
| `diskwitness carve <src> <out>` | Signature carving with structural length detection: JPEG, PNG, GIF, BMP, ZIP/DOCX/XLSX/PPTX/ODF, PDF, SQLite, 7z, EXE/DLL, MP4/MOV/HEIC, WAV/AVI/WEBP |
| `diskwitness recycle-bin <dir>` | Parse `$I` records (Vista–8 v1, Win10+ v2), restore with original names |
| `diskwitness hash <file>` | SHA-256 + BLAKE3 |
| `diskwitness ransom …` | Ransomware triage and recovery, below |

On Windows, raw devices are `\\.\PhysicalDrive0` or `\\.\C:` and need an elevated prompt. On Linux, `/dev/sdX`.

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

## Build

```
cargo build --release
cargo test --workspace
```

Requires Rust stable. On Windows you need the MSVC build tools.

## Layout

```
crates/
  rx-media      read-only block sources, imaging
  rx-partition  MBR, EBR, GPT
  rx-fs         Recycle Bin, boot sectors (NTFS/FAT/exFAT engines next)
  rx-carve      carver plugin trait + built-in formats
  rx-ransom     ransomware triage, shadow copies, salvage, keystream recovery
  rx-evidence   hashing and reports
  rx-cli        the diskwitness binary
signatures/     community-maintained data files
```

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). Commits need a DCO sign-off (`git commit -s`). Security issues: [SECURITY.md](SECURITY.md).
