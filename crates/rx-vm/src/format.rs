//! Writers for growing virtual disks: VMDK (VMware), VDI (VirtualBox), VHDX
//! and VHD (Hyper-V). Blocks that hold only zeros take no space. The headers
//! are written last, so an unfinished file is never mistaken for a disk.

use anyhow::{bail, ensure, Context, Result};
use rx_media::vdisk::crc32c;
use serde::Serialize;
use std::fs::File;
use std::hash::{BuildHasher, Hasher};
use std::io::{BufWriter, Seek, SeekFrom, Write};

pub const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    Vmdk,
    Vdi,
    Vhdx,
    Vhd,
}

impl Format {
    pub const ALL: [Format; 4] = [Format::Vmdk, Format::Vdi, Format::Vhdx, Format::Vhd];

    /// Also the ending of the file name.
    pub fn name(self) -> &'static str {
        match self {
            Format::Vmdk => "vmdk",
            Format::Vdi => "vdi",
            Format::Vhdx => "vhdx",
            Format::Vhd => "vhd",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|f| f.name().eq_ignore_ascii_case(s))
    }

    /// The largest disk this kind of file can hold.
    pub fn max_disk(self) -> u64 {
        match self {
            Format::Vmdk | Format::Vhd => 2040 * GIB,
            Format::Vdi | Format::Vhdx => 64 << 40,
        }
    }
}

fn mix() -> u64 {
    // The standard library seeds this from the system's random numbers.
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(std::time::UNIX_EPOCH.elapsed().map_or(0, |d| d.as_nanos()));
    h.finish()
}

/// A random identifier (UUID version 4).
pub fn new_id() -> [u8; 16] {
    let mut b = [0; 16];
    b[..8].copy_from_slice(&mix().to_le_bytes());
    b[8..].copy_from_slice(&mix().to_le_bytes());
    b[6] = b[6] & 0x0F | 0x40;
    b[8] = b[8] & 0x3F | 0x80;
    b
}

pub fn id_text(b: &[u8; 16]) -> String {
    let h = hex::encode(b);
    let (a, b, c, d, e) = (&h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..]);
    format!("{a}-{b}-{c}-{d}-{e}")
}

/// A GUID as Microsoft stores it: the first three parts the other way round.
pub fn guid(s: &str) -> [u8; 16] {
    let mut b = [0; 16];
    let _ = hex::decode_to_slice(s.replace('-', ""), &mut b);
    b[..4].reverse();
    b[4..6].reverse();
    b[6..8].reverse();
    b
}

/// Put `v` into `b` at `at`.
pub fn put(b: &mut [u8], at: usize, v: &[u8]) {
    b[at..at + v.len()].copy_from_slice(v);
}

fn is_zero(b: &[u8]) -> bool {
    b.chunks(4096).all(|c| c.iter().fold(0, |a, &x| a | x) == 0)
}

/// Where things are in the file.
struct Plan {
    /// Bytes of the disk in one block.
    block: u64,
    /// Bytes in the file before each block's data.
    lead: u64,
    tables: u64,
    /// Where the first block starts.
    data: u64,
}

const VMDK_TEXT: u64 = 20;

/// Sectors of one grain directory with its tables, and how many tables.
fn vmdk_tables(size: u64) -> (u64, u64) {
    let tables = size.div_ceil(512 * (64 << 10));
    let dir = (tables * 4).div_ceil(512);
    (dir + tables * 4, tables)
}

fn plan(format: Format, size: u64) -> Plan {
    let of = |block: u64, lead, tables, bytes: u64, align| Plan {
        block,
        lead,
        tables,
        data: (tables + bytes).next_multiple_of(align),
    };
    match format {
        Format::Vmdk => {
            let bytes = 2 * vmdk_tables(size).0 * 512;
            of(64 << 10, 0, (1 + VMDK_TEXT) * 512, bytes, 64 << 10)
        }
        Format::Vdi => of(MIB, 0, MIB, size.div_ceil(MIB) * 4, MIB),
        Format::Vhdx => {
            // Small blocks leave out more zeros; the table must stay small.
            let mut block = MIB;
            while size / block > 1 << 22 {
                block *= 2;
            }
            let n = size.div_ceil(block);
            // Room for the bitmap entries that lie between the others.
            of(block, 0, 3 * MIB, (n + n / 8 + 1) * 8, MIB)
        }
        Format::Vhd => of(2 * MIB, 512, 1536, size.div_ceil(2 * MIB) * 4, 512),
    }
}

