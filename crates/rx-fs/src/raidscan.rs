//! Works out how a set of disks was combined into a RAID array.
//!
//! [`find_md`] reads the superblocks Linux and most NAS boxes write.
//! [`guess`] handles arrays without readable settings (hardware controllers,
//! damaged superblocks): it tries disk orders, chunk sizes and layouts, and
//! keeps those where filesystem structures and files line up.

use crate::bootsector::{identify, FsKind};
use crate::undelete::{scan_source, Options};
use rx_media::raid::{
    read_md, Layout, Level, MdInfo, Member, MemberConfig, RaidConfig, RaidSource,
};
use rx_media::{BlockSource, FileSource, SliceSource};
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Clone, Serialize)]
pub struct Found {
    pub config: RaidConfig,
    pub name: String,
    /// Anything the user should know (missing, stale or spare disks…).
    pub notes: Vec<String>,
}

fn short(p: &Path) -> String {
    p.file_name()
        .map_or(p.display().to_string(), |n| n.to_string_lossy().into())
}

/// Arrays described by Linux md superblocks on these disks or on their
/// partitions. The second list says what could not be used, and why.
pub fn find_md(paths: &[PathBuf]) -> rx_media::Result<(Vec<Found>, Vec<String>)> {
    let mut sets: BTreeMap<String, Vec<(PathBuf, u64, MdInfo)>> = BTreeMap::new();
    let mut problems = Vec::new();
    for p in paths {
        let src = FileSource::open_raw(p)?;
        let mut areas: Vec<(u64, u64)> = rx_partition::read_table(&src)
            .map(|t| t.partitions)
            .unwrap_or_default()
            .iter()
            .map(|x| (x.offset(), x.len()))
            .filter(|&(o, _)| o < src.size())
            .map(|(o, l)| (o, l.min(src.size() - o)))
            .collect();
        // Partitions first: a superblock near the end of the last partition
        // can also be where one for the whole disk would be.
        areas.push((0, src.size()));
        for (start, len) in areas {
            match read_md(&src, start, len) {
                Some(Ok(i)) => {
                    let set = sets.entry(i.set_id.clone()).or_default();
                    if !set.iter().any(|(q, _, _)| q == p) {
                        set.push((p.clone(), start, i));
                    }
                }
                Some(Err(e)) => problems.push(format!("{}: {e}", short(p))),
                None => {}
            }
        }
    }
    let mut out = Vec::new();
    for (_, mut set) in sets {
        set.sort_by_key(|(_, _, i)| std::cmp::Reverse(i.events));
        let head = set[0].2.clone();
        let mut members: Vec<Option<MemberConfig>> = vec![None; head.disks];
        let mut notes = Vec::new();
        for (p, start, i) in &set {
            let who = short(p);
            let Some(role) = i.role else {
                notes.push(format!("{who} was a spare or failed disk and is not used"));
                continue;
            };
            if i.events + 1 < head.events {
                notes.push(format!(
                    "{who} dropped out of the array earlier, so its data is out of date and is not used"
                ));
                continue;
            }
            if i.rebuilding {
                notes.push(format!("{who} was still being rebuilt, so it is not used"));
                continue;
            }
            if members[role].is_some() {
                notes.push(format!("{who} repeats disk {} and is not used", role + 1));
                continue;
            }
            members[role] = Some(MemberConfig {
                path: p.clone(),
                offset: start + i.data_offset,
                size: i.data_size,
            });
        }
        for (n, m) in members.iter().enumerate() {
            if m.is_none() {
                notes.push(format!("disk {} of {} is missing", n + 1, head.disks));
            }
        }
        let label = if head.name.is_empty() {
            head.level.name().to_string()
        } else {
            format!("{} \"{}\"", head.level.name(), head.name)
        };
        let sizes: Vec<u64> = members.iter().flatten().map(|m| m.size).collect();
        let (lo, hi) = (
            sizes.iter().min().copied().unwrap_or(0),
            sizes.iter().max().copied().unwrap_or(0),
        );
        if head.level == Level::R0 && head.chunk > 0 && lo / head.chunk != hi / head.chunk {
            problems.push(format!(
                "{label}: RAID 0 over disks of different sizes is not supported yet"
            ));
            continue;
        }
        let config = RaidConfig {
            diskwitness_raid: 1,
            level: head.level,
            chunk: head.chunk,
            layout: head.layout,
            members,
        };
        match config.open() {
            Ok(_) => out.push(Found {
                config,
                name: label,
                notes,
            }),
            Err(e) => problems.push(format!("{label}: {e}; {}", notes.join("; "))),
        }
    }
    Ok((out, problems))
}

