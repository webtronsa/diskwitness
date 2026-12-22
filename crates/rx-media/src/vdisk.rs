//! The disks inside virtual machine files: VMDK (VMware), VHD and VHDX
//! (Hyper-V), QCOW2 (QEMU, Proxmox) and VDI (VirtualBox), read directly and
//! never written.
//!
//! Layers (QCOW2 backing files, VMDK snapshots) are followed, but only to
//! files in the image's own folder: an image from elsewhere must not make this
//! computer open other files or contact another one.

use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

const MAX_LAYERS: usize = 64;

fn bad(m: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, m.to_string())
}
fn unsupported(m: &str) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, m.to_string())
}

fn arr<const N: usize>(b: &[u8], o: usize) -> io::Result<[u8; N]> {
    b.get(o..o + N)
        .and_then(|s| s.try_into().ok())
        .ok_or_else(|| bad("virtual disk header is cut short"))
}
fn le16(b: &[u8], o: usize) -> io::Result<u16> {
    Ok(u16::from_le_bytes(arr(b, o)?))
}
fn le32(b: &[u8], o: usize) -> io::Result<u32> {
    Ok(u32::from_le_bytes(arr(b, o)?))
}
fn le64(b: &[u8], o: usize) -> io::Result<u64> {
    Ok(u64::from_le_bytes(arr(b, o)?))
}
fn be32(b: &[u8], o: usize) -> io::Result<u32> {
    Ok(u32::from_be_bytes(arr(b, o)?))
}
fn be64(b: &[u8], o: usize) -> io::Result<u64> {
    Ok(u64::from_be_bytes(arr(b, o)?))
}
fn mul(a: u64, b: u64) -> io::Result<u64> {
    a.checked_mul(b)
        .ok_or_else(|| bad("virtual disk header holds impossible sizes"))
}
fn add(a: u64, b: u64) -> io::Result<u64> {
    a.checked_add(b)
        .ok_or_else(|| bad("virtual disk header holds impossible sizes"))
}

/// One file on this computer. `patches` holds 4 KiB pages from a VHDX log that
/// were never copied to their place, because the machine stopped abruptly.
struct Reader {
    file: Mutex<File>,
    len: u64,
    patches: BTreeMap<u64, Option<Vec<u8>>>,
}

const PAGE: u64 = 4096;

impl Reader {
    fn open(path: &Path) -> io::Result<Self> {
        let mut f = File::open(path).map_err(|e| {
            io::Error::new(e.kind(), format!("{} is needed but: {e}", path.display()))
        })?;
        Ok(Reader {
            len: f.seek(SeekFrom::End(0))?,
            file: Mutex::new(f),
            patches: BTreeMap::new(),
        })
    }

    fn read(&self, off: u64, buf: &mut [u8]) -> io::Result<()> {
        let end = add(off, buf.len() as u64)?;
        if end > self.len {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "the virtual disk file is cut short",
            ));
        }
        {
            let mut f = self.file.lock().unwrap_or_else(|e| e.into_inner());
            f.seek(SeekFrom::Start(off))?;
            f.read_exact(buf)?;
        }
        for (&at, page) in self.patches.range(off / PAGE * PAGE..end) {
            let (from, to) = (at.max(off), (at + PAGE).min(end));
            let dst = &mut buf[(from - off) as usize..(to - off) as usize];
            match page {
                Some(p) => dst.copy_from_slice(&p[(from - at) as usize..(to - at) as usize]),
                None => dst.fill(0),
            }
        }
        Ok(())
    }

    fn vec(&self, off: u64, len: u64) -> io::Result<Vec<u8>> {
        // Checked against the file first, so a wild size cannot use up memory.
        if add(off, len)? > self.len {
            return Err(bad("virtual disk header points outside the file"));
        }
        let mut v = vec![0; len as usize];
        self.read(off, &mut v)?;
        Ok(v)
    }
}

enum Where {
    Zero,
    /// Not in this layer: look in the one below, or zeros if there is none.
    Below,
    At(u64),
    Packed(u64, u64),
}

enum Map {
    Vhd {
        bat: Vec<u8>,
        bitmap: u64,
    },
    Vhdx {
        bat: Vec<u8>,
        ratio: u64,
    },
    Qcow {
        l1: Vec<u8>,
        bits: u32,
        v3: bool,
    },
    Vdi {
        map: Vec<u8>,
        data: u64,
        stride: u64,
        extra: u64,
    },
    Vmdk {
        gd: Vec<u8>,
        per: u64,
        zeros: bool,
        packed: bool,
    },
}

