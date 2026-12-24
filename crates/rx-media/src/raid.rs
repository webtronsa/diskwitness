//! Rebuilds a RAID set from its member disks or their images. Read-only: the
//! array only exists in memory, as one more [`BlockSource`].
//!
//! Levels: linear, 0, 1, 4, 5, 6 and 10 (near-2). A missing or unreadable
//! member is filled in from the copies or parity on the others. Disk order and
//! layouts follow Linux md, which most NAS boxes use; the same parity
//! rotations cover the usual hardware controllers.
//!
//! An array can be saved as a small `.dwraid` text file listing its members.
//! [`crate::FileSource::open`] opens one like any disk image.

use crate::{BlockSource, FileSource, MediaError, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Level {
    #[serde(rename = "linear")]
    Linear,
    #[serde(rename = "0")]
    R0,
    #[serde(rename = "1")]
    R1,
    #[serde(rename = "4")]
    R4,
    #[serde(rename = "5")]
    R5,
    #[serde(rename = "6")]
    R6,
    #[serde(rename = "10")]
    R10,
}

impl Level {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s.trim().to_ascii_lowercase().as_str() {
            "linear" | "jbod" => Level::Linear,
            "0" => Level::R0,
            "1" => Level::R1,
            "4" => Level::R4,
            "5" => Level::R5,
            "6" => Level::R6,
            "10" => Level::R10,
            _ => return None,
        })
    }
    pub fn name(self) -> &'static str {
        match self {
            Level::Linear => "linear (JBOD)",
            Level::R0 => "RAID 0",
            Level::R1 => "RAID 1",
            Level::R4 => "RAID 4",
            Level::R5 => "RAID 5",
            Level::R6 => "RAID 6",
            Level::R10 => "RAID 10",
        }
    }
    pub fn min_members(self) -> usize {
        match self {
            Level::Linear | Level::R0 => 1,
            Level::R1 | Level::R10 => 2,
            Level::R4 | Level::R5 => 3,
            Level::R6 => 4,
        }
    }
}

/// How parity moves across the disks (RAID 5 and 6 only).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Layout {
    LeftAsymmetric,
    RightAsymmetric,
    /// The Linux default, also "backward dynamic".
    #[default]
    LeftSymmetric,
    RightSymmetric,
}

impl Layout {
    pub const ALL: [Layout; 4] = [
        Layout::LeftSymmetric,
        Layout::LeftAsymmetric,
        Layout::RightSymmetric,
        Layout::RightAsymmetric,
    ];
    pub fn name(self) -> &'static str {
        match self {
            Layout::LeftAsymmetric => "left-asymmetric",
            Layout::RightAsymmetric => "right-asymmetric",
            Layout::LeftSymmetric => "left-symmetric",
            Layout::RightSymmetric => "right-symmetric",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|l| l.name() == s)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemberConfig {
    pub path: PathBuf,
    /// Where the array's data starts on this disk, in bytes.
    #[serde(default)]
    pub offset: u64,
    /// Bytes this member contributes.
    pub size: u64,
}

/// Contents of a `.dwraid` file. `null` members are missing disks.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RaidConfig {
    /// Format version, and the marker that identifies the file.
    pub diskwitness_raid: u32,
    pub level: Level,
    /// Chunk ("stripe unit") size in bytes.
    pub chunk: u64,
    #[serde(default)]
    pub layout: Layout,
    pub members: Vec<Option<MemberConfig>>,
}

const MARKER: &[u8] = b"\"diskwitness_raid\"";
const MAX_CONFIG: u64 = 256 << 10;

fn bad(msg: impl Into<String>) -> MediaError {
    MediaError::Io {
        offset: 0,
        source: std::io::Error::new(std::io::ErrorKind::InvalidData, msg.into()),
    }
}

/// Is this file a saved array description?
pub fn is_config(path: &Path) -> bool {
    use std::io::Read;
    if !std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() <= MAX_CONFIG) {
        return false;
    }
    let mut b = Vec::new();
    std::fs::File::open(path)
        .and_then(|f| f.take(64).read_to_end(&mut b))
        .is_ok()
        && b.windows(MARKER.len()).any(|w| w == MARKER)
}

