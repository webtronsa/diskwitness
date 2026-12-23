//! NTFS: walk the Master File Table and list deleted (and optionally live)
//! files with their full paths, timestamps and data runs.
//!
//! A deleted file keeps its MFT record until NTFS reuses it; the record still
//! holds the name, parent folder and the list of clusters the data used.
//! `$Bitmap` tells us whether those clusters have been handed to another file.

use crate::undelete::{percent, utf16, utf16_bytes, Chance, Entry, Extent, Options, Progress};
use crate::{filetime_to_unix, le16, le32, le64};
use anyhow::{bail, Context, Result};
use rx_media::{overlay::Trust, BlockSource};
use std::collections::HashMap;

const ROOT: u64 = 5;
const FIRST_USER_RECORD: u64 = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Run {
    /// `None` for a sparse run.
    pub lcn: Option<u64>,
    pub len: u64,
}

/// No drive has more clusters than this. Larger numbers come from damage, and
/// refusing them keeps positions in bytes within 64 bits.
const MOST_CLUSTERS: u64 = 1 << 40;

/// Decode an NTFS mapping-pairs (runlist) array.
pub fn decode_runs(b: &[u8]) -> Vec<Run> {
    let mut runs = Vec::new();
    let mut i = 0usize;
    let mut lcn: i64 = 0;
    while i < b.len() {
        let h = b[i];
        if h == 0 {
            break;
        }
        let (ll, ol) = ((h & 0x0F) as usize, (h >> 4) as usize);
        i += 1;
        if ll == 0 || ll > 8 || ol > 8 || i + ll + ol > b.len() {
            break;
        }
        let mut len = 0u64;
        for (k, &x) in b[i..i + ll].iter().enumerate() {
            len |= (x as u64) << (8 * k);
        }
        i += ll;
        if len > MOST_CLUSTERS {
            break;
        }
        if ol == 0 {
            runs.push(Run { lcn: None, len });
            continue;
        }
        let mut off: i64 = 0;
        for (k, &x) in b[i..i + ol].iter().enumerate() {
            off |= (x as i64) << (8 * k);
        }
        // Sign-extend.
        let shift = 64 - 8 * ol as u32;
        off = (off << shift) >> shift;
        i += ol;
        lcn = lcn.wrapping_add(off);
        if !(0..=MOST_CLUSTERS as i64).contains(&lcn) {
            break;
        }
        runs.push(Run {
            lcn: Some(lcn as u64),
            len,
        });
    }
    runs
}

/// Apply the multi-sector update-sequence fixup. Returns false on a torn or
/// non-FILE record.
pub fn fixup(rec: &mut [u8]) -> bool {
    if rec.len() < 48 || rec[0..4] != *b"FILE" {
        return false;
    }
    let uo = le16(rec, 4) as usize;
    let uc = le16(rec, 6) as usize;
    if uc < 2 || uo + uc * 2 > rec.len() {
        return false;
    }
    let usn = [rec[uo], rec[uo + 1]];
    for i in 1..uc {
        let end = i * 512 - 2;
        if end + 2 > rec.len() {
            break;
        }
        if rec[end..end + 2] != usn {
            return false;
        }
        rec[end] = rec[uo + i * 2];
        rec[end + 1] = rec[uo + i * 2 + 1];
    }
    true
}

#[derive(Debug, Default, Clone)]
struct FileName {
    parent: u64,
    parent_seq: u16,
    name: String,
    namespace: u8,
    created: u64,
    modified: u64,
}

#[derive(Debug, Default, Clone)]
struct DataAttr {
    resident: Option<Vec<u8>>,
    /// (starting VCN, runs) per attribute fragment.
    pieces: Vec<(u64, Vec<Run>)>,
    size: u64,
    flags: u16,
}

#[derive(Debug, Default, Clone)]
struct Record {
    seq: u16,
    in_use: bool,
    is_dir: bool,
    /// Base record number for extension records.
    base: u64,
    /// True for an extension record (its base reference is non-zero,
    /// including references to record 0 with a sequence number).
    is_ext: bool,
    names: Vec<FileName>,
    si_created: Option<u64>,
    si_modified: Option<u64>,
    data: Option<DataAttr>,
    has_attr_list: bool,
    /// The record of a shadow copy is lost, and this is a later one.
    later: bool,
}