struct Blocks {
    file: Reader,
    block: u64,
    map: Map,
    tables: Mutex<HashMap<u64, Arc<Vec<u8>>>>,
    unpacked: Mutex<Option<(u64, Arc<Vec<u8>>)>>,
}

impl Blocks {
    fn new(file: Reader, block: u64, map: Map) -> io::Result<Self> {
        if !(512..=1 << 30).contains(&block) {
            return Err(bad("virtual disk header holds impossible sizes"));
        }
        Ok(Blocks {
            file,
            block,
            map,
            tables: Mutex::default(),
            unpacked: Mutex::default(),
        })
    }

    fn table(&self, off: u64, len: u64) -> io::Result<Arc<Vec<u8>>> {
        let mut c = self.tables.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(t) = c.get(&off) {
            return Ok(t.clone());
        }
        let t = Arc::new(self.file.vec(off, len)?);
        if c.len() >= 256 {
            c.clear();
        }
        c.insert(off, t.clone());
        Ok(t)
    }

    fn locate(&self, n: u64) -> io::Result<Where> {
        Ok(match &self.map {
            Map::Vhd { bat, bitmap } => match be32(bat, n as usize * 4)? {
                u32::MAX => Where::Zero,
                e => Where::At(e as u64 * 512 + bitmap),
            },
            Map::Vhdx { bat, ratio } => {
                let e = le64(bat, (n + n / ratio) as usize * 8)?;
                match e & 7 {
                    0..=3 => Where::Zero,
                    6 => Where::At(e & !0xF_FFFF),
                    _ => return Err(bad("damaged VHDX block table")),
                }
            }
            Map::Qcow { l1, bits, v3 } => {
                const OFFSET: u64 = 0x00FF_FFFF_FFFF_FE00;
                let per = 1u64 << (bits - 3);
                let Ok(e) = be64(l1, (n / per) as usize * 8) else {
                    return Ok(Where::Below);
                };
                if e & OFFSET == 0 {
                    return Ok(Where::Below);
                }
                let t = self.table(e & OFFSET, self.block)?;
                let e = be64(&t, (n % per) as usize * 8)?;
                if e >> 62 & 1 == 1 {
                    let x = 62 - (bits - 8);
                    let off = e & ((1 << x) - 1);
                    let sectors = e >> x & ((1 << (bits - 8)) - 1);
                    Where::Packed(off, (sectors + 1) * 512 - off % 512)
                } else if *v3 && e & 1 == 1 {
                    Where::Zero
                } else if e & OFFSET == 0 {
                    Where::Below
                } else {
                    Where::At(e & OFFSET)
                }
            }
            Map::Vdi {
                map,
                data,
                stride,
                extra,
            } => match le32(map, n as usize * 4)? {
                0xFFFF_FFFE.. => Where::Zero,
                e => Where::At(add(data + extra, mul(e as u64, *stride)?)?),
            },
            Map::Vmdk {
                gd,
                per,
                zeros,
                packed,
            } => {
                let e = le32(gd, (n / per) as usize * 4)?;
                if e == 0 {
                    return Ok(Where::Below);
                }
                let t = self.table(e as u64 * 512, per * 4)?;
                match le32(&t, (n % per) as usize * 4)? {
                    0 => Where::Below,
                    1 if *zeros => Where::Zero,
                    e if *packed => {
                        let at = e as u64 * 512;
                        let h = self.file.vec(at, 12)?;
                        Where::Packed(at + 12, le32(&h, 8)? as u64)
                    }
                    e => Where::At(e as u64 * 512),
                }
            }
        })
    }

    fn unpack(&self, off: u64, len: u64) -> io::Result<Arc<Vec<u8>>> {
        let mut c = self.unpacked.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, d)) = &*c {
            if *at == off {
                return Ok(d.clone());
            }
        }
        // The last block may claim whole sectors the file does not have.
        let len = len.min(self.file.len.saturating_sub(off));
        let raw = self.file.vec(off, len)?;
        let mut out = Vec::new();
        if matches!(self.map, Map::Vmdk { .. }) {
            flate2::read::ZlibDecoder::new(&raw[..])
                .take(self.block)
                .read_to_end(&mut out)?;
        } else {
            let mut d = flate2::read::DeflateDecoder::new(&raw[..]).take(self.block);
            // Bytes after the end of the packed data are not an error.
            if let Err(e) = d.read_to_end(&mut out) {
                if out.len() as u64 != self.block {
                    return Err(e);
                }
            }
        }
        let out = Arc::new(out);
        *c = Some((off, out.clone()));
        Ok(out)
    }
}