impl RaidConfig {
    /// Read a `.dwraid` file. Relative member paths are relative to it.
    pub fn load(path: &Path) -> Result<Self> {
        let text =
            std::fs::read_to_string(path).map_err(|source| MediaError::Io { offset: 0, source })?;
        let mut c: RaidConfig =
            serde_json::from_str(&text).map_err(|e| bad(format!("damaged .dwraid file: {e}")))?;
        if c.diskwitness_raid != 1 {
            return Err(bad("this .dwraid file was made by a newer DiskWitness"));
        }
        let dir = path.parent().unwrap_or(Path::new("."));
        for m in c.members.iter_mut().flatten() {
            if m.path.is_relative() {
                m.path = dir.join(&m.path);
            }
        }
        Ok(c)
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        std::fs::write(path, serde_json::to_string_pretty(self)?)
    }

    pub fn open(&self) -> Result<RaidSource> {
        let mut members = Vec::new();
        for m in &self.members {
            members.push(match m {
                None => None,
                Some(m) => {
                    if is_config(&m.path) {
                        return Err(bad("an array cannot be a member of another array yet"));
                    }
                    Some(Member {
                        src: Arc::new(FileSource::open_raw(&m.path)?),
                        offset: m.offset,
                        size: m.size,
                    })
                }
            });
        }
        RaidSource::new(self.level, self.chunk, self.layout, members)
    }
}

#[derive(Clone)]
pub struct Member {
    pub src: Arc<dyn BlockSource>,
    pub offset: u64,
    pub size: u64,
}

pub struct RaidSource {
    level: Level,
    chunk: u64,
    layout: Layout,
    members: Vec<Option<Member>>,
    /// Bytes used on every member (not linear).
    member_size: u64,
    size: u64,
}

/// Which disk does what in one stripe.
struct Stripe {
    p: usize,
    q: Option<usize>,
    /// Data disks in logical order.
    data: Vec<usize>,
}

impl RaidSource {
    pub fn new(
        level: Level,
        chunk: u64,
        layout: Layout,
        members: Vec<Option<Member>>,
    ) -> Result<Self> {
        let n = members.len();
        if n < level.min_members() || n > 255 {
            return Err(bad(format!(
                "{} needs at least {} disks, counting missing ones",
                level.name(),
                level.min_members()
            )));
        }
        for m in members.iter().flatten() {
            if m.offset.saturating_add(m.size) > m.src.size() {
                return Err(bad(format!(
                    "{} is smaller than the array expects",
                    m.src.describe()
                )));
            }
        }
        let striped = !matches!(level, Level::Linear | Level::R1);
        if striped && (!(512..=64 << 20).contains(&chunk) || !chunk.is_multiple_of(512)) {
            return Err(bad("the chunk size must be between 512 bytes and 64 MiB"));
        }
        let missing = members.iter().filter(|m| m.is_none()).count();
        let survives = match level {
            Level::Linear | Level::R0 => missing == 0,
            Level::R1 => missing < n,
            Level::R4 | Level::R5 => missing <= 1,
            Level::R6 => missing <= 2,
            // Every pair of neighbours must keep one disk. With an even count
            // the pairs are fixed; with an odd count every neighbour is a pair.
            Level::R10 => (0..n)
                .step_by(if n.is_multiple_of(2) { 2 } else { 1 })
                .all(|i| members[i].is_some() || members[(i + 1) % n].is_some()),
        };
        if !survives {
            return Err(bad(format!(
                "too many disks are missing to rebuild this {}",
                level.name()
            )));
        }
        let least = members.iter().flatten().map(|m| m.size).min().unwrap_or(0);
        let member_size = if striped {
            least - least % chunk
        } else {
            least
        };
        let size = match level {
            Level::Linear => members.iter().flatten().map(|m| m.size).sum(),
            Level::R0 => member_size * n as u64,
            Level::R1 => member_size,
            Level::R4 | Level::R5 => member_size * (n as u64 - 1),
            Level::R6 => member_size * (n as u64 - 2),
            Level::R10 => member_size / chunk * n as u64 / 2 * chunk,
        };
        if size == 0 {
            return Err(bad("the array has no data area"));
        }
        Ok(Self {
            level,
            chunk,
            layout,
            members,
            member_size,
            size,
        })
    }

