//! Filesystem engines: deleted-file recovery for NTFS, FAT12/16/32, exFAT,
//! ReFS, ext2/3/4, XFS, Btrfs, HFS+, APFS and discs ([`undelete`]), the Recycle Bin parser and boot-sector identification.

pub mod apfs;
pub mod bootsector;
pub mod btrfs;
pub mod decmpfs;
pub mod exfat;
pub mod ext4;
pub mod fat;
pub mod hfsplus;
mod lzfse;
pub mod ntfs;
pub mod optical;
pub mod packed;
pub mod raidscan;
pub mod recyclebin;
pub mod refs;
pub mod undelete;
pub mod vss;
pub mod xfs;

/// Convert a Windows FILETIME (100 ns since 1601) to Unix seconds.
pub fn filetime_to_unix(ft: u64) -> i64 {
    (ft / 10_000_000) as i64 - 11_644_473_600
}

pub(crate) fn le16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
pub(crate) fn le32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
pub(crate) fn le64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}