enum Body {
    Zero,
    Flat(Reader, u64),
    Blocks(Box<Blocks>),
}

struct Extent {
    start: u64,
    len: u64,
    body: Body,
}

pub struct VirtualDisk {
    /// Such as "VMDK".
    pub format: &'static str,
    size: u64,
    extents: Vec<Extent>,
    below: Option<Box<VirtualDisk>>,
}

impl VirtualDisk {
    fn single(format: &'static str, size: u64, body: Body) -> Self {
        VirtualDisk {
            format,
            size,
            extents: vec![Extent {
                start: 0,
                len: size,
                body,
            }],
            below: None,
        }
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn read_at(&self, mut off: u64, mut buf: &mut [u8]) -> io::Result<()> {
        if add(off, buf.len() as u64)? > self.size {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        while !buf.is_empty() {
            let i = self.extents.partition_point(|e| e.start + e.len <= off);
            let e = &self.extents[i];
            let rel = off - e.start;
            let mut n = (e.len - rel).min(buf.len() as u64);
            if let Body::Blocks(b) = &e.body {
                n = n.min(b.block - rel % b.block);
            }
            let (now, rest) = buf.split_at_mut(n as usize);
            match &e.body {
                Body::Zero => now.fill(0),
                Body::Flat(r, base) => r.read(add(*base, rel)?, now)?,
                Body::Blocks(b) => {
                    let inside = rel % b.block;
                    match b.locate(rel / b.block)? {
                        Where::Zero => now.fill(0),
                        Where::At(o) => b.file.read(add(o, inside)?, now)?,
                        Where::Packed(o, len) => {
                            let d = b.unpack(o, len)?;
                            let d = d
                                .get(inside as usize..inside as usize + now.len())
                                .ok_or_else(|| bad("damaged compressed block"))?;
                            now.copy_from_slice(d);
                        }
                        Where::Below => self.read_below(off, now)?,
                    }
                }
            }
            off += n;
            buf = rest;
        }
        Ok(())
    }

    /// The layer below may be smaller than this one; past its end is zeros.
    fn read_below(&self, off: u64, buf: &mut [u8]) -> io::Result<()> {
        let have = self.below.as_ref().map_or(0, |b| {
            b.size.saturating_sub(off).min(buf.len() as u64) as usize
        });
        let (data, rest) = buf.split_at_mut(have);
        rest.fill(0);
        match &self.below {
            Some(b) if have > 0 => b.read_at(off, data),
            _ => Ok(()),
        }
    }
}

/// Open `path` if it is a virtual disk; `None` if it is something else.
pub fn open(path: &Path) -> io::Result<Option<VirtualDisk>> {
    open_layer(path, 0)
}

/// Is this file a virtual disk, readable or not?
pub fn is_virtual(path: &Path) -> bool {
    path.is_file() && !matches!(open(path), Ok(None))
}

fn open_layer(path: &Path, depth: usize) -> io::Result<Option<VirtualDisk>> {
    if depth > MAX_LAYERS {
        return Err(bad(
            "the snapshots of this virtual disk refer to each other",
        ));
    }
    let f = Reader::open(path)?;
    let head = f.vec(0, f.len.min(1024))?;
    if head.starts_with(b"KDMV") {
        return vmdk_sparse(path, f, true, depth).map(Some);
    }
    if head.starts_with(b"COWD") || head.starts_with(&0xCAFE_BABEu64.to_le_bytes()) {
        return Err(unsupported(
            "this is one part of a VMware ESXi snapshot, which is not supported yet; open the main -flat.vmdk file instead",
        ));
    }
    if head
        .trim_ascii_start()
        .starts_with(b"# Disk DescriptorFile")
    {
        let text = f.vec(0, f.len.min(1 << 20))?;
        return vmdk_text(path, &String::from_utf8_lossy(&text), depth).map(Some);
    }
    if head.starts_with(b"QFI\xFB") {
        return qcow2(path, f, depth).map(Some);
    }
    if head.starts_with(b"vhdxfile") {
        return vhdx(f).map(Some);
    }
    if le32(&head, 64).is_ok_and(|m| m == 0xBEDA_107F) {
        return vdi(f).map(Some);
    }
    vhd(f)
}

/// A file an image refers to by name, looked up in the image's own folder.
fn beside(image: &Path, name: &str) -> PathBuf {
    let dir = image.parent().unwrap_or(Path::new(""));
    let rel = Path::new(name);
    let plain = !name.contains(['\\', ':'])
        && rel
            .components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir));
    if plain {
        dir.join(rel)
    } else {
        // Recorded with a folder of the computer it came from.
        let last = name.rsplit(['/', '\\', ':']).next().unwrap_or("");
        dir.join(if last.is_empty() || last == ".." {
            "missing"
        } else {
            last
        })
    }
}