    fn stripe(&self, s: u64) -> Stripe {
        let n = self.members.len();
        let r = (s % n as u64) as usize;
        if self.level == Level::R4 {
            return Stripe {
                p: n - 1,
                q: None,
                data: (0..n - 1).collect(),
            };
        }
        let p = match self.layout {
            Layout::LeftAsymmetric | Layout::LeftSymmetric => n - 1 - r,
            Layout::RightAsymmetric | Layout::RightSymmetric => r,
        };
        let q = (self.level == Level::R6).then_some((p + 1) % n);
        let parity = if q.is_some() { 2 } else { 1 };
        let data = match self.layout {
            Layout::LeftSymmetric | Layout::RightSymmetric => {
                (0..n - parity).map(|d| (p + parity + d) % n).collect()
            }
            _ => (0..n).filter(|&d| d != p && Some(d) != q).collect(),
        };
        Stripe { p, q, data }
    }

    fn member(&self, d: usize, at: u64, buf: &mut [u8]) -> Result<()> {
        let m = self.members[d]
            .as_ref()
            .ok_or_else(|| bad("this disk of the array is missing"))?;
        m.src.read_at(m.offset + at, buf)
    }

    fn column(&self, d: usize, at: u64, len: usize) -> Option<Vec<u8>> {
        let mut v = vec![0; len];
        self.member(d, at, &mut v).ok().map(|_| v)
    }

    /// Work out what disk `want` held at `at` from the rest of the stripe.
    fn rebuild(&self, st: &Stripe, want: usize, at: u64, buf: &mut [u8]) -> Result<()> {
        let len = buf.len();
        let fail = || {
            bad(format!(
                "too few readable disks to rebuild the data at {at} on disk {}",
                want + 1
            ))
        };
        let n = self.members.len();
        // Data disks in the order Q's coefficients use: from the disk after Q.
        let order: Vec<usize> = match st.q {
            Some(q) => (1..=n)
                .map(|i| (q + i) % n)
                .filter(|&d| d != q && d != st.p)
                .collect(),
            None => st.data.clone(),
        };
        let mut p = self.column(st.p, at, len);
        let mut other = None; // a second lost data disk
        let mut q = st.q.and_then(|q| self.column(q, at, len));
        for (slot, &d) in order.iter().enumerate() {
            if d == want {
                continue;
            }
            let Some(col) = self.column(d, at, len) else {
                if other.replace(slot).is_some() {
                    return Err(fail());
                }
                continue;
            };
            if let Some(p) = &mut p {
                xor(p, &col);
            }
            if let Some(q) = &mut q {
                let g = gf_exp(slot);
                q.iter_mut()
                    .zip(&col)
                    .for_each(|(q, c)| *q ^= gf_mul(g, *c));
            }
        }
        let x = order.iter().position(|&d| d == want).ok_or_else(fail)?;
        match (p, q, other) {
            (Some(p), _, None) => buf.copy_from_slice(&p),
            (None, Some(q), None) => {
                let k = gf_inv(gf_exp(x));
                buf.iter_mut().zip(&q).for_each(|(b, q)| *b = gf_mul(k, *q));
            }
            (Some(p), Some(q), Some(y)) => {
                let (gx, gy) = (gf_exp(x), gf_exp(y));
                let k = gf_inv(gx ^ gy);
                for ((b, p), q) in buf.iter_mut().zip(&p).zip(&q) {
                    *b = gf_mul(k, gf_mul(gy, *p) ^ q);
                }
            }
            _ => return Err(fail()),
        }
        Ok(())
    }

    fn read_chunk(&self, chunk: u64, within: u64, buf: &mut [u8]) -> Result<()> {
        let n = self.members.len() as u64;
        match self.level {
            Level::R0 => self.member((chunk % n) as usize, chunk / n * self.chunk + within, buf),
            Level::R10 => {
                let first = chunk * 2;
                let mut last = Ok(());
                for c in [first, first + 1] {
                    last = self.member((c % n) as usize, c / n * self.chunk + within, buf);
                    if last.is_ok() {
                        break;
                    }
                }
                last
            }
            _ => {
                let width = if self.level == Level::R6 {
                    n - 2
                } else {
                    n - 1
                };
                let s = chunk / width;
                let st = self.stripe(s);
                let d = st.data[(chunk % width) as usize];
                let at = s * self.chunk + within;
                self.member(d, at, buf)
                    .or_else(|_| self.rebuild(&st, d, at, buf))
            }
        }
    }