impl Record {
    fn best_name(&self) -> Option<&FileName> {
        self.names
            .iter()
            .find(|n| n.namespace != 2)
            .or(self.names.first())
    }
}

fn parse_record(rec: &[u8]) -> Option<Record> {
    let used = (le32(rec, 0x18) as usize).min(rec.len());
    let flags = le16(rec, 0x16);
    let mut r = Record {
        seq: le16(rec, 0x10),
        in_use: flags & 1 != 0,
        is_dir: flags & 2 != 0,
        base: le64(rec, 0x20) & 0xFFFF_FFFF_FFFF,
        is_ext: le64(rec, 0x20) != 0,
        ..Default::default()
    };
    let mut o = le16(rec, 0x14) as usize;
    while o + 16 <= used {
        let t = le32(rec, o);
        if t == 0xFFFF_FFFF {
            break;
        }
        let len = le32(rec, o + 4) as usize;
        if len < 16 || o + len > used {
            break;
        }
        let a = &rec[o..o + len];
        let nonres = a[8] != 0;
        let name_len = a[9];
        let resident_value = || -> Option<&[u8]> {
            if nonres || a.len() < 0x18 {
                return None;
            }
            let vl = le32(a, 0x10) as usize;
            let vo = le16(a, 0x14) as usize;
            a.get(vo..vo + vl)
        };
        match t {
            0x10 => {
                if let Some(v) = resident_value().filter(|v| v.len() >= 16) {
                    r.si_created = Some(le64(v, 0));
                    r.si_modified = Some(le64(v, 8));
                }
            }
            0x20 => r.has_attr_list = true,
            0x30 => {
                if let Some(v) = resident_value().filter(|v| v.len() >= 0x42) {
                    let n = v[0x40] as usize;
                    if let Some(nb) = v.get(0x42..0x42 + n * 2) {
                        let pr = le64(v, 0);
                        r.names.push(FileName {
                            parent: pr & 0xFFFF_FFFF_FFFF,
                            parent_seq: (pr >> 48) as u16,
                            name: utf16(&utf16_bytes(nb)),
                            namespace: v[0x41],
                            created: le64(v, 8),
                            modified: le64(v, 16),
                        });
                    }
                }
            }
            0x80 if name_len == 0 => {
                let d = r.data.get_or_insert_with(DataAttr::default);
                d.flags = le16(a, 0x0C);
                if nonres {
                    if a.len() >= 0x40 {
                        let start_vcn = le64(a, 0x10);
                        let ro = le16(a, 0x20) as usize;
                        if start_vcn == 0 {
                            d.size = le64(a, 0x30);
                        }
                        if let Some(rl) = a.get(ro..) {
                            d.pieces.push((start_vcn, decode_runs(rl)));
                        }
                    }
                } else if let Some(v) = resident_value() {
                    d.size = v.len() as u64;
                    d.resident = Some(v.to_vec());
                }
            }
            _ => {}
        }
        o += len;
    }
    Some(r)
}

fn runs_of(d: &DataAttr) -> Vec<Run> {
    let mut pieces = d.pieces.clone();
    pieces.sort_by_key(|p| p.0);
    pieces.into_iter().flat_map(|p| p.1).collect()
}

struct Volume<'a> {
    src: &'a dyn BlockSource,
    cluster: u64,
}

impl Volume<'_> {
    fn read_runs(&self, runs: &[Run], size: u64) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        for r in runs {
            if out.len() as u64 >= size {
                break;
            }
            let bytes = (r.len * self.cluster).min(size - out.len() as u64) as usize;
            match r.lcn {
                Some(l) => {
                    let b = self.src.read_vec(l * self.cluster, bytes)?;
                    out.extend(&b);
                    if b.len() < bytes {
                        break; // the volume ends here
                    }
                }
                None => out.resize(out.len() + bytes, 0),
            }
        }
        Ok(out)
    }
}