fn layer_below(image: &Path, name: &str, depth: usize) -> io::Result<Box<VirtualDisk>> {
    let path = beside(image, name);
    if !path.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("this is a snapshot on top of \"{name}\"; put that file in the same folder"),
        ));
    }
    Ok(Box::new(match open_layer(&path, depth + 1)? {
        Some(d) => d,
        None => {
            let r = Reader::open(&path)?;
            VirtualDisk::single("raw", r.len, Body::Flat(r, 0))
        }
    }))
}

// ------------------------------------------------------------ VHD

fn vhd_footer(f: &Reader, at: u64) -> Option<Vec<u8>> {
    let b = f.vec(at, 512.min(f.len.checked_sub(at)?)).ok()?;
    if !b.starts_with(b"conectix") || b.len() < 511 {
        return None;
    }
    let sum = b
        .iter()
        .enumerate()
        .filter(|(i, _)| !(64..68).contains(i))
        .fold(0u32, |s, (_, &x)| s.wrapping_add(x as u32));
    (be32(&b, 64).ok()? == !sum).then_some(b)
}

fn vhd(f: Reader) -> io::Result<Option<VirtualDisk>> {
    let end = f.len.checked_sub(512).and_then(|o| vhd_footer(&f, o));
    // Growing disks keep a copy at the front, for when the end is lost.
    let Some(h) = end
        .or_else(|| vhd_footer(&f, f.len.checked_sub(511)?))
        .or_else(|| vhd_footer(&f, 0))
    else {
        return Ok(None);
    };
    let size = be64(&h, 48)?;
    match be32(&h, 60)? {
        2 => Ok(Some(VirtualDisk::single("VHD", size, Body::Flat(f, 0)))),
        3 => {
            let d = f.vec(be64(&h, 16)?, 1024)?;
            if !d.starts_with(b"cxsparse") {
                return Err(bad("damaged VHD header"));
            }
            let block = be32(&d, 32)? as u64;
            if block == 0 {
                return Err(bad("damaged VHD header"));
            }
            let bat = f.vec(be64(&d, 16)?, mul(size.div_ceil(block), 4)?)?;
            let bitmap = (block / 512).div_ceil(8).next_multiple_of(512);
            let b = Blocks::new(f, block, Map::Vhd { bat, bitmap })?;
            Ok(Some(VirtualDisk::single(
                "VHD",
                size,
                Body::Blocks(Box::new(b)),
            )))
        }
        4 => Err(unsupported(
            "this is a VHD snapshot (differencing disk), which is not supported yet",
        )),
        _ => Err(unsupported("unknown kind of VHD")),
    }
}

// ------------------------------------------------------------ VHDX

/// CRC-32C of `b`, with the bytes in `skip` counted as zeros.
pub fn crc32c(b: &[u8], skip: std::ops::Range<usize>) -> u32 {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    let t = TABLE.get_or_init(|| {
        std::array::from_fn(|i| {
            (0..8).fold(i as u32, |c, _| {
                if c & 1 == 1 {
                    c >> 1 ^ 0x82F6_3B78
                } else {
                    c >> 1
                }
            })
        })
    });
    !b.iter().enumerate().fold(!0u32, |c, (i, &x)| {
        // The checksum field itself counts as zero.
        let x = if skip.contains(&i) { 0 } else { x };
        t[((c ^ x as u32) & 0xFF) as usize] ^ c >> 8
    })
}

