//! Boot-sector repairs. NTFS, FAT32 and exFAT each keep a backup of their
//! boot sector (NTFS: last sector of the volume; FAT32: sector 6; exFAT: a
//! whole backup boot region at sector 12). When the main copy is damaged the
//! volume shows as RAW / "needs formatting"; restoring the backup brings it
//! back with every file intact.
//!
//! A backup is only used when the structures it points to are still there
//! (MFT records, the FAT), so an old backup left on a partition that has
//! since been reformatted is never restored.

use crate::{le16, le32, Plan, Severity, Write};
use rx_fs::bootsector::{identify, BootInfo, FsKind};
use rx_media::{BlockSource, SECTOR};

const LINUX_GUIDS: [&str; 3] = [
    "0FC63DAF-8483-4772-8E79-3D69D8477DE4", // Linux filesystem
    "0657FD6D-A4AB-43C4-84E5-0933C84B4F4F", // Linux swap
    "E6D6D379-F507-44C2-A23C-238F2A3DF928", // LVM
];

fn read(src: &dyn BlockSource, off: u64, len: usize) -> Option<Vec<u8>> {
    src.read_vec(off, len).ok().filter(|b| b.len() == len)
}

/// Do the structures this boot sector describes still exist at `off`?
pub(crate) fn structures_ok(src: &dyn BlockSource, off: u64, b: &[u8], info: &BootInfo) -> bool {
    let bps = info.bytes_per_sector as u64;
    match info.kind {
        FsKind::Ntfs => {
            let mft = info
                .key_cluster
                .checked_mul(info.sectors_per_cluster as u64 * bps)
                .and_then(|m| m.checked_add(off));
            mft.and_then(|m| read(src, m, 4))
                .is_some_and(|r| r == b"FILE")
        }
        FsKind::Fat12 | FsKind::Fat16 | FsKind::Fat32 => {
            let fat = off + le16(b, 14) as u64 * bps;
            read(src, fat, 4).is_some_and(|r| r[0] == b[21] && r[1] == 0xFF && r[2] == 0xFF)
        }
        FsKind::ExFat => {
            let fat = off + le32(b, 80) as u64 * bps;
            read(src, fat, 4).is_some_and(|r| r[0] == 0xF8 && r[1..4] == [0xFF, 0xFF, 0xFF])
        }
    }
}

/// exFAT boot checksum over sectors 0–10, skipping VolumeFlags and
/// PercentInUse, which change while mounted.
pub(crate) fn exfat_checksum(region: &[u8], bps: usize) -> u32 {
    region[..bps * 11]
        .iter()
        .enumerate()
        .filter(|(i, _)| !matches!(i, 106 | 107 | 112))
        .fold(0u32, |c, (_, &b)| c.rotate_right(1).wrapping_add(b as u32))
}

pub(crate) fn exfat_region_ok(region: &[u8], bps: usize) -> bool {
    if region.len() < bps * 12 {
        return false;
    }
    let c = exfat_checksum(region, bps).to_le_bytes();
    region[bps * 11..bps * 12]
        .as_chunks::<4>()
        .0
        .iter()
        .all(|x| *x == c)
}