/// Samples records across the whole MFT. Returns how many carry the number
/// their place calls for, how many hold something else, and the MFT's size.
/// Used to judge whether a guessed RAID arrangement is right.
pub(crate) fn mft_sample(src: &dyn BlockSource, samples: u64) -> Option<(u64, u64, u64)> {
    let boot = src.read_full(0, 512).ok()?;
    let cluster = le16(&boot, 11) as u64 * (boot[13] as u64).max(1);
    let rs = boot[0x40] as i8;
    let rec_size = if rs > 0 {
        rs as u64 * cluster
    } else {
        1u64.checked_shl(-(rs as i32) as u32)?
    };
    if !(512..=65536).contains(&rec_size) {
        return None;
    }
    let at = le64(&boot, 0x30).checked_mul(cluster)?;
    let mut r0 = src.read_full(at, rec_size as usize).ok()?;
    if !fixup(&mut r0) {
        return None;
    }
    let data = parse_record(&r0)?.data?;
    let runs = runs_of(&data);
    let total = data.size.min(src.size()) / rec_size;
    let (mut good, mut bad) = (0, 0);
    for i in 0..samples.min(total) {
        let n = total * i / samples.min(total);
        let mut byte = n * rec_size;
        for r in &runs {
            let len = r.len.saturating_mul(cluster);
            if byte >= len {
                byte -= len;
                continue;
            }
            let Some(lcn) = r.lcn else { break };
            let mut b = src
                .read_vec(
                    lcn.saturating_mul(cluster).saturating_add(byte),
                    rec_size as usize,
                )
                .unwrap_or_default();
            // Records never used yet are empty.
            if b.len() as u64 == rec_size && b.iter().any(|&x| x != 0) {
                if fixup(&mut b) && le32(&b, 44) as u64 == n {
                    good += 1;
                } else {
                    bad += 1;
                }
            }
            break;
        }
    }
    Some((good, bad, data.size))
}

