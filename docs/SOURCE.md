# Where things are in the source

```
crates/
  rx-media      read-only disk access, E01 and virtual disks, RAID, imaging, drive health
  rx-partition  MBR, EBR, GPT, Linux LVM
  rx-fs         deleted-file recovery, shadow copies, Recycle Bin, boot sectors
  rx-crypt      BitLocker and LUKS, with the owner's key
  rx-carve      finding files by content
  rx-repair     repair with preview and undo, capacity test (the only code that writes to a disk)
  rx-forensic   case log, timeline, activity, word search, hash lists
  rx-ransom     ransomware triage, shadow copies, salvage
  rx-evidence   hashes and reports
  rx-ai         the AI helper, on your own computer
  rx-cli        the diskwitness command
  rx-gui        the desktop app (Tauri)
signatures/     ransomware family data
tests/          recovery and repair tests on real volumes
fuzz/           damaged input for the readers
site/           the website
```

Four rules shape the code:

1. **Recovery is read-only; repair can be undone.** Repair saves the original sectors, writes, reads back and checks.
2. **Copy first.** Failing drives should be read once.
3. **Exact, not guessed.** Files come from filesystem records and checked structures, and damaged results are labelled.
4. **Evidence kept.** Every recovered file is reported with its source offset, SHA-256, BLAKE3 and method.