    /// Share of sampled stripes whose parity (or mirror copy) agrees, ignoring
    /// empty areas. `None` when there is nothing to compare.
    pub fn consistency(&self, samples: u64) -> Option<f64> {
        if self.members.iter().any(Option::is_none)
            || matches!(self.level, Level::Linear | Level::R0)
        {
            return None;
        }
        let n = self.members.len();
        // One sector, so a sample never crosses from one stripe into the next.
        let len = 512.min(self.member_size) as usize;
        let steps = self.member_size / len as u64;
        let (mut good, mut seen) = (0u64, 0u64);
        for i in 0..samples.min(steps) {
            let at = (steps * i / samples.min(steps)) * len as u64;
            let Some(cols) = (0..n)
                .map(|d| self.column(d, at, len))
                .collect::<Option<Vec<_>>>()
            else {
                continue;
            };
            if cols.iter().all(|c| c.iter().all(|&b| b == 0)) {
                continue;
            }
            seen += 1;
            good += match self.level {
                Level::R1 => cols.iter().all(|c| *c == cols[0]),
                Level::R10 if n.is_multiple_of(2) => {
                    cols.as_chunks::<2>().0.iter().all(|c| c[0] == c[1])
                }
                Level::R10 => false,
                Level::R6 => {
                    let st = self.stripe(at / self.chunk);
                    let mut sum = cols[st.p].clone();
                    st.data.iter().for_each(|&d| xor(&mut sum, &cols[d]));
                    sum.iter().all(|&b| b == 0)
                }
                _ => {
                    let mut sum = vec![0; len];
                    cols.iter().for_each(|c| xor(&mut sum, c));
                    sum.iter().all(|&b| b == 0)
                }
            } as u64;
        }
        (seen > 0).then_some(good as f64 / seen as f64)
    }
}

impl BlockSource for RaidSource {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        if offset
            .checked_add(buf.len() as u64)
            .is_none_or(|e| e > self.size)
        {
            return Err(MediaError::OutOfRange {
                offset,
                len: buf.len(),
                size: self.size,
            });
        }
        if self.level == Level::R1 {
            let mut last = Err(bad("no readable disk in the mirror"));
            for d in 0..self.members.len() {
                last = self.member(d, offset, buf);
                if last.is_ok() {
                    break;
                }
            }
            return last;
        }
        let mut at = offset;
        let mut rest = buf;
        while !rest.is_empty() {
            let n;
            if self.level == Level::Linear {
                let (mut d, mut o) = (0, at);
                while let Some(m) = self.members[d].as_ref().filter(|m| o >= m.size) {
                    o -= m.size;
                    d += 1;
                }
                let left = self.members[d].as_ref().map_or(0, |m| m.size - o);
                n = (rest.len() as u64).min(left) as usize;
                self.member(d, o, &mut rest[..n])?;
            } else {
                let within = at % self.chunk;
                n = (rest.len() as u64).min(self.chunk - within) as usize;
                self.read_chunk(at / self.chunk, within, &mut rest[..n])?;
            }
            at += n as u64;
            rest = &mut rest[n..];
        }
        Ok(())
    }

    fn describe(&self) -> String {
        format!("{} of {} disks", self.level.name(), self.members.len())
    }
}

fn xor(a: &mut [u8], b: &[u8]) {
    a.iter_mut().zip(b).for_each(|(a, b)| *a ^= b);
}

// GF(2^8) with polynomial 0x11D, as RAID 6 uses.
const GF: ([u8; 256], [u8; 256]) = {
    let (mut exp, mut log) = ([0u8; 256], [0u8; 256]);
    let mut x = 1u16;
    let mut i = 0;
    while i < 255 {
        exp[i] = x as u8;
        log[x as usize] = i as u8;
        x <<= 1;
        if x > 255 {
            x ^= 0x11D;
        }
        i += 1;
    }
    exp[255] = exp[0];
    (exp, log)
};
fn gf_exp(n: usize) -> u8 {
    GF.0[n % 255]
}
fn gf_mul(a: u8, b: u8) -> u8 {
    if a == 0 || b == 0 {
        return 0;
    }
    GF.0[(GF.1[a as usize] as usize + GF.1[b as usize] as usize) % 255]
}
fn gf_inv(a: u8) -> u8 {
    GF.0[(255 - GF.1[a as usize] as usize) % 255]
}