/// The size of the file if no block can be left out.
pub fn largest_file(format: Format, size: u64) -> u64 {
    let p = plan(format, size);
    p.data + size.div_ceil(p.block) * (p.block + p.lead) + 512
}

pub struct Writer {
    f: File,
    format: Format,
    size: u64,
    sector: u32,
    plan: Plan,
    /// For each block of the disk its place in the file, counted from 1.
    map: Vec<u32>,
    used: u32,
    /// The largest file the destination can hold.
    limit: u64,
}

impl Writer {
    /// `size` is that of the disk. `sector` is 512, or 4096 for VHDX.
    pub fn new(f: File, format: Format, size: u64, sector: u32, limit: u64) -> Result<Self> {
        ensure!(size > 0, "the disk is empty");
        ensure!(
            size.is_multiple_of(sector as u64),
            "the disk size is not a whole number of sectors"
        );
        ensure!(
            sector == 512 || sector == 4096 && format == Format::Vhdx,
            "only VHDX can hold a disk with sectors of 4096 bytes"
        );
        ensure!(
            size <= format.max_disk(),
            "a {} file cannot hold a disk of this size; use VHDX or VDI",
            format.name().to_uppercase()
        );
        let plan = plan(format, size);
        Ok(Writer {
            map: vec![0; size.div_ceil(plan.block) as usize],
            f,
            format,
            size,
            sector,
            plan,
            used: 0,
            limit,
        })
    }

    fn at(&self, slot: u32) -> u64 {
        self.plan.data + (slot as u64 - 1) * (self.plan.block + self.plan.lead)
    }

    fn write(&mut self, at: u64, b: &[u8]) -> Result<()> {
        self.f.seek(SeekFrom::Start(at))?;
        self.f.write_all(b)?;
        Ok(())
    }

    /// Store `data`, which belongs at `off` on the disk.
    pub fn put(&mut self, mut off: u64, mut data: &[u8]) -> Result<()> {
        ensure!(
            off + data.len() as u64 <= self.size,
            "write past the end of the disk"
        );
        while !data.is_empty() {
            let inside = off % self.plan.block;
            let n = (self.plan.block - inside).min(data.len() as u64);
            let (now, rest) = data.split_at(n as usize);
            if !is_zero(now) {
                let i = (off / self.plan.block) as usize;
                if self.map[i] == 0 {
                    let end = self.at(self.used + 2);
                    if end + 512 > self.limit {
                        bail!(crate::place::TOO_BIG);
                    }
                    self.used += 1;
                    self.map[i] = self.used;
                    if self.plan.lead > 0 {
                        // All sectors of the block are in use.
                        self.write(self.at(self.used), &[0xFF; 512])?;
                    }
                }
                let at = self.at(self.map[i]) + self.plan.lead + inside;
                self.write(at, now)?;
            }
            off += n;
            data = rest;
        }
        Ok(())
    }

    /// Write the headers. Returns the size of the file. `name` is the file's.
    pub fn finish(mut self, name: &str) -> Result<u64> {
        // Parts of blocks that were skipped read as zeros.
        let end = self.at(self.used + 1);
        self.f.set_len(end)?;
        match self.format {
            Format::Vmdk => self.vmdk(name)?,
            Format::Vdi => self.vdi()?,
            Format::Vhdx => self.vhdx()?,
            Format::Vhd => self.vhd(end)?,
        }
        self.f
            .sync_all()
            .context("the file could not be written completely")?;
        Ok(self.f.metadata()?.len())
    }

    /// The block table, one entry after the other.
    fn table(&mut self, at: u64, entry: impl Fn(&Self, usize, &mut Vec<u8>)) -> Result<()> {
        self.f.seek(SeekFrom::Start(at))?;
        let mut out = BufWriter::new(&self.f);
        let mut b = Vec::new();
        for i in 0..self.map.len() {
            b.clear();
            entry(self, i, &mut b);
            out.write_all(&b)?;
        }
        out.flush()?;
        Ok(())
    }