pub fn scan(
    src: &dyn BlockSource,
    opts: &Options,
    progress: Progress,
) -> Result<(String, Vec<Entry>)> {
    let boot = src.read_full(0, 512)?;
    if boot[3..11] != *b"NTFS    " {
        bail!("not an NTFS boot sector");
    }
    let bps = le16(&boot, 11) as u64;
    let spc = match boot[13] {
        v if v > 0x80 => 1u64.checked_shl(256 - v as u32).unwrap_or(0),
        v => v as u64,
    };
    let cluster = bps.saturating_mul(spc);
    if !(256..=2 << 20).contains(&cluster) {
        bail!("implausible cluster size");
    }
    let rs = boot[0x40] as i8;
    let rec_size = if rs > 0 {
        rs as u64 * cluster
    } else {
        1u64.checked_shl(-(rs as i32) as u32).unwrap_or(0)
    };
    if !(512..=65536).contains(&rec_size) {
        bail!("implausible MFT record size {rec_size}");
    }
    let vol = Volume { src, cluster };
    let mft_lcn = le64(&boot, 0x30);

    // $MFT's own record tells us where the rest of the MFT lives.
    let mut r0 = src
        .read_full(mft_lcn.saturating_mul(cluster), rec_size as usize)
        .context("reading $MFT record")?;
    if !fixup(&mut r0) {
        bail!("$MFT record 0 is damaged (try the $MFTMirr or a carving scan)");
    }
    let rec0 = parse_record(&r0).context("parsing $MFT record")?;
    let mft_data = rec0.data.clone().context("$MFT has no $DATA")?;
    let mut mft_runs = runs_of(&mft_data);
    let mft_size = mft_data.size;
    // Heavily fragmented MFTs keep extra runs in extension records; pick them
    // up from the first extent once it is readable.
    // The table cannot be larger than the volume, whatever its record says.
    let total = mft_size.min(src.size()) / rec_size;
    let read_rec = |runs: &[Run], n: u64| -> Option<Vec<u8>> {
        let mut byte = n * rec_size;
        for r in runs {
            let len = r.len * cluster;
            if byte < len {
                let lcn = r.lcn?;
                let mut b = src
                    .read_full(lcn * cluster + byte, rec_size as usize)
                    .ok()?;
                return fixup(&mut b).then_some(b);
            }
            byte -= len;
        }
        None
    };
    if rec0.has_attr_list {
        let mut extra = Vec::new();
        for n in 1..total.min(64) {
            if let Some(b) = read_rec(&mft_runs, n) {
                if let Some(r) = parse_record(&b) {
                    if r.is_ext && r.base == 0 {
                        if let Some(d) = r.data {
                            extra.extend(d.pieces);
                        }
                    }
                }
            }
        }
        let mut all = mft_data.pieces.clone();
        all.extend(extra);
        mft_runs = runs_of(&DataAttr {
            pieces: all,
            ..Default::default()
        });
    }

    // Pass 1: read every record.
    let mut records: HashMap<u64, Record> = HashMap::new();
    let mut extensions: HashMap<u64, Vec<DataAttr>> = HashMap::new();
    let mut any_later = false;
    let per_chunk = ((1u64 << 20) / rec_size).max(1);
    let mut n = 0u64;
    let mut run_iter = mft_runs.iter();
    let mut cur: Option<(u64, u64)> = None; // (byte offset, bytes left) in current run
    while n < total {
        if opts.cancelled() {
            break;
        }
        if cur.is_none_or(|c| c.1 < rec_size) {
            match run_iter.next() {
                Some(Run { lcn: Some(l), len }) => cur = Some((l * cluster, len * cluster)),
                Some(Run { lcn: None, len }) => {
                    n += len * cluster / rec_size;
                    cur = None;
                    continue;
                }
                None => break,
            }
        }
        let (off, left) = cur.unwrap();
        if off >= src.size() {
            // The rest of this run lies past the end: nothing to read.
            n += left / rec_size;
            cur = None;
            continue;
        }
        let count = per_chunk.min(left / rec_size).min(total - n);
        let chunk = match src.read_vec(off, (count * rec_size) as usize) {
            Ok(c) => c,
            Err(_) => {
                // Unreadable sector(s): skip this chunk, keep going.
                n += count;
                cur = Some((off + count * rec_size, left - count * rec_size));
                continue;
            }
        };
        // Shorter than asked for where the volume ends.
        for (k, b) in chunk.chunks_exact(rec_size as usize).enumerate() {
            let mut b = b.to_vec();
            let num = n + k as u64;
            if !fixup(&mut b) {
                continue;
            }
            if let Some(mut r) = parse_record(&b) {
                r.later = src.trust(off + k as u64 * rec_size, rec_size) == Trust::Lost;
                any_later |= r.later;
                if r.is_ext {
                    if let Some(d) = r.data {
                        extensions.entry(r.base).or_default().push(d);
                    }
                } else {
                    records.insert(num, r);
                }
            }
        }
        n += count;
        cur = Some((off + count * rec_size, left - count * rec_size));
        progress("ntfs", n, total);
    }

    // Merge data runs held in extension records into their base records.
    for (base, ds) in extensions {
        if let Some(r) = records.get_mut(&base) {
            let d = r.data.get_or_insert_with(DataAttr::default);
            for x in ds {
                if x.size > 0 {
                    d.size = x.size;
                }
                d.pieces.extend(x.pieces);
            }
        }
    }

    // $Bitmap (record 6) marks allocated clusters. It never needs more than a
    // bit for each cluster there is; its own size may be damaged.
    let clusters = src.size() / cluster + 1;
    let bitmap_len = clusters.div_ceil(8);
    let bitmap: Option<Vec<u8>> =
        records
            .get(&6)
            .and_then(|r| r.data.as_ref())
            .and_then(|d| match &d.resident {
                Some(v) => Some(v.clone()),
                None => vol.read_runs(&runs_of(d), d.size.min(bitmap_len)).ok(),
            });
    let allocated = |lcn: u64| -> Option<bool> {
        let b = bitmap.as_ref()?;
        b.get((lcn / 8) as usize).map(|x| x & (1 << (lcn % 8)) != 0)
    };

    // Volume label lives in $Volume (record 3), attribute 0x60; keep it simple
    // and use the OEM id when absent.
    let label = records
        .get(&3)
        .and_then(|_| read_rec(&mft_runs, 3))
        .and_then(|b| volume_label(&b))
        .unwrap_or_default();

    // Folder paths.
    let mut path_cache: HashMap<u64, String> = HashMap::new();
    let entries_total = records.len() as u64;
    let mut out = Vec::new();
    let mut done = 0u64;
    let mut keys: Vec<u64> = records.keys().copied().collect();
    keys.sort_unstable();
    for num in keys {
        done += 1;
        if done.is_multiple_of(4096) {
            progress("ntfs-paths", done, entries_total);
        }
        if num < FIRST_USER_RECORD {
            continue;
        }
        let r = &records[&num];
        if r.in_use && !opts.include_live {
            continue;
        }
        let Some(fname) = r.best_name() else { continue };
        let parent = folder_path(&records, fname.parent, fname.parent_seq, &mut path_cache, 0);
        let mut e = Entry::new(
            "NTFS",
            format!("{}/{}", parent, fname.name),
            fname.name.clone(),
        );
        e.deleted = !r.in_use;
        e.is_dir = r.is_dir;
        e.created = Some(filetime_to_unix(r.si_created.unwrap_or(fname.created)));
        e.modified = Some(filetime_to_unix(r.si_modified.unwrap_or(fname.modified)));
        if r.is_dir {
            e.intact_percent = 100;
            e.chance = Chance::Excellent;
            out.push(e);
            continue;
        }
        let mut notes: Vec<&str> = Vec::new();
        if any_later && later(&records, r) {
            e.trust = Trust::Unsure;
            notes.push("not certain: its old file record or folder was overwritten, so a later one was used");
        }
        match &r.data {
            Some(d) if d.resident.is_some() => {
                e.size = d.size;
                e.resident = d.resident.clone();
                e.intact_percent = 100;
                e.chance = Chance::Excellent;
            }
            Some(d) => {
                e.size = d.size;
                let runs = runs_of(d);
                let (mut used, mut free) = (0u64, 0u64);
                let need = d.size.div_ceil(cluster).min(clusters);
                for run in &runs {
                    match run.lcn {
                        Some(l) => {
                            e.extents.push(Extent {
                                offset: l * cluster,
                                len: run.len * cluster,
                                sparse: false,
                            });
                            let n = run.len.min(need - used);
                            used += n;
                            // Clusters past the end of the volume are not there.
                            for c in l..(l + n).min(clusters) {
                                if allocated(c) != Some(true) {
                                    free += 1;
                                }
                            }
                        }
                        None => e.extents.push(Extent {
                            offset: 0,
                            len: run.len * cluster,
                            sparse: true,
                        }),
                    }
                }
                let mapped = runs
                    .iter()
                    .fold(0u64, |n, x| n.saturating_add(x.len * cluster));
                if mapped < d.size {
                    notes.push("part of the cluster map is missing; the tail will be cut short");
                }
                e.intact_percent = if r.in_use { 100 } else { percent(free, used) };
                e.chance = if bitmap.is_none() && !r.in_use {
                    Chance::Unknown
                } else {
                    Chance::from_percent(e.intact_percent)
                };
                if d.flags & 0x0001 != 0 {
                    notes.push("NTFS-compressed: raw clusters are recovered but not decompressed");
                    e.at_most_partial();
                }
                if d.flags & 0x4000 != 0 {
                    notes.push("EFS-encrypted: needs the owner's certificate to open");
                }
            }
            None if r.has_attr_list => {
                notes.push("data runs are in an attribute list that was not found");
            }
            None => {}
        }
        if !notes.is_empty() {
            e.note = Some(notes.join("; "));
        }
        out.push(e);
    }
    Ok((label, out))
}