// ------------------------------------------------- Linux md superblocks

/// What a Linux software-RAID superblock says about the disk it is on.
#[derive(Debug, Clone, Serialize)]
pub struct MdInfo {
    pub set_id: String,
    pub name: String,
    pub version: &'static str,
    pub level: Level,
    pub layout: Layout,
    pub chunk: u64,
    pub disks: usize,
    /// Position in the array; `None` for spares and failed disks.
    pub role: Option<usize>,
    /// Where data starts, relative to the start of the disk or partition.
    pub data_offset: u64,
    pub data_size: u64,
    pub events: u64,
    /// Added to the array but its rebuild never finished.
    pub rebuilding: bool,
}

const MD_MAGIC: u32 = 0xA92B_4EFC;

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn u64_at(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

fn md_level(level: u32, layout: u32) -> std::result::Result<(Level, Layout), String> {
    let lay = |l| match l {
        0 => Ok(Layout::LeftAsymmetric),
        1 => Ok(Layout::RightAsymmetric),
        2 => Ok(Layout::LeftSymmetric),
        3 => Ok(Layout::RightSymmetric),
        _ => Err(format!("parity layout {l} is not supported yet")),
    };
    Ok(match level as i32 {
        -1 => (Level::Linear, Layout::default()),
        0 => (Level::R0, Layout::default()),
        1 => (Level::R1, Layout::default()),
        4 => (Level::R4, Layout::default()),
        5 if layout == 5 => (Level::R4, Layout::default()),
        5 => (Level::R5, lay(layout)?),
        6 => (Level::R6, lay(layout)?),
        10 if layout & 0xFFFF == 0x102 => (Level::R10, Layout::default()),
        10 => {
            return Err("this RAID 10 layout (far, offset or 3 copies) is not supported yet".into())
        }
        l => return Err(format!("RAID level {l} is not supported")),
    })
}

/// Look for a Linux md superblock on a disk or partition (`start`, `len`).
/// `Some(Err)` means there is one, but the array cannot be rebuilt.
pub fn read_md(
    src: &dyn BlockSource,
    start: u64,
    len: u64,
) -> Option<std::result::Result<MdInfo, String>> {
    let end = start + len;
    let v10 = ((len / 512).checked_sub(16)? & !7) * 512;
    for (at, version) in [(4096, "1.2"), (0, "1.1"), (v10, "1.0")] {
        let Ok(b) = src.read_vec(
            start + at,
            4096.min(end.saturating_sub(start + at)) as usize,
        ) else {
            continue;
        };
        if b.len() < 256 || u32_at(&b, 0) != MD_MAGIC || u32_at(&b, 4) != 1 {
            continue;
        }
        let max_dev = u32_at(&b, 220) as usize;
        let Some(whole) = b.get(..256 + max_dev * 2) else {
            continue;
        };
        let mut sum = 0u64;
        let (words, tail) = whole.as_chunks::<4>();
        for (i, w) in words.iter().enumerate() {
            if i != 54 {
                sum += u32::from_le_bytes(*w) as u64;
            }
        }
        if let [a, b] = tail {
            sum += u16::from_le_bytes([*a, *b]) as u64;
        }
        let sum = (sum & 0xFFFF_FFFF) + (sum >> 32);
        if sum as u32 != u32_at(&b, 216) || u64_at(&b, 144) * 512 != at {
            continue;
        }
        let features = u32_at(&b, 8);
        if features & 4 != 0 {
            return Some(Err("this array was being reshaped (grown or changed) when it stopped; that is not supported yet".into()));
        }
        let (level, layout) = match md_level(u32_at(&b, 72), u32_at(&b, 76)) {
            Ok(v) => v,
            Err(e) => return Some(Err(e)),
        };
        let dev = u32_at(&b, 160) as usize;
        let role = whole
            .get(256 + dev * 2..258 + dev * 2)
            .map(|r| u16::from_le_bytes([r[0], r[1]]) as usize);
        let disks = u32_at(&b, 92) as usize;
        let data_size = match u64_at(&b, 80) {
            // RAID 0 and linear use all of each disk.
            0 => u64_at(&b, 136),
            n if matches!(level, Level::R0 | Level::Linear) => u64_at(&b, 136).max(n),
            n => n,
        };
        let name = String::from_utf8_lossy(&b[32..64]);
        return Some(Ok(MdInfo {
            set_id: b[16..32].iter().map(|b| format!("{b:02x}")).collect(),
            name: name.trim_end_matches('\0').to_string(),
            version,
            level,
            layout,
            chunk: u32_at(&b, 88) as u64 * 512,
            disks,
            role: role.filter(|&r| r < disks),
            data_offset: u64_at(&b, 128) * 512,
            data_size: data_size * 512,
            events: u64_at(&b, 200),
            rebuilding: features & 2 != 0,
        }));
    }
    // Version 0.90, still used by older NAS boxes.
    let at = (len & !0xFFFF).checked_sub(0x10000)?;
    let b = src.read_vec(start + at, 4096).ok()?;
    if b.len() < 4096 || u32_at(&b, 0) != MD_MAGIC || u32_at(&b, 4) != 0 || u32_at(&b, 8) != 90 {
        return None;
    }
    let w = |i: usize| u32_at(&b, i * 4);
    let mut sum = 0u64;
    for i in 0..1024 {
        if i != 38 {
            sum += w(i) as u64;
        }
    }
    if ((sum & 0xFFFF_FFFF) + (sum >> 32)) as u32 != w(38) {
        return None;
    }
    let (level, layout) = match md_level(w(7), w(64)) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let disks = w(10) as usize;
    // this_disk: number, major, minor, raid_disk, state (active = 2, sync = 4)
    let role = (w(992 + 4) & 6 == 6).then_some(w(992 + 3) as usize);
    let whole = matches!(level, Level::R0 | Level::Linear);
    Some(Ok(MdInfo {
        set_id: [w(5), w(13), w(14), w(15)]
            .iter()
            .map(|x| format!("{x:08x}"))
            .collect(),
        name: String::new(),
        version: "0.90",
        level,
        layout,
        chunk: w(65) as u64,
        disks,
        role: role.filter(|&r| r < disks),
        data_offset: 0,
        data_size: if whole { at } else { w(8) as u64 * 1024 },
        events: (w(40) as u64) << 32 | w(39) as u64,
        rebuilding: false,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MemSource;

    fn noise(n: usize) -> Vec<u8> {
        let mut x = 0x0123_4567_89AB_CDEF_u64;
        (0..n)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x as u8
            })
            .collect()
    }

    /// Split `data` over `n` disks the way the array would.
    fn split(level: Level, layout: Layout, chunk: usize, n: usize, data: &[u8]) -> Vec<Vec<u8>> {
        let shell = RaidSource {
            level,
            chunk: chunk as u64,
            layout,
            members: vec![None; n],
            member_size: 0,
            size: 0,
        };
        let mut disks = vec![Vec::new(); n];
        let width = if level == Level::R6 { n - 2 } else { n - 1 };
        for (s, row) in data.chunks(chunk * width).enumerate() {
            let st = shell.stripe(s as u64);
            let mut cols = vec![vec![0u8; chunk]; n];
            for (i, c) in row.chunks(chunk).enumerate() {
                cols[st.data[i]].copy_from_slice(c);
            }
            for &d in &st.data {
                let c = cols[d].clone();
                xor(&mut cols[st.p], &c);
            }
            if let Some(q) = st.q {
                let order = (1..=n)
                    .map(|i| (q + i) % n)
                    .filter(|&d| d != q && d != st.p);
                for (slot, d) in order.enumerate() {
                    for i in 0..chunk {
                        cols[q][i] ^= gf_mul(gf_exp(slot), cols[d][i]);
                    }
                }
            }
            for (d, c) in disks.iter_mut().zip(cols) {
                d.extend(c);
            }
        }
        disks
    }

    fn members(disks: &[Vec<u8>], lost: &[usize]) -> Vec<Option<Member>> {
        disks
            .iter()
            .enumerate()
            .map(|(i, d)| {
                (!lost.contains(&i)).then(|| Member {
                    src: Arc::new(MemSource {
                        name: format!("disk{i}"),
                        data: d.clone(),
                    }),
                    offset: 0,
                    size: d.len() as u64,
                })
            })
            .collect()
    }

    #[test]
    fn parity_levels_survive_every_allowed_loss() {
        let (chunk, n) = (1024, 5);
        for level in [Level::R4, Level::R5, Level::R6] {
            let width = if level == Level::R6 { n - 2 } else { n - 1 };
            let data = noise(chunk * width * 11);
            for layout in Layout::ALL {
                let disks = split(level, layout, chunk, n, &data);
                let mut losses: Vec<Vec<usize>> = vec![vec![]];
                losses.extend((0..n).map(|a| vec![a]));
                if level == Level::R6 {
                    losses.extend((0..n).flat_map(|a| (a + 1..n).map(move |b| vec![a, b])));
                }
                for lost in losses {
                    let r = RaidSource::new(level, chunk as u64, layout, members(&disks, &lost))
                        .unwrap();
                    assert_eq!(
                        r.read_vec(0, data.len()).unwrap(),
                        data,
                        "{level:?} {layout:?} without {lost:?}"
                    );
                    assert_eq!(r.read_vec(1500, 3000).unwrap(), data[1500..4500]);
                }
                let r = RaidSource::new(level, chunk as u64, layout, members(&disks, &[])).unwrap();
                assert_eq!(r.consistency(16), Some(1.0));
            }
        }
    }

    #[test]
    fn too_many_missing_disks_are_refused() {
        let d = vec![noise(4096); 4];
        let make =
            |l, lost: &[usize]| RaidSource::new(l, 512, Layout::default(), members(&d, lost));
        assert!(make(Level::R0, &[1]).is_err());
        assert!(make(Level::R5, &[0, 1]).is_err());
        assert!(make(Level::R6, &[0, 1, 2]).is_err());
        assert!(make(Level::R10, &[0, 1]).is_err());
        assert!(make(Level::R10, &[1, 2]).is_ok());
        assert!(make(Level::R1, &[0, 1, 2]).is_ok());
    }

    #[test]
    fn stripes_mirrors_and_linear() {
        let data = noise(512 * 12);
        let pick = |f: &dyn Fn(usize) -> bool| -> Vec<u8> {
            data.chunks(512)
                .enumerate()
                .filter(|(i, _)| f(*i))
                .flat_map(|(_, c)| c.to_vec())
                .collect()
        };
        let d: Vec<_> = (0..3).map(|k| pick(&|i| i % 3 == k)).collect();
        let r = RaidSource::new(Level::R0, 512, Layout::default(), members(&d, &[])).unwrap();
        assert_eq!(r.read_vec(0, data.len()).unwrap(), data);
        let (a, b) = (pick(&|i| i % 2 == 0), pick(&|i| i % 2 == 1));
        let d = vec![a.clone(), a, b.clone(), b];
        let r = RaidSource::new(Level::R10, 512, Layout::default(), members(&d, &[0, 3])).unwrap();
        assert_eq!(r.read_vec(0, data.len()).unwrap(), data);
        let d = vec![data[..1000].to_vec(), data[1000..].to_vec()];
        let r = RaidSource::new(Level::Linear, 0, Layout::default(), members(&d, &[])).unwrap();
        assert_eq!(r.read_vec(0, data.len()).unwrap(), data);
    }

    #[test]
    fn saved_array_opens_like_an_image() {
        let dir = tempfile::tempdir().unwrap();
        let data = noise(1024 * 8);
        let disks = split(Level::R5, Layout::LeftSymmetric, 1024, 3, &data);
        for (i, d) in disks.iter().enumerate() {
            std::fs::write(dir.path().join(format!("{i}.img")), d).unwrap();
        }
        let m = |i: usize| {
            Some(MemberConfig {
                path: format!("{i}.img").into(),
                offset: 0,
                size: disks[i].len() as u64,
            })
        };
        let c = RaidConfig {
            diskwitness_raid: 1,
            level: Level::R5,
            chunk: 1024,
            layout: Layout::LeftSymmetric,
            members: vec![m(0), None, m(2)],
        };
        let p = dir.path().join("set.dwraid");
        c.save(&p).unwrap();
        let s = FileSource::open(&p).unwrap();
        assert_eq!(s.read_vec(0, data.len()).unwrap(), data);
        assert!(!is_config(&dir.path().join("0.img")));
    }
}