fn guid(s: &str) -> [u8; 16] {
    let h: Vec<u8> = s
        .bytes()
        .filter(|c| *c != b'-')
        .map(|c| (c as char).to_digit(16).unwrap_or(0) as u8)
        .collect();
    let b: [u8; 16] = std::array::from_fn(|i| h[i * 2] << 4 | h[i * 2 + 1]);
    // The first three parts are stored the other way round.
    const ORDER: [usize; 16] = [3, 2, 1, 0, 5, 4, 7, 6, 8, 9, 10, 11, 12, 13, 14, 15];
    ORDER.map(|i| b[i])
}

fn vhdx(mut f: Reader) -> io::Result<VirtualDisk> {
    let header = [0x1_0000u64, 0x2_0000]
        .into_iter()
        .filter_map(|o| f.vec(o, 4096).ok())
        .filter(|h| h.starts_with(b"head") && le32(h, 4).ok() == Some(crc32c(h, 4..8)))
        .max_by_key(|h| le64(h, 8).unwrap_or(0))
        .ok_or_else(|| bad("both VHDX headers are damaged"))?;
    if header[48..64] != [0; 16] {
        let (len, off) = (le32(&header, 68)? as u64, le64(&header, 72)?);
        let log = f.vec(off, len)?;
        f.patches = vhdx_log(&log, &header[48..64], &mut f.len)?;
    }

    let regions = [0x3_0000u64, 0x4_0000]
        .into_iter()
        .filter_map(|o| f.vec(o, 0x1_0000).ok())
        .find(|r| r.starts_with(b"regi") && le32(r, 4).ok() == Some(crc32c(r, 4..8)))
        .ok_or_else(|| bad("both VHDX region tables are damaged"))?;
    let region = |id: &str| -> io::Result<(u64, u64)> {
        let id = guid(id);
        for i in 0..le32(&regions, 8)?.min(2047) as usize {
            let e = &regions[16 + i * 32..48 + i * 32];
            if e[..16] == id {
                return Ok((le64(e, 16)?, le32(e, 24)? as u64));
            }
        }
        Err(bad("the VHDX file lacks a needed part"))
    };
    let (bat_at, bat_len) = region("2DC27766-F623-4200-9D64-115E9BFD4A08")?;
    let (meta_at, _) = region("8B7CA206-4790-4B9A-B8FE-575F050F886E")?;
    let meta = f.vec(meta_at, 0x1_0000)?;
    if !meta.starts_with(b"metadata") {
        return Err(bad("damaged VHDX metadata"));
    }
    let item = |id: &str, len: u64| -> io::Result<Vec<u8>> {
        let id = guid(id);
        for i in 0..le16(&meta, 10)?.min(2047) as usize {
            let e = &meta[32 + i * 32..64 + i * 32];
            if e[..16] == id {
                return f.vec(add(meta_at, le32(e, 16)? as u64)?, len);
            }
        }
        Err(bad("the VHDX metadata lacks a needed item"))
    };
    let params = item("CAA16737-FA36-4D43-B3B6-33F0AA44E76B", 8)?;
    let size = le64(&item("2FA54224-CD1B-4876-B211-5DBED83BF4B8", 8)?, 0)?;
    let sector = le32(&item("8141BF1D-A96F-4709-BA47-F233A8FAAB5F", 4)?, 0)? as u64;
    if le32(&params, 4)? & 2 != 0 {
        return Err(unsupported(
            "this is a VHDX snapshot (differencing disk, often .avhdx), which is not supported yet",
        ));
    }
    let block = le32(&params, 0)? as u64;
    if block == 0 || !matches!(sector, 512 | 4096) {
        return Err(bad("damaged VHDX metadata"));
    }
    let ratio = (sector << 23) / block;
    if ratio == 0 {
        return Err(bad("damaged VHDX metadata"));
    }
    let blocks = size.div_ceil(block);
    let need = mul(blocks + blocks / ratio, 8)?;
    if need > bat_len {
        return Err(bad("damaged VHDX block table"));
    }
    let bat = f.vec(bat_at, need)?;
    let b = Blocks::new(f, block, Map::Vhdx { bat, ratio })?;
    Ok(VirtualDisk::single("VHDX", size, Body::Blocks(Box::new(b))))
}