#[derive(Debug, Clone, Serialize)]
pub struct Guess {
    pub config: RaidConfig,
    /// Higher means more structures and files line up.
    pub score: i64,
}

/// Most disks for which every order is tried.
pub const MAX_GUESS: usize = 7;
const CHUNKS_KIB: [u64; 9] = [64, 512, 128, 256, 32, 16, 1024, 8, 4];

/// Work out the settings from the data alone. `missing` is how many disks of
/// the array are not in `paths`. The best guesses come first; more than one
/// means the data fits several settings equally well.
pub fn guess(
    paths: &[PathBuf],
    missing: usize,
    mut progress: impl FnMut(u64, u64) -> bool,
) -> anyhow::Result<Vec<Guess>> {
    let n = paths.len() + missing;
    if paths.len() < 2 && missing == 0 {
        anyhow::bail!("give all the disks of the array");
    }
    if n > MAX_GUESS {
        anyhow::bail!(
            "working out the settings is limited to {MAX_GUESS} disks; use `raid build` with known settings"
        );
    }
    if missing > 2 {
        anyhow::bail!("no supported RAID level survives {missing} missing disks here");
    }
    let mut disks = Vec::new();
    for p in paths {
        disks.push(Arc::new(FileSource::open_raw(p)?));
    }
    let size = disks.iter().map(|d| d.size()).min().unwrap_or(0);
    let member = |i: usize| -> Option<Member> {
        disks.get(i).map(|d| Member {
            src: d.clone(),
            offset: 0,
            size,
        })
    };
    let all: Vec<Option<Member>> = (0..n).map(member).collect();
    let agrees = |level, members: &[Option<Member>]| {
        RaidSource::new(level, 4096, Layout::default(), members.to_vec())
            .ok()
            .and_then(|r| r.consistency(400))
            .is_some_and(|c| c > 0.9)
    };

    // What the copies and parity say about the level.
    let mut orders = permutations(n);
    let levels: Vec<Level> = if missing == 0 && agrees(Level::R1, &all) {
        orders.truncate(1);
        vec![Level::R1]
    } else if missing == 0 && n >= 3 && agrees(Level::R5, &all) {
        vec![Level::R5, Level::R4]
    } else if missing == 0 && n >= 4 && n.is_multiple_of(2) {
        // RAID 10: every disk has exactly one twin.
        let twin = |a: usize, b: usize| agrees(Level::R1, &[all[a].clone(), all[b].clone()]);
        let mut same = vec![vec![false; n]; n];
        for a in 0..n {
            for b in a + 1..n {
                same[a][b] = twin(a, b);
                same[b][a] = same[a][b];
            }
        }
        if same.iter().all(|r| r.iter().filter(|&&x| x).count() == 1) {
            // Which twin comes first makes no difference.
            orders.retain(|o| {
                o.as_chunks::<2>()
                    .0
                    .iter()
                    .all(|p| p[0] < p[1] && same[p[0]][p[1]])
            });
            vec![Level::R10]
        } else {
            vec![Level::R0, Level::R6]
        }
    } else {
        match missing {
            0 if n >= 4 => vec![Level::R0, Level::R6],
            0 => vec![Level::R0],
            1 if n == 2 => vec![Level::R1],
            1 if n >= 4 => vec![Level::R5, Level::R6, Level::R4],
            1 => vec![Level::R5, Level::R4],
            _ => vec![Level::R6],
        }
    };

    let mut best: Vec<(i64, RaidSource, Level, u64, Layout, Vec<usize>)> = Vec::new();
    let layouts = |l| match l {
        Level::R5 | Level::R6 => &Layout::ALL[..],
        _ => &Layout::ALL[..1],
    };
    let chunks = |l| match l {
        Level::R1 => &CHUNKS_KIB[..1],
        _ => &CHUNKS_KIB[..],
    };
    let total: u64 = levels
        .iter()
        .map(|&l| (orders.len() * layouts(l).len() * chunks(l).len()) as u64)
        .sum();
    let mut done = 0;
    for &level in &levels {
        for &kib in chunks(level) {
            for &layout in layouts(level) {
                for order in &orders {
                    done += 1;
                    if done % 64 == 0 && !progress(done, total) {
                        anyhow::bail!("stopped");
                    }
                    let members = order.iter().map(|&i| member(i)).collect();
                    let Ok(r) = RaidSource::new(level, kib << 10, layout, members) else {
                        continue;
                    };
                    let s = structures(&r);
                    if s > 0 {
                        best.push((s, r, level, kib << 10, layout, order.clone()));
                    }
                }
            }
        }
    }
    best.sort_by_key(|b| std::cmp::Reverse(b.0));
    // Files settle what the filesystem's own structures leave open. Listing
    // them means reading the file tables once per candidate, so big volumes,
    // whose structures already say more, get fewer candidates.
    let top = best.first().map_or(0, |b| b.0);
    best.retain(|b| b.0 * 10 >= top * 9);
    if best.len() > 1 {
        let cost = tables(&best[0].1).max(4 << 20);
        best.truncate(((2 << 30) / cost).clamp(2, 400) as usize);
        let mut left = Vec::new();
        let n = best.len() as u64;
        for (i, mut b) in best.into_iter().enumerate() {
            if !progress(total + i as u64, total + n) {
                anyhow::bail!("stopped");
            }
            let f = files(&b.1);
            if f >= 0 {
                b.0 += f * 10;
                left.push(b);
            }
        }
        best = left;
        best.sort_by_key(|b| std::cmp::Reverse(b.0));
    }
    let top = best.first().map_or(0, |b| b.0);
    Ok(best
        .into_iter()
        .filter(|b| b.0 == top)
        .map(|(score, _, level, chunk, layout, order)| Guess {
            config: RaidConfig {
                diskwitness_raid: 1,
                level,
                chunk,
                layout,
                members: order
                    .iter()
                    .map(|&i| {
                        paths.get(i).map(|p| MemberConfig {
                            path: p.clone(),
                            offset: 0,
                            size,
                        })
                    })
                    .collect(),
            },
            score,
        })
        .collect())
}

