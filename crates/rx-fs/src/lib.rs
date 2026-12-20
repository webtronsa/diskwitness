//! Filesystem engines. Phase 1 ships the Recycle Bin parser and boot-sector
//! identification; the full NTFS MFT walk, FAT and exFAT deleted-entry
//! recovery land next (see docs/ROADMAP.md).

pub mod bootsector;
pub mod recyclebin;

/// Convert a Windows FILETIME (100 ns since 1601) to Unix seconds.
pub fn filetime_to_unix(ft: u64) -> i64 {
    (ft / 10_000_000) as i64 - 11_644_473_600
}