/// Whether the record of a file or of a folder it is in is a later one.
fn later(recs: &HashMap<u64, Record>, r: &Record) -> bool {
    let mut r = r;
    for _ in 0..64 {
        if r.later {
            return true;
        }
        let up = r.best_name().map_or(ROOT, |n| n.parent);
        match recs.get(&up).filter(|_| up != ROOT) {
            Some(next) => r = next,
            None => break,
        }
    }
    false
}

fn folder_path(
    recs: &HashMap<u64, Record>,
    num: u64,
    want_seq: u16,
    cache: &mut HashMap<u64, String>,
    depth: usize,
) -> String {
    if num == ROOT {
        return String::new();
    }
    if let Some(p) = cache.get(&num) {
        return p.clone();
    }
    let Some(r) = recs.get(&num) else {
        return "/$Orphan".into();
    };
    // Deleting a record bumps its sequence number by one.
    let seq_ok = r.seq == want_seq || (!r.in_use && r.seq == want_seq.wrapping_add(1));
    if depth > 64 || !seq_ok || !r.is_dir {
        return "/$Orphan".into();
    }
    let Some(n) = r.best_name() else {
        return "/$Orphan".into();
    };
    let p = format!(
        "{}/{}",
        folder_path(recs, n.parent, n.parent_seq, cache, depth + 1),
        n.name
    );
    cache.insert(num, p.clone());
    p
}