/// Every order of 0..n, in lexical order.
fn permutations(n: usize) -> Vec<Vec<usize>> {
    let mut out = vec![vec![]];
    for _ in 0..n {
        out = out
            .into_iter()
            .flat_map(|p: Vec<usize>| {
                (0..n)
                    .filter(|i| !p.contains(i))
                    .map(|i| {
                        let mut q = p.clone();
                        q.push(i);
                        q
                    })
                    .collect::<Vec<_>>()
            })
            .collect();
    }
    out
}

fn le32(b: &[u8], o: usize) -> u64 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap()) as u64
}

/// Do filesystem structures sit where they should? Zero or less: no.
fn structures(src: &dyn BlockSource) -> i64 {
    let Ok(head) = src.read_vec(0, 2048) else {
        return 0;
    };
    if head.len() < 2048 {
        return 0;
    }
    let ext = |b: &[u8]| b[1080..1082] == [0x53, 0xEF];
    if head[510..512] != [0x55, 0xAA] && !ext(&head) {
        return 0;
    }
    if identify(&head).is_some() || ext(&head) {
        return volume(src, &head);
    }
    let Ok(t) = rx_partition::read_table(src) else {
        return 0;
    };
    let mut score = 0;
    for p in t.partitions.iter().take(8) {
        let v = SliceSource {
            inner: src,
            start: p.offset(),
            len: p.len().min(src.size().saturating_sub(p.offset())),
        };
        if let Ok(h) = v.read_vec(0, 2048) {
            if h.len() == 2048 {
                score += volume(&v, &h);
            }
        }
    }
    score
}

