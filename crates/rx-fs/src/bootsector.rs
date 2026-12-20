//! Boot-sector identification for NTFS, FAT12/16/32 and exFAT. Used by the
//! lost-partition scan to find orphaned volumes and by the repair engine
//! (Phase 2) to check backup boot sectors.

use rx_media::BlockSource;
use serde::Serialize;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub enum FsKind {
    Ntfs,
    Fat12,
    Fat16,
    Fat32,
    ExFat,
}

#[derive(Debug, Clone, Serialize)]
pub struct BootInfo {
    pub kind: FsKind,
    pub bytes_per_sector: u32,
    pub sectors_per_cluster: u32,
    pub total_sectors: u64,
    /// NTFS: MFT cluster; FAT32/exFAT: root dir cluster.
    pub key_cluster: u64,
    pub label_or_oem: String,
}

fn le16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn le32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn le64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

pub fn identify(b: &[u8]) -> Option<BootInfo> {
    if b.len() < 512 || b[510] != 0x55 || b[511] != 0xAA {
        return None;
    }
    let oem = String::from_utf8_lossy(&b[3..11]).trim().to_string();
    if b[3..11] == *b"EXFAT   " {
        let bps = 1u32.checked_shl(b[108] as u32)?;
        let spc = 1u32.checked_shl(b[109] as u32)?;
        if !(512..=4096).contains(&bps) {
            return None;
        }
        return Some(BootInfo {
            kind: FsKind::ExFat,
            bytes_per_sector: bps,
            sectors_per_cluster: spc,
            total_sectors: le64(b, 72),
            key_cluster: le32(b, 96) as u64,
            label_or_oem: oem,
        });
    }
    let bps = le16(b, 11) as u32;
    let spc = b[13] as u32;
    if !matches!(bps, 512 | 1024 | 2048 | 4096) || spc == 0 || !spc.is_power_of_two() {
        return None;
    }
    if b[3..11] == *b"NTFS    " {
        return Some(BootInfo {
            kind: FsKind::Ntfs,
            bytes_per_sector: bps,
            sectors_per_cluster: spc,
            total_sectors: le64(b, 40),
            key_cluster: le64(b, 48),
            label_or_oem: oem,
        });
    }
    // FAT: decide by cluster count (Microsoft FAT spec).
    let reserved = le16(b, 14) as u64;
    let nfats = b[16] as u64;
    let root_entries = le16(b, 17) as u64;
    let total = if le16(b, 19) != 0 {
        le16(b, 19) as u64
    } else {
        le32(b, 32) as u64
    };
    let fat_sz = if le16(b, 22) != 0 {
        le16(b, 22) as u64
    } else {
        le32(b, 36) as u64
    };
    if reserved == 0 || nfats == 0 || nfats > 4 || fat_sz == 0 || total == 0 {
        return None;
    }
    let root_secs = (root_entries * 32).div_ceil(bps as u64);
    let data = total.checked_sub(reserved + nfats * fat_sz + root_secs)?;
    let clusters = data / spc as u64;
    let kind = if clusters < 4085 {
        FsKind::Fat12
    } else if clusters < 65525 {
        FsKind::Fat16
    } else {
        FsKind::Fat32
    };
    let (key, label_off) = if kind == FsKind::Fat32 {
        (le32(b, 44) as u64, 71)
    } else {
        (0, 43)
    };
    Some(BootInfo {
        kind,
        bytes_per_sector: bps,
        sectors_per_cluster: spc,
        total_sectors: total,
        key_cluster: key,
        label_or_oem: String::from_utf8_lossy(&b[label_off..label_off + 11])
            .trim()
            .to_string(),
    })
}

#[derive(Debug, Clone, Serialize)]
pub struct FoundVolume {
    pub offset: u64,
    pub info: BootInfo,
}

/// Lost-partition scan: look for boot sectors at every `step` bytes
/// (default 1 MiB-aligned plus classic 63-sector CHS alignment).
pub fn scan_volumes(
    src: &dyn BlockSource,
    step: u64,
    mut progress: impl FnMut(u64),
) -> Vec<FoundVolume> {
    let mut found = Vec::new();
    let mut off = 0u64;
    let step = step.max(512);
    while off + 512 <= src.size() {
        for cand in [off, off + 63 * 512] {
            if let Ok(b) = src.read_vec(cand, 512) {
                if let Some(info) = identify(&b) {
                    if !found.iter().any(|f: &FoundVolume| f.offset == cand) {
                        found.push(FoundVolume { offset: cand, info });
                    }
                }
            }
        }
        off += step;
        progress(off);
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifies_ntfs() {
        let mut b = vec![0u8; 512];
        b[3..11].copy_from_slice(b"NTFS    ");
        b[11..13].copy_from_slice(&512u16.to_le_bytes());
        b[13] = 8;
        b[40..48].copy_from_slice(&1_000_000u64.to_le_bytes());
        b[48..56].copy_from_slice(&4u64.to_le_bytes());
        b[510] = 0x55;
        b[511] = 0xAA;
        let i = identify(&b).unwrap();
        assert_eq!(i.kind, FsKind::Ntfs);
        assert_eq!(i.key_cluster, 4);
    }

    #[test]
    fn identifies_fat32() {
        let mut b = vec![0u8; 512];
        b[3..11].copy_from_slice(b"MSDOS5.0");
        b[11..13].copy_from_slice(&512u16.to_le_bytes());
        b[13] = 8;
        b[14..16].copy_from_slice(&32u16.to_le_bytes());
        b[16] = 2;
        b[32..36].copy_from_slice(&8_000_000u32.to_le_bytes());
        b[36..40].copy_from_slice(&7800u32.to_le_bytes());
        b[44..48].copy_from_slice(&2u32.to_le_bytes());
        b[71..82].copy_from_slice(b"MYSTICK    ");
        b[510] = 0x55;
        b[511] = 0xAA;
        let i = identify(&b).unwrap();
        assert_eq!(i.kind, FsKind::Fat32);
        assert_eq!(i.label_or_oem, "MYSTICK");
    }
}