fn volume_label(rec: &[u8]) -> Option<String> {
    let used = (le32(rec, 0x18) as usize).min(rec.len());
    let mut o = le16(rec, 0x14) as usize;
    while o + 16 <= used {
        let t = le32(rec, o);
        let len = le32(rec, o + 4) as usize;
        if t == 0xFFFF_FFFF || len < 16 || o + len > used {
            break;
        }
        if t == 0x60 && rec[o + 8] == 0 {
            let vl = le32(rec, o + 0x10) as usize;
            let vo = le16(rec, o + 0x14) as usize;
            return rec.get(o + vo..o + vo + vl).map(|v| utf16(&utf16_bytes(v)));
        }
        o += len;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runlist_decodes_relative_and_sparse() {
        // 0x21: 1-byte length, 2-byte offset. Run 1: 0x18 clusters at 0x5634.
        // Run 2: 0x11: 1-byte len 0x10, 1-byte offset -0x10 (0xF0).
        // Run 3: 0x01: sparse 0x08 clusters.
        let b = [0x21, 0x18, 0x34, 0x56, 0x11, 0x10, 0xF0, 0x01, 0x08, 0x00];
        let r = decode_runs(&b);
        assert_eq!(
            r,
            vec![
                Run {
                    lcn: Some(0x5634),
                    len: 0x18
                },
                Run {
                    lcn: Some(0x5624),
                    len: 0x10
                },
                Run { lcn: None, len: 8 },
            ]
        );
    }

    #[test]
    fn fixup_restores_sector_tails() {
        let mut rec = vec![0u8; 1024];
        rec[0..4].copy_from_slice(b"FILE");
        rec[4..6].copy_from_slice(&48u16.to_le_bytes()); // USA offset
        rec[6..8].copy_from_slice(&3u16.to_le_bytes()); // USN + 2 entries
        rec[48..50].copy_from_slice(&[0xAB, 0xCD]); // USN
        rec[50..52].copy_from_slice(&[1, 2]); // original tail of sector 1
        rec[52..54].copy_from_slice(&[3, 4]); // original tail of sector 2
        rec[510..512].copy_from_slice(&[0xAB, 0xCD]);
        rec[1022..1024].copy_from_slice(&[0xAB, 0xCD]);
        assert!(fixup(&mut rec));
        assert_eq!(&rec[510..512], &[1, 2]);
        assert_eq!(&rec[1022..1024], &[3, 4]);
        // A torn write (tail doesn't match the USN) is rejected.
        let mut torn = rec.clone();
        torn[48..50].copy_from_slice(&[0xAB, 0xCD]);
        torn[510..512].copy_from_slice(&[0, 0]);
        assert!(!fixup(&mut torn));
    }
}