fn volume(v: &dyn BlockSource, head: &[u8]) -> i64 {
    let mut score = 0;
    match identify(head) {
        Some(b) if b.kind == FsKind::Ntfs => {
            let cluster = (b.bytes_per_sector * b.sectors_per_cluster) as u64;
            // A copy of the boot sector follows the last sector of the volume.
            let end = b.total_sectors.saturating_mul(b.bytes_per_sector as u64);
            if v.read_vec(end, 512).is_ok_and(|e| e == head[..512]) {
                score += 20;
            }
            let numbered = |r: &[u8], i: u64| r[..4] == *b"FILE" && le32(r, 44) == i;
            let mirror = u64::from_le_bytes(head[56..64].try_into().unwrap());
            if let Ok(m) = v.read_vec(mirror.saturating_mul(cluster), 4096) {
                if m.len() == 4096 && (0..4).all(|i| numbered(&m[i * 1024..], i as u64)) {
                    score += 20;
                }
            }
            // File records are numbered in order along the whole table.
            if let Some((good, bad, _)) = crate::ntfs::mft_sample(v, 600) {
                score += good as i64 - 4 * bad as i64;
            }
        }
        Some(b) if matches!(b.kind, FsKind::Fat16 | FsKind::Fat32) => {
            let at = |o: usize| u16::from_le_bytes([head[o], head[o + 1]]) as u64;
            let bps = b.bytes_per_sector as u64;
            let fat = if at(22) != 0 { at(22) } else { le32(head, 36) } * bps;
            let first = at(14) * bps;
            // Two identical copies of the allocation table.
            let step = (fat / 256).max(512) / 512 * 512;
            let mut o = 0;
            while o + 512 <= fat && head[16] == 2 {
                let (Ok(x), Ok(y)) = (v.read_vec(first + o, 512), v.read_vec(first + fat + o, 512))
                else {
                    break;
                };
                if x != y {
                    score -= 4;
                } else if x.iter().any(|&b| b != 0) {
                    score += 1;
                }
                o += step;
            }
        }
        Some(_) => score += 1,
        None if head[1080..1082] == [0x53, 0xEF] => {
            let sb = &head[1024..];
            let block = 1024u64 << le32(sb, 24).min(6);
            let (first, per_group, blocks) = (le32(sb, 20), le32(sb, 32), le32(sb, 4));
            // Spare superblocks, each stamped with its group number.
            for g in [1u64, 3, 5, 7, 9, 25, 27, 49, 81, 125, 243, 343] {
                let at = first + g * per_group;
                if per_group == 0 || at >= blocks {
                    break;
                }
                if let Ok(s) = v.read_vec(at * block, 1024) {
                    let ok = s.len() == 1024
                        && s[56..58] == [0x53, 0xEF]
                        && u16::from_le_bytes([s[90], s[91]]) as u64 == g
                        && s[104..120] == sb[104..120];
                    score += if ok { 10 } else { -5 };
                }
            }
            score += 1;
        }
        None => {}
    }
    score
}

/// Rough size of the file tables [`files`] has to read.
fn tables(src: &dyn BlockSource) -> u64 {
    let one = |v: &dyn BlockSource| -> u64 {
        let Ok(h) = v.read_vec(0, 2048) else { return 0 };
        if h.len() < 2048 {
            0
        } else if h[3..11] == *b"NTFS    " {
            crate::ntfs::mft_sample(v, 1).map_or(0, |m| m.2)
        } else if h[1080..1082] == [0x53, 0xEF] {
            let inode = u16::from_le_bytes([h[1024 + 88], h[1024 + 89]]) as u64;
            le32(&h, 1024) * inode.max(128)
        } else {
            0
        }
    };
    let whole = one(src);
    if whole > 0 {
        return whole;
    }
    rx_partition::read_table(src).map_or(0, |t| {
        t.partitions
            .iter()
            .take(8)
            .map(|p| {
                one(&SliceSource {
                    inner: src,
                    start: p.offset(),
                    len: p.len().min(src.size().saturating_sub(p.offset())),
                })
            })
            .sum()
    })
}

