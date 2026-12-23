# Ransomware recovery

## What is and isn't possible

| Situation | Recoverable? | DiskWitness route |
|---|---|---|
| Snapshots survived (malware lacked admin, crashed, or skipped a volume) | Yes, fully | `ransom shadows` |
| Original deleted, not yet overwritten | Often | `image`, then `carve` on the image |
| Intermittent / head-only encryption | Partly to mostly | `ransom salvage` |
| Static XOR key, or keystream reused across files | Yes, fully | `ransom keystream` |
| Family with a published decryptor or leaked keys | Yes | `ransom scan` names it; use the vendor tool |
| Modern family, per-file keys, no leak, no snapshots, originals overwritten | **No** | Restore from backup |

DiskWitness never claims to break AES, ChaCha20, RSA or ECC.

## First response

1. **Isolate.** Unplug the network and external drives. Do not wipe or reinstall.
2. **Don't reboot** if you might capture memory; a few families leave keys in RAM.
3. **Image the disk** (`diskwitness image`) to a *different* drive, then work on the image.
4. Run `diskwitness ransom scan` on the affected folders and follow its plan.
5. Report to your national CERT or police. They sometimes hold keys that aren't public yet.

## How detection works

- **Header check:** a `.docx` that doesn't start with `PK\x03\x04` has been altered, whatever its entropy.
- **Appended extension:** `report.docx.akira` → original type `docx`, marker `akira`.
- **Block statistics:** each 4 KiB block gets Shannon entropy and a χ² test against uniform bytes. Ciphertext is uniform; compressed data (JPEG, ZIP) is high-entropy but measurably lumpy, so the two can be told apart.
- **Sampling:** first 64 KiB, 48 blocks spread across the file, and the last block, which is enough to catch intermittent patterns quickly. `salvage` then maps every block.

## Signature database

`signatures/ransomware.json` lists families, their extensions and note names, and a pointer to known decryptors with a source link. Decryptor availability changes; the entry is a hint, not a promise. Always confirm at <https://www.nomoreransom.org> and <https://id-ransomware.malwarehunterteam.com>.

Add a family by pull request, with a public reference in `refs`.

## Planned (Phase 2–4)

- Shadow copies that were deleted, as with `vssadmin delete shadows`. (Shadow copies that still exist can already be read, from drives and images.)
- NTFS `$LogFile`/`$UsnJrnl` replay to locate deleted originals by name.
- Format-aware repair of partly encrypted Office, SQLite, VMDK/VHDX and PST files.
- Decryptor plugin trait for families with published, documented flaws.
- AI fragment classifier to reassemble deleted originals on fragmented disks.