/// Changes still waiting in the log, as Windows would apply them on opening.
fn vhdx_log(
    log: &[u8],
    id: &[u8],
    file_len: &mut u64,
) -> io::Result<BTreeMap<u64, Option<Vec<u8>>>> {
    let n = log.len();
    if n == 0 || !n.is_multiple_of(PAGE as usize) {
        return Err(bad("damaged VHDX log"));
    }
    // An entry, unrolled from the ring, if one is valid at `at`.
    let entry = |at: usize| -> Option<Vec<u8>> {
        let h = log.get(at..at + 64)?;
        let len = le32(h, 8).ok()? as usize;
        if !h.starts_with(b"loge")
            || &h[32..48] != id
            || len == 0
            || len > n
            || !len.is_multiple_of(PAGE as usize)
        {
            return None;
        }
        let e: Vec<u8> = (0..len).map(|i| log[(at + i) % n]).collect();
        (le32(&e, 4).ok()? == crc32c(&e, 4..8)).then_some(e)
    };
    // The newest run of entries that follow one another.
    let mut best: Option<(u64, Vec<Vec<u8>>)> = None;
    for start in (0..n).step_by(PAGE as usize) {
        let mut run: Vec<Vec<u8>> = Vec::new();
        let (mut at, mut used) = (start, 0);
        while let Some(e) = entry(at) {
            let seq = le64(&e, 16)?;
            if run
                .last()
                .is_some_and(|p| le64(p, 16).ok().and_then(|s| s.checked_add(1)) != Some(seq))
            {
                break;
            }
            used += e.len();
            if used > n {
                break;
            }
            at = (at + e.len()) % n;
            run.push(e);
        }
        let Some(last) = run.last() else { continue };
        let seq = le64(last, 16)?;
        // Complete only if it reaches back to where its last entry says.
        if le32(last, 12)? as usize == start && best.as_ref().is_none_or(|b| b.0 < seq) {
            best = Some((seq, run));
        }
    }
    let Some((_, run)) = best else {
        return Err(bad(
            "the virtual machine was not shut down properly and the VHDX log is damaged",
        ));
    };
    let mut pages = BTreeMap::new();
    for e in run {
        let seq = le64(&e, 16)?;
        let count = le32(&e, 24)? as usize;
        let mut data = (64 + count * 32).div_ceil(PAGE as usize) * PAGE as usize;
        for i in 0..count {
            let d = e
                .get(64 + i * 32..96 + i * 32)
                .ok_or_else(|| bad("damaged VHDX log"))?;
            let at = le64(d, 16)?;
            if le64(d, 24)? != seq || !at.is_multiple_of(PAGE) {
                return Err(bad("damaged VHDX log"));
            }
            match &d[..4] {
                b"desc" => {
                    let s = e
                        .get(data..data + PAGE as usize)
                        .filter(|s| s.starts_with(b"data"))
                        .ok_or_else(|| bad("damaged VHDX log"))?;
                    data += PAGE as usize;
                    let mut p = s.to_vec();
                    p[..8].copy_from_slice(&d[8..16]);
                    p[4092..].copy_from_slice(&d[4..8]);
                    pages.insert(at, Some(p));
                }
                b"zero" => {
                    let len = le64(d, 8)?;
                    if len > 1 << 32 {
                        return Err(bad("damaged VHDX log"));
                    }
                    for p in 0..len / PAGE {
                        pages.insert(add(at, p * PAGE)?, None);
                    }
                }
                _ => return Err(bad("damaged VHDX log")),
            }
        }
    }
    // A change past the end of the file cannot be laid over it.
    if let Some((&last, _)) = pages.last_key_value() {
        if add(last, PAGE)? > *file_len {
            return Err(unsupported(
                "the virtual machine was not shut down properly; open the disk once in Hyper-V to finish its last changes",
            ));
        }
    }
    Ok(pages)
}

// ------------------------------------------------------------ QCOW2

fn qcow2(path: &Path, f: Reader, depth: usize) -> io::Result<VirtualDisk> {
    let h = f.vec(0, 104.min(f.len))?;
    let version = be32(&h, 4)?;
    if !matches!(version, 2 | 3) {
        return Err(unsupported("this old kind of QCOW image is not supported"));
    }
    let bits = be32(&h, 20)?;
    if !(9..=21).contains(&bits) {
        return Err(bad("damaged QCOW2 header"));
    }
    if be32(&h, 32)? != 0 {
        return Err(unsupported("encrypted QCOW2 images are not supported yet"));
    }
    if version == 3 {
        // Bit 0 only says that free-space counts may be out of date.
        let features = be64(&h, 72)?;
        if features & !0b11 != 0 {
            return Err(unsupported(
                "this QCOW2 image uses features that are not supported yet (zstd compression, separate data file or subclusters)",
            ));
        }
    }
    let size = be64(&h, 24)?;
    let l1 = f.vec(be64(&h, 40)?, mul(be32(&h, 36)? as u64, 8)?)?;
    let (name_at, name_len) = (be64(&h, 8)?, be32(&h, 16)? as u64);
    let below = if name_at != 0 && name_len != 0 {
        let name = f.vec(name_at, name_len.min(4096))?;
        Some(layer_below(path, &String::from_utf8_lossy(&name), depth)?)
    } else {
        None
    };
    let map = Map::Qcow {
        l1,
        bits,
        v3: version == 3,
    };
    let b = Blocks::new(f, 1 << bits, map)?;
    let mut d = VirtualDisk::single("QCOW2", size, Body::Blocks(Box::new(b)));
    d.below = below;
    Ok(d)
}