    fn vmdk(&mut self, name: &str) -> Result<()> {
        ensure!(
            !name.contains(['"', '\n', '\r']),
            "the file name holds a character that VMDK files cannot use"
        );
        let sectors = self.size / 512;
        let (each, tables) = vmdk_tables(self.size);
        let first = 1 + VMDK_TEXT;
        for dir in [first, first + each] {
            let start = dir + (tables * 4).div_ceil(512);
            let list: Vec<u8> = (0..tables)
                .flat_map(|i| ((start + i * 4) as u32).to_le_bytes())
                .collect();
            self.write(dir * 512, &list)?;
            self.table(start * 512, |w, i, b| {
                let s = w.map[i];
                let at = if s == 0 { 0 } else { w.at(s) / 512 };
                b.extend((at as u32).to_le_bytes())
            })?;
        }

        // Neither all ones nor all ones but the last: those mean "none".
        let cid = mix() as u32 & 0x7FFF_FFFF;
        let none = id_text(&[0; 16]);
        let text = format!(
            "# Disk DescriptorFile\nversion=1\nencoding=\"UTF-8\"\nCID={cid:08x}\nparentCID=ffffffff\n\
             createType=\"monolithicSparse\"\n\n# Extent description\nRW {sectors} SPARSE \"{name}\"\n\n\
             # The Disk Data Base\n#DDB\n\nddb.virtualHWVersion = \"8\"\nddb.adapterType = \"lsilogic\"\n\
             ddb.geometry.cylinders = \"{}\"\nddb.geometry.heads = \"255\"\nddb.geometry.sectors = \"63\"\n\
             ddb.uuid.image=\"{}\"\nddb.uuid.modification=\"{}\"\n\
             ddb.uuid.parent=\"{none}\"\nddb.uuid.parentmodification=\"{none}\"\n",
            (sectors / (255 * 63)).clamp(1, 65535),
            id_text(&new_id()),
            id_text(&new_id()),
        );
        ensure!(
            text.len() as u64 <= VMDK_TEXT * 512,
            "the file name is too long"
        );
        self.write(512, text.as_bytes())?;

        let mut h = [0; 512];
        put(&mut h, 0, b"KDMV");
        put(&mut h, 4, &1u32.to_le_bytes());
        // Bit 0: the line-end check below is valid. Bit 1: two sets of tables.
        put(&mut h, 8, &3u32.to_le_bytes());
        for (at, v) in [
            (12, sectors),
            (20, self.plan.block / 512),
            (28, 1),
            (36, VMDK_TEXT),
            (48, first),
            (56, first + each),
            (64, self.plan.data / 512),
        ] {
            put(&mut h, at, &v.to_le_bytes());
        }
        put(&mut h, 44, &512u32.to_le_bytes());
        put(&mut h, 73, b"\n \r\n");
        self.write(0, &h)
    }

    fn vdi(&mut self) -> Result<()> {
        self.table(self.plan.tables, |w, i, b| {
            b.extend(w.map[i].wrapping_sub(1).to_le_bytes())
        })?;
        let mut h = [0; 512];
        put(&mut h, 0, b"<<< Oracle VM VirtualBox Disk Image >>>\n");
        for (at, v) in [
            (64, 0xBEDA_107F),
            (68, 0x1_0001),
            // Length of the header from here on.
            (72, 400),
            // Growing.
            (76, 1),
            (340, self.plan.tables as u32),
            (344, self.plan.data as u32),
            (360, 512),
            (376, self.plan.block as u32),
            (384, self.map.len() as u32),
            (388, self.used),
            // Cylinders and heads of 0: VirtualBox works them out.
            (468, 512u32),
        ] {
            put(&mut h, at, &v.to_le_bytes());
        }
        put(&mut h, 368, &self.size.to_le_bytes());
        put(&mut h, 392, &new_id());
        put(&mut h, 408, &new_id());
        self.write(0, &h)
    }