fn volume_plan(src: &dyn BlockSource, off: u64, len: u64, label: &str) -> Option<Plan> {
    let primary = read(src, off, 512)?;
    let pinfo = identify(&primary);
    let fmt_size = |n: u64| format!("{:.1} GB", n as f64 / 1e9);

    // ---- exFAT: primary may identify but fail its checksum.
    for bps in [512usize, 4096] {
        let Some(backup) = read(src, off + 12 * bps as u64, 12 * bps) else {
            continue;
        };
        let Some(binfo) = identify(&backup)
            .filter(|i| i.kind == FsKind::ExFat && i.bytes_per_sector as usize == bps)
        else {
            continue;
        };
        if !exfat_region_ok(&backup, bps) || binfo.total_sectors * bps as u64 > len {
            continue;
        }
        let main = read(src, off, 12 * bps)?;
        let main_ok =
            pinfo.as_ref().is_some_and(|i| i.kind == FsKind::ExFat) && exfat_region_ok(&main, bps);
        if main_ok || !structures_ok(src, off, &backup, &binfo) {
            return None;
        }
        return Some(Plan {
            id: format!("boot-exfat@{off}"),
            title: format!("Restore the exFAT boot region of {label}"),
            problem: format!("The exFAT boot region of {label} ({}) is damaged, so the volume shows as RAW or asks to be formatted.", fmt_size(len)),
            fix: "Copy exFAT's own backup boot region (sectors 12–23 of the volume) over the damaged one. Files are not touched.".into(),
            severity: Severity::Critical,
            writes: vec![Write::new(off, format!("exFAT boot region of {label} (sectors 0–11)"), main, backup)],
        });
    }

    if pinfo.is_some() {
        return None; // NTFS/FAT primary is readable: nothing to repair.
    }

    // ---- NTFS: backup in the volume's last sector.
    for bps in [512u64, 4096] {
        if len < bps * 16 {
            continue;
        }
        let Some(backup) = read(src, off + len - bps, bps as usize) else {
            continue;
        };
        let Some(info) = identify(&backup)
            .filter(|i| i.kind == FsKind::Ntfs && i.bytes_per_sector as u64 == bps)
        else {
            continue;
        };
        if info.total_sectors * bps > len
            || info.total_sectors * bps < len / 2
            || !structures_ok(src, off, &backup, &info)
        {
            continue;
        }
        let old = read(src, off, bps as usize)?;
        return Some(Plan {
            id: format!("boot-ntfs@{off}"),
            title: format!("Restore the NTFS boot sector of {label}"),
            problem: format!("The NTFS boot sector of {label} ({}) is damaged, so Windows shows it as RAW and offers to format it. Do not format it.", fmt_size(len)),
            fix: "Copy NTFS's own backup boot sector (the last sector of the volume) over the damaged one. The MFT and files are not touched.".into(),
            severity: Severity::Critical,
            writes: vec![Write::new(off, format!("NTFS boot sector of {label}"), old, backup)],
        });
    }

    // ---- FAT32: backup boot sector at sector 6 (+ FSInfo at 7, code at 8).
    for bps in [512u64, 4096] {
        let Some(backup) = read(src, off + 6 * bps, 3 * bps as usize) else {
            continue;
        };
        let Some(info) = identify(&backup)
            .filter(|i| i.kind == FsKind::Fat32 && i.bytes_per_sector as u64 == bps)
        else {
            continue;
        };
        if le16(&backup, 50) != 6
            || info.total_sectors * bps > len
            || !structures_ok(src, off, &backup, &info)
        {
            continue;
        }
        let fsinfo_ok = backup[bps as usize..bps as usize + 4] == *b"RRaA";
        let n = if fsinfo_ok {
            3 * bps as usize
        } else {
            bps as usize
        };
        let old = read(src, off, n)?;
        return Some(Plan {
            id: format!("boot-fat32@{off}"),
            title: format!("Restore the FAT32 boot sector of {label}"),
            problem: format!("The FAT32 boot sector of {label} ({}) is damaged, so the card or drive asks to be formatted. Do not format it.", fmt_size(len)),
            fix: "Copy FAT32's own backup boot sector (sector 6 of the volume) over the damaged one. Files are not touched.".into(),
            severity: Severity::Critical,
            writes: vec![Write::new(off, format!("FAT32 boot sector of {label}"), old, backup[..n].to_vec())],
        });
    }
    None
}