// ------------------------------------------------------------ VDI

fn vdi(f: Reader) -> io::Result<VirtualDisk> {
    let h = f.vec(0, 512)?;
    if le32(&h, 68)? >> 16 != 1 {
        return Err(unsupported("this old kind of VDI image is not supported"));
    }
    if !matches!(le32(&h, 76)?, 1 | 2) {
        return Err(unsupported(
            "this is a VirtualBox snapshot, which is not supported yet",
        ));
    }
    let size = le64(&h, 368)?;
    let (block, extra) = (le32(&h, 376)? as u64, le32(&h, 380)? as u64);
    if block == 0 {
        return Err(bad("damaged VDI header"));
    }
    let map = f.vec(le32(&h, 340)? as u64, mul(size.div_ceil(block), 4)?)?;
    let map = Map::Vdi {
        map,
        data: le32(&h, 344)? as u64,
        stride: block + extra,
        extra,
    };
    let b = Blocks::new(f, block, map)?;
    Ok(VirtualDisk::single("VDI", size, Body::Blocks(Box::new(b))))
}

// ------------------------------------------------------------ VMDK

/// `whole`: the disk itself, not one part of a split one.
fn vmdk_sparse(path: &Path, f: Reader, whole: bool, depth: usize) -> io::Result<VirtualDisk> {
    let mut h = f.vec(0, 512)?;
    let text_at = le64(&h, 28)?;
    let text_len = le64(&h, 36)?;
    if le64(&h, 56)? == u64::MAX {
        // Made in one pass: the real header is at the end.
        h = f.vec(f.len.saturating_sub(1024), 512)?;
        if !h.starts_with(b"KDMV") {
            return Err(bad("the end of this VMDK file is missing"));
        }
    }
    let mut below = None;
    if whole {
        if text_at == 0 {
            return Err(unsupported(
                "this is one part of a split VMDK disk; open the main .vmdk file (without -s001) instead",
            ));
        }
        let text = f.vec(mul(text_at, 512)?, mul(text_len, 512)?.min(1 << 20))?;
        below = vmdk_parent(path, &String::from_utf8_lossy(&text), depth)?;
    }
    let flags = le32(&h, 8)?;
    let (sectors, grain) = (le64(&h, 12)?, le64(&h, 20)?);
    let per = le32(&h, 44)? as u64;
    if grain == 0 || per == 0 || per > 1 << 16 {
        return Err(bad("damaged VMDK header"));
    }
    let size = mul(sectors, 512)?;
    let block = mul(grain, 512)?;
    let entries = sectors.div_ceil(mul(grain, per)?);
    let gd = f.vec(mul(le64(&h, 56)?, 512)?, mul(entries, 4)?)?;
    let map = Map::Vmdk {
        gd,
        per,
        zeros: flags & 4 != 0,
        packed: flags & 1 << 16 != 0,
    };
    let b = Blocks::new(f, block, map)?;
    let mut d = VirtualDisk::single("VMDK", size, Body::Blocks(Box::new(b)));
    d.below = below;
    Ok(d)
}

fn vmdk_parent(path: &Path, text: &str, depth: usize) -> io::Result<Option<Box<VirtualDisk>>> {
    let value = |key: &str| {
        text.lines().find_map(|l| {
            let (k, v) = l.split_once('=')?;
            (k.trim() == key)
                .then(|| v.trim_matches(|c: char| c.is_whitespace() || c == '"' || c == '\0'))
        })
    };
    match value("parentFileNameHint") {
        Some(name) if !value("parentCID").is_some_and(|c| c.eq_ignore_ascii_case("ffffffff")) => {
            layer_below(path, name, depth).map(Some)
        }
        _ => Ok(None),
    }
}