    fn vhdx(&mut self) -> Result<()> {
        const LOG: u64 = MIB;
        const META: u64 = 2 * MIB;
        let ratio = ((self.sector as u64) << 23) / self.plan.block;
        self.table(self.plan.tables, |w, i, b| {
            // 6: this block is all there. 0: nothing there, so zeros.
            let s = w.map[i];
            let e = if s == 0 { 0 } else { w.at(s) | 6 };
            b.extend(e.to_le_bytes());
            if (i as u64 + 1).is_multiple_of(ratio) {
                b.extend([0; 8]);
            }
        })?;

        let mut meta = vec![0; 0x1_0000 + 64];
        put(&mut meta, 0, b"metadata");
        let items: [(&str, Vec<u8>, u32); 5] = [
            (
                "CAA16737-FA36-4D43-B3B6-33F0AA44E76B",
                (self.plan.block).to_le_bytes().to_vec(),
                4,
            ),
            (
                "2FA54224-CD1B-4876-B211-5DBED83BF4B8",
                self.size.to_le_bytes().to_vec(),
                6,
            ),
            ("BECA12AB-B2E6-4523-93EF-C309E000C746", new_id().to_vec(), 6),
            (
                "8141BF1D-A96F-4709-BA47-F233A8FAAB5F",
                self.sector.to_le_bytes().to_vec(),
                6,
            ),
            (
                "CDA348C7-445D-4471-9CC9-E9885251C556",
                4096u32.to_le_bytes().to_vec(),
                6,
            ),
        ];
        put(&mut meta, 10, &(items.len() as u16).to_le_bytes());
        let mut at = 0x1_0000;
        for (i, (id, v, flags)) in items.iter().enumerate() {
            let e = 32 + i * 32;
            put(&mut meta, e, &guid(id));
            put(&mut meta, e + 16, &(at as u32).to_le_bytes());
            put(&mut meta, e + 20, &(v.len() as u32).to_le_bytes());
            put(&mut meta, e + 24, &flags.to_le_bytes());
            put(&mut meta, at, v);
            at += v.len();
        }
        self.write(META, &meta)?;

        let mut r = vec![0; 0x1_0000];
        put(&mut r, 0, b"regi");
        put(&mut r, 8, &2u32.to_le_bytes());
        let bat = (self.plan.tables, self.plan.data - self.plan.tables);
        for (e, id, (off, len)) in [
            (16, "2DC27766-F623-4200-9D64-115E9BFD4A08", bat),
            (48, "8B7CA206-4790-4B9A-B8FE-575F050F886E", (META, MIB)),
        ] {
            put(&mut r, e, &guid(id));
            put(&mut r, e + 16, &off.to_le_bytes());
            put(&mut r, e + 24, &(len as u32).to_le_bytes());
            put(&mut r, e + 28, &1u32.to_le_bytes());
        }
        let sum = crc32c(&r, 4..8);
        put(&mut r, 4, &sum.to_le_bytes());
        self.write(0x3_0000, &r)?;
        self.write(0x4_0000, &r)?;

        let (file, data) = (new_id(), new_id());
        for (at, turn) in [(0x1_0000, 1u64), (0x2_0000, 2)] {
            let mut h = vec![0; 4096];
            put(&mut h, 0, b"head");
            put(&mut h, 8, &turn.to_le_bytes());
            put(&mut h, 16, &file);
            put(&mut h, 32, &data);
            put(&mut h, 66, &1u16.to_le_bytes());
            put(&mut h, 68, &(MIB as u32).to_le_bytes());
            put(&mut h, 72, &LOG.to_le_bytes());
            let sum = crc32c(&h, 4..8);
            put(&mut h, 4, &sum.to_le_bytes());
            self.write(at, &h)?;
        }
        let mut id = b"vhdxfile".to_vec();
        id.extend("DiskWitness".encode_utf16().flat_map(u16::to_le_bytes));
        self.write(0, &id)
    }

    fn vhd(&mut self, end: u64) -> Result<()> {
        fn seal(b: &mut [u8], at: usize) {
            let sum = !b.iter().fold(0u32, |s, &x| s.wrapping_add(x as u32));
            put(b, at, &sum.to_be_bytes());
        }
        let fill = vec![0xFF; (self.plan.data - self.plan.tables) as usize];
        self.write(self.plan.tables, &fill)?;
        self.table(self.plan.tables, |w, i, b| {
            let s = w.map[i];
            let at = if s == 0 {
                u32::MAX
            } else {
                (w.at(s) / 512) as u32
            };
            b.extend(at.to_be_bytes())
        })?;

        let mut d = vec![0; 1024];
        put(&mut d, 0, b"cxsparse");
        put(&mut d, 8, &u64::MAX.to_be_bytes());
        put(&mut d, 16, &self.plan.tables.to_be_bytes());
        put(&mut d, 24, &0x1_0000u32.to_be_bytes());
        put(&mut d, 28, &(self.map.len() as u32).to_be_bytes());
        put(&mut d, 32, &(self.plan.block as u32).to_be_bytes());
        seal(&mut d, 36);
        self.write(512, &d)?;

        // Seconds since 2000.
        let now = std::time::UNIX_EPOCH
            .elapsed()
            .map_or(0, |d| d.as_secs().saturating_sub(946_684_800));
        let (c, h, s) = vhd_geometry(self.size / 512);
        let mut f = vec![0; 512];
        put(&mut f, 0, b"conectix");
        put(&mut f, 8, &2u32.to_be_bytes());
        put(&mut f, 12, &0x1_0000u32.to_be_bytes());
        put(&mut f, 16, &512u64.to_be_bytes());
        put(&mut f, 24, &(now as u32).to_be_bytes());
        put(&mut f, 28, b"dwit");
        put(&mut f, 32, &0x1_0000u32.to_be_bytes());
        put(&mut f, 36, b"Wi2k");
        put(&mut f, 40, &self.size.to_be_bytes());
        put(&mut f, 48, &self.size.to_be_bytes());
        put(&mut f, 56, &c.to_be_bytes());
        f[58] = h;
        f[59] = s;
        put(&mut f, 60, &3u32.to_be_bytes());
        put(&mut f, 68, &new_id());
        seal(&mut f, 64);
        self.write(end, &f)?;
        self.write(0, &f)
    }
}