pub fn diagnose(src: &dyn BlockSource) -> Vec<Plan> {
    let table = rx_partition::read_table(src).unwrap_or_default();
    let mut vols: Vec<(u64, u64, String)> = table
        .partitions
        .iter()
        .filter(|p| {
            !LINUX_GUIDS.contains(&p.type_id.as_str())
                && !matches!(p.type_id.as_str(), "0x82" | "0x83" | "0x8E")
        })
        .filter(|p| p.offset() + p.len() <= src.size())
        .map(|p| {
            let name = if p.name.is_empty() {
                format!("partition {}", p.index)
            } else {
                format!("partition {} “{}”", p.index, p.name)
            };
            (p.offset(), p.len(), name)
        })
        .collect();
    if vols.is_empty() {
        // A bare volume (memory card without a partition table, or \\.\E:).
        vols.push((0, src.size() / SECTOR * SECTOR, "this volume".into()));
    }
    vols.iter()
        .filter_map(|(o, l, n)| volume_plan(src, *o, *l, n))
        .collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use rx_media::MemSource;

    /// Minimal FAT32 volume: boot sector + backup + FAT.
    pub fn fat32(sectors: u64) -> Vec<u8> {
        let mut v = vec![0u8; (sectors * 512) as usize];
        let b = &mut v[0..512];
        b[0..3].copy_from_slice(&[0xEB, 0x58, 0x90]);
        b[3..11].copy_from_slice(b"MSWIN4.1");
        b[11..13].copy_from_slice(&512u16.to_le_bytes());
        b[13] = 1;
        b[14..16].copy_from_slice(&32u16.to_le_bytes());
        b[16] = 2;
        b[21] = 0xF8;
        b[32..36].copy_from_slice(&(sectors as u32).to_le_bytes());
        b[36..40].copy_from_slice(&600u32.to_le_bytes());
        b[44..48].copy_from_slice(&2u32.to_le_bytes());
        b[48..50].copy_from_slice(&1u16.to_le_bytes());
        b[50..52].copy_from_slice(&6u16.to_le_bytes());
        b[66] = 0x29;
        b[71..82].copy_from_slice(b"CARD       ");
        b[82..90].copy_from_slice(b"FAT32   ");
        b[510] = 0x55;
        b[511] = 0xAA;
        v[512..516].copy_from_slice(b"RRaA");
        v[1022] = 0x55;
        v[1023] = 0xAA;
        let (head, tail) = v.split_at_mut(3 * 512);
        tail[3 * 512..6 * 512].copy_from_slice(head);
        v[32 * 512..32 * 512 + 8]
            .copy_from_slice(&[0xF8, 0xFF, 0xFF, 0x0F, 0xFF, 0xFF, 0xFF, 0x0F]);
        v
    }

    #[test]
    fn fat32_boot_sector_restored() {
        let good = fat32(70_000);
        let mut d = good.clone();
        d[0..512].fill(0);
        let plans = crate::diagnose(&MemSource {
            name: "c".into(),
            data: d.clone(),
        });
        assert_eq!(
            plans.len(),
            1,
            "{:?}",
            plans.iter().map(|p| &p.id).collect::<Vec<_>>()
        );
        let p = &plans[0];
        assert!(p.id.starts_with("boot-fat32@0"));
        for w in &p.writes {
            d[w.offset as usize..w.offset as usize + w.len].copy_from_slice(&w.new);
        }
        assert_eq!(d, good);
    }

    #[test]
    fn stale_backup_on_reformatted_volume_is_ignored() {
        let mut d = fat32(70_000);
        d[0..512].fill(0);
        d[32 * 512..33 * 512].fill(0); // FAT gone: volume was reused
        assert!(crate::diagnose(&MemSource {
            name: "c".into(),
            data: d
        })
        .is_empty());
    }

    #[test]
    fn exfat_checksum_matches_known_rule() {
        let bps = 512;
        let mut r = vec![0u8; bps * 12];
        r[3..11].copy_from_slice(b"EXFAT   ");
        r[106] = 0x55; // excluded byte
        let c = exfat_checksum(&r, bps);
        for x in r[bps * 11..].as_chunks_mut::<4>().0 {
            x.copy_from_slice(&c.to_le_bytes());
        }
        assert!(exfat_region_ok(&r, bps));
        r[106] = 0x00;
        assert!(
            exfat_region_ok(&r, bps),
            "VolumeFlags must not affect the checksum"
        );
        r[200] = 1;
        assert!(!exfat_region_ok(&r, bps));
    }
}