/// A small text file that lists the parts of the disk.
fn vmdk_text(path: &Path, text: &str, depth: usize) -> io::Result<VirtualDisk> {
    let mut d = VirtualDisk {
        format: "VMDK",
        size: 0,
        extents: Vec::new(),
        below: vmdk_parent(path, text, depth)?,
    };
    for line in text.lines() {
        // RW 4192256 SPARSE "disk-s001.vmdk" [offset]
        let mut w = line.split_whitespace();
        if !matches!(w.next(), Some("RW" | "RDONLY" | "NOACCESS")) {
            continue;
        }
        let Some(sectors) = w.next().and_then(|s| s.parse::<u64>().ok()) else {
            continue;
        };
        let kind = w.next().unwrap_or("");
        let len = mul(sectors, 512)?;
        let mut q = line.split('"').skip(1);
        let name = q.next().unwrap_or("");
        let at = q.next().and_then(|s| s.trim().parse::<u64>().ok());
        let body = match kind {
            "ZERO" => Body::Zero,
            "FLAT" | "VMFS" => {
                Body::Flat(Reader::open(&beside(path, name))?, mul(at.unwrap_or(0), 512)?)
            }
            "SPARSE" => {
                let p = beside(path, name);
                let f = Reader::open(&p)?;
                if !f.vec(0, 4)?.starts_with(b"KDMV") {
                    return Err(bad("a part of this VMDK disk is damaged"));
                }
                let part = vmdk_sparse(&p, f, false, depth)?;
                match part.extents.into_iter().next() {
                    Some(e) if e.len >= len => e.body,
                    _ => return Err(bad("a part of this VMDK disk is too small")),
                }
            }
            _ => {
                return Err(unsupported(&format!(
                    "VMDK disks of the {kind} kind (ESXi snapshots or direct disk access) are not supported yet"
                )))
            }
        };
        if len > 0 {
            d.extents.push(Extent {
                start: d.size,
                len,
                body,
            });
        }
        d.size = add(d.size, len)?;
    }
    if d.extents.is_empty() {
        return Err(bad("this VMDK file lists no disk parts"));
    }
    Ok(d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checksums_and_ids() {
        assert_eq!(crc32c(b"123456789", 0..0), 0xE306_9283);
        assert_eq!(
            guid("2DC27766-F623-4200-9D64-115E9BFD4A08")[..6],
            [0x66, 0x77, 0xC2, 0x2D, 0x23, 0xF6]
        );
    }

    #[test]
    fn only_files_beside_the_image() {
        let i = Path::new("vm/disk.vmdk");
        for (name, want) in [
            ("a.vmdk", "vm/a.vmdk"),
            ("../../etc/passwd", "vm/passwd"),
            ("/etc/passwd", "vm/passwd"),
            ("\\\\server\\share\\x.vmdk", "vm/x.vmdk"),
            ("C:\\VMs\\base.vmdk", "vm/base.vmdk"),
            ("..", "vm/missing"),
        ] {
            assert_eq!(beside(i, name), Path::new(want), "{name}");
        }
    }

    /// Random damage to every header field must give an error or wrong bytes,
    /// never a crash or a huge allocation.
    #[test]
    fn damage_does_not_panic() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("x");
        let mut heads: Vec<Vec<u8>> = vec![b"KDMV".to_vec(), b"QFI\xFB\0\0\0\x03".to_vec()];
        let mut v = vec![0; 68];
        v[64..].copy_from_slice(&0xBEDA_107Fu32.to_le_bytes());
        heads.push(v);
        heads.push(b"vhdxfile".to_vec());
        let mut seed = 1u32;
        for h in heads {
            for round in 0..300 {
                let mut b: Vec<u8> = (0..70_000)
                    .map(|_| {
                        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                        let r = (seed >> 24) as u8;
                        // Mostly small numbers, so that some checks pass.
                        if seed >> 20 & 7 < round % 8 {
                            0
                        } else {
                            r
                        }
                    })
                    .collect();
                b[..h.len()].copy_from_slice(&h);
                std::fs::write(&p, &b).unwrap();
                if let Ok(Some(d)) = open(&p) {
                    let mut buf = [0; 1000];
                    let _ = d.read_at(0, &mut buf);
                    let _ = d.read_at(d.size() / 2, &mut buf);
                }
            }
        }
    }
}