/// Cylinders, heads and sectors, by the rule in Microsoft's VHD description.
fn vhd_geometry(sectors: u64) -> (u16, u8, u8) {
    let total = sectors.min(65535 * 16 * 255);
    let (mut s, mut h, mut ch);
    if total >= 65535 * 16 * 63 {
        (s, h) = (255, 16);
        ch = total / s;
    } else {
        s = 17;
        ch = total / s;
        h = ch.div_ceil(1024).max(4);
        if ch >= h * 1024 || h > 16 {
            (s, h) = (31, 16);
            ch = total / s;
        }
        if ch >= h * 1024 {
            (s, h) = (63, 16);
            ch = total / s;
        }
    }
    ((ch / h) as u16, h as u8, s as u8)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rx_media::vdisk;

    fn le32(b: &[u8], o: usize) -> u32 {
        u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
    }
    fn le64(b: &[u8], o: usize) -> u64 {
        u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
    }

    /// Write `disk` in pieces that do not match the blocks; return the file.
    fn make(format: Format, disk: &[u8], sector: u32) -> Vec<u8> {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join(format!("d.{}", format.name()));
        let f = File::create_new(&p).unwrap();
        let mut w = Writer::new(f, format, disk.len() as u64, sector, u64::MAX).unwrap();
        for (i, c) in disk.chunks(700 << 10).enumerate() {
            w.put(i as u64 * (700 << 10), c).unwrap();
        }
        let n = w.finish("d.x").unwrap();
        let d = vdisk::open(&p).unwrap().unwrap();
        assert_eq!(d.format.to_lowercase(), format.name());
        assert_eq!(d.size(), disk.len() as u64);
        let mut back = vec![0; disk.len()];
        d.read_at(0, &mut back).unwrap();
        assert!(back == disk, "{format:?} contents");
        let b = std::fs::read(&p).unwrap();
        assert_eq!(b.len() as u64, n);
        assert!(n <= largest_file(format, disk.len() as u64));
        b
    }

    /// 9 MiB and one sector; data in the first, a middle and the last part.
    fn odd() -> Vec<u8> {
        let mut d = vec![0; (9 << 20) + 512];
        d[..4000].fill(1);
        d[(5 << 20) + 77..(5 << 20) + 200_000].fill(2);
        let n = d.len();
        d[n - 512..].fill(3);
        d
    }

    #[test]
    fn vmdk_fields() {
        let d = odd();
        let b = make(Format::Vmdk, &d, 512);
        assert_eq!(&b[..4], b"KDMV");
        assert_eq!(le64(&b, 12), d.len() as u64 / 512);
        assert_eq!((le64(&b, 20), le32(&b, 44)), (128, 512));
        // Data starts on a grain; only the grains with data are there.
        let data = le64(&b, 64) * 512;
        assert_eq!(data % 65536, 0);
        assert_eq!((b.len() as u64 - data) / 65536, 1 + 4 + 1);
        let text = String::from_utf8_lossy(&b[512..21 * 512]).to_string();
        assert!(text.contains(&format!("RW {} SPARSE \"d.x\"", d.len() / 512)));
        assert!(text.contains("createType=\"monolithicSparse\""));
        // Both sets of tables point at the same data.
        let (r, g) = (le64(&b, 48) as usize * 512, le64(&b, 56) as usize * 512);
        let (r, g) = (le32(&b, r) as usize * 512, le32(&b, g) as usize * 512);
        assert_ne!(r, g);
        assert_eq!(b[r..r + 2048], b[g..g + 2048]);
    }

    #[test]
    fn vdi_fields() {
        let d = odd();
        let b = make(Format::Vdi, &d, 512);
        assert_eq!(le32(&b, 64), 0xBEDA_107F);
        assert_eq!((le32(&b, 72), le32(&b, 76)), (400, 1));
        assert_eq!(le64(&b, 368), d.len() as u64);
        assert_eq!((le32(&b, 384), le32(&b, 388)), (10, 3));
        assert_eq!(b.len() as u64, 2 * MIB + 3 * MIB);
        assert_ne!(b[392..408], b[408..424]);
        assert_eq!(b[398] >> 4, 4);
    }

    #[test]
    fn vhdx_fields() {
        let d = odd();
        let b = make(Format::Vhdx, &d, 512);
        assert_eq!(b.len() as u64 % MIB, 0);
        for h in [0x1_0000, 0x2_0000] {
            assert_eq!(le32(&b, h + 4), crc32c(&b[h..h + 4096], 4..8));
        }
        assert_eq!(b[0x3_0000..0x4_0000], b[0x4_0000..0x5_0000]);
        assert_eq!(b.len() as u64, 4 * MIB + 3 * MIB);
        // Sectors of 4096 bytes.
        let mut d = vec![0; 3 << 20];
        d[4096..9000].fill(7);
        make(Format::Vhdx, &d, 4096);
    }

    #[test]
    fn vhd_fields() {
        let d = odd();
        let b = make(Format::Vhd, &d, 512);
        assert_eq!(b[..512], b[b.len() - 512..]);
        assert_eq!(b[1536 + 5 * 4..2048], [0xFF; 512 - 20]);
        assert_eq!(vhd_geometry(40 << 11), (963, 5, 17));
        assert_eq!(vhd_geometry(u64::MAX), (65535, 16, 255));
    }

    #[test]
    fn empty_and_tiny_disks() {
        for f in Format::ALL {
            make(f, &[0; 512], 512);
            make(f, &[9; 512], 512);
            let b = make(f, &vec![0; 40 << 20], 512);
            assert!(b.len() as u64 <= 4 * MIB, "{f:?} grew to {}", b.len());
        }
    }

    /// The table entries between the others start after 4096 blocks.
    #[test]
    fn vhdx_past_the_first_bitmap_entry() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.vhdx");
        let size = 9000 * MIB;
        let mut w = Writer::new(
            File::create_new(&p).unwrap(),
            Format::Vhdx,
            size,
            512,
            u64::MAX,
        )
        .unwrap();
        let places = [0, 4095, 4096, 4097, 8191, 8192, 8999];
        for n in places {
            w.put(n * MIB + 512, &[n as u8 | 1; 512]).unwrap();
        }
        w.finish("a").unwrap();
        let d = vdisk::open(&p).unwrap().unwrap();
        for n in places {
            let mut b = [0; 1024];
            d.read_at(n * MIB, &mut b).unwrap();
            assert_eq!((b[0], b[512], b[1023]), (0, n as u8 | 1, n as u8 | 1));
        }
        let mut b = [1; 512];
        d.read_at(4098 * MIB, &mut b).unwrap();
        assert_eq!(b, [0; 512]);
    }

    #[test]
    fn limits() {
        let t = tempfile::tempdir().unwrap();
        let f = |n: &str| File::create_new(t.path().join(n)).unwrap();
        assert!(Writer::new(f("a"), Format::Vmdk, 3 << 40, 512, u64::MAX).is_err());
        assert!(Writer::new(f("b"), Format::Vdi, 4096, 4096, u64::MAX).is_err());
        let mut w = Writer::new(f("c"), Format::Vdi, 8 * MIB, 512, 5 * MIB).unwrap();
        w.put(0, &[1; 512]).unwrap();
        let e = (1..8)
            .find_map(|i| w.put(i * MIB, &[1; 512]).err())
            .unwrap();
        assert!(e.to_string().contains("4 GB"));
    }

    #[test]
    fn identifiers() {
        let a = new_id();
        assert_ne!(a, new_id());
        assert_eq!(id_text(&a).len(), 36);
        assert_eq!(
            guid("2DC27766-F623-4200-9D64-115E9BFD4A08")[..6],
            [0x66, 0x77, 0xC2, 0x2D, 0x23, 0xF6]
        );
    }
}