/// Files whose first and last bytes are what their type calls for, minus
/// those where they are not.
fn files(src: &dyn BlockSource) -> i64 {
    let opts = Options {
        include_live: true,
        cancel: None,
    };
    let r = scan_source(src, &opts, &mut |_, _, _| {});
    let mut score = 0;
    let mut seen = 0;
    for e in &r.entries {
        if e.deleted || e.is_dir || e.size < 64 || e.extents.is_empty() || e.macos.is_some() {
            continue;
        }
        let ext = e.name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
        let (head, tail): (&[u8], &[u8]) = match ext.as_str() {
            "zip" | "docx" | "xlsx" | "pptx" | "odt" | "jar" => (b"PK\x03\x04", b"PK\x05\x06"),
            "png" => (b"\x89PNG", b"IEND"),
            "jpg" | "jpeg" => (b"\xFF\xD8\xFF", b""),
            "pdf" => (b"%PDF", b"%%EOF"),
            "gz" => (b"\x1F\x8B", b""),
            "exe" | "dll" | "sys" => (b"MZ", b""),
            _ => continue,
        };
        let want = e.size.min(1024) as usize;
        let read = |mut at: u64| -> Option<Vec<u8>> {
            let mut out = Vec::new();
            for x in &e.extents {
                if at >= x.len {
                    at -= x.len;
                    continue;
                }
                let n = ((x.len - at) as usize).min(want - out.len());
                if x.sparse {
                    return None;
                }
                out.extend(src.read_vec(e.volume_offset + x.offset + at, n).ok()?);
                at = 0;
                if out.len() >= want {
                    break;
                }
            }
            Some(out)
        };
        let ok = read(0).is_some_and(|h| h.starts_with(head))
            && (tail.is_empty()
                || read(e.size - want as u64)
                    .is_some_and(|t| t.windows(tail.len()).any(|w| w == tail)));
        score += if ok { 1 } else { -1 };
        seen += 1;
        if seen >= 500 || seen >= 24 && score < 0 {
            break;
        }
    }
    score
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_order_once() {
        let mut p = permutations(4);
        assert_eq!(p.len(), 24);
        assert_eq!(p[0], [0, 1, 2, 3]);
        p.dedup();
        assert_eq!(p.len(), 24);
    }

    /// A FAT-free stand-in: an NTFS boot sector plus a numbered record table.
    fn tiny_ntfs(size: usize) -> Vec<u8> {
        let mut d = vec![0u8; size];
        d[3..11].copy_from_slice(b"NTFS    ");
        d[11..13].copy_from_slice(&512u16.to_le_bytes());
        d[13] = 8;
        let sectors = (size / 512 - 1) as u64;
        d[40..48].copy_from_slice(&sectors.to_le_bytes());
        d[48..56].copy_from_slice(&16u64.to_le_bytes());
        d[56..64].copy_from_slice(&2u64.to_le_bytes());
        d[510] = 0x55;
        d[511] = 0xAA;
        d[0x40] = 0xF6; // 1024-byte records
        let rec = |d: &mut Vec<u8>, at: usize, n: u32| {
            let r = &mut d[at..at + 1024];
            r[..4].copy_from_slice(b"FILE");
            r[4..6].copy_from_slice(&48u16.to_le_bytes()); // fixups: 3 words at 48
            r[6..8].copy_from_slice(&3u16.to_le_bytes());
            r[20..22].copy_from_slice(&56u16.to_le_bytes());
            r[22] = 1;
            r[24..28].copy_from_slice(&1024u32.to_le_bytes());
            r[44..48].copy_from_slice(&n.to_le_bytes());
            // One non-resident $DATA: 512 clusters from cluster 16, 2 MiB.
            let a = &mut r[56..];
            a[..4].copy_from_slice(&0x80u32.to_le_bytes());
            a[4..8].copy_from_slice(&72u32.to_le_bytes());
            a[8] = 1;
            a[24..32].copy_from_slice(&511u64.to_le_bytes());
            a[32] = 64;
            for o in [40, 48, 56] {
                a[o..o + 8].copy_from_slice(&(2u64 << 20).to_le_bytes());
            }
            a[64..68].copy_from_slice(&[0x12, 0x00, 0x02, 0x10]);
            a[72..76].copy_from_slice(&[0xFF; 4]);
            for o in [48, 510, 1022] {
                r[o..o + 2].copy_from_slice(&[7, 0]);
            }
        };
        (0..4).for_each(|i| rec(&mut d, 8192 + i * 1024, i as u32));
        (0..2048).for_each(|i| rec(&mut d, 65536 + i * 1024, i as u32));
        let boot = d[..512].to_vec();
        d[size - 512..].copy_from_slice(&boot);
        d
    }

    #[test]
    fn finds_order_and_chunk_of_a_stripe_set() {
        let dir = tempfile::tempdir().unwrap();
        let data = tiny_ntfs(6 << 20);
        let chunk = 64 << 10;
        let mut disks = vec![Vec::new(); 3];
        for (i, c) in data.chunks(chunk).enumerate() {
            disks[i % 3].extend_from_slice(c);
        }
        // Hand the disks over in the wrong order.
        let paths: Vec<PathBuf> = [2, 0, 1]
            .iter()
            .map(|i| {
                let p = dir.path().join(format!("disk{i}.img"));
                std::fs::write(&p, &disks[*i]).unwrap();
                p
            })
            .collect();
        let g = guess(&paths, 0, |_, _| true).unwrap();
        assert_eq!(g.len(), 1, "{g:?}");
        assert_eq!(g[0].config.level, Level::R0);
        assert_eq!(g[0].config.chunk, chunk as u64);
        let r = g[0].config.open().unwrap();
        assert_eq!(r.read_vec(0, data.len()).unwrap(), data);
    }
}
