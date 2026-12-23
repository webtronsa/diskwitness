//! Copy a drive, a partition or an image to a virtual disk.

use crate::format::{largest_file, put, Format, Writer, MIB};
use crate::place::{self, Unfinished};
use crate::table::{self, Kind};
use anyhow::{bail, ensure, Context, Result};
use rx_media::overlay::{self, Overlay};
use rx_media::{BlockSource, FileSource, SliceSource, SECTOR};
use rx_partition::{Partition, Scheme};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// What to copy, and where to.
#[derive(Debug, Clone)]
pub struct Options {
    /// Anything DiskWitness opens: a drive, a volume, an image, a virtual disk.
    /// A shadow copy that is being shown (`rx_fs::vss::show`) is what is copied.
    pub source: PathBuf,
    /// Copy only the partition with this number (`rx_partition::volumes`).
    pub partition: Option<usize>,
    /// The new file. Its name must end in the format's name.
    pub out: PathBuf,
    pub format: Format,
    /// Read the finished file back and compare.
    pub verify: bool,
    /// Copy volumes that were unlocked (`rx_crypt::unlock`) without their
    /// encryption. Otherwise they are copied as they are, encrypted.
    pub decrypted: bool,
    /// Mark the finished file read-only, to keep it as evidence.
    pub read_only: bool,
    /// Start even if the file may not fit. It is removed if it does not.
    pub even_if_tight: bool,
}

impl Options {
    pub fn new(source: impl Into<PathBuf>, out: impl Into<PathBuf>, format: Format) -> Self {
        Options {
            source: source.into(),
            partition: None,
            out: out.into(),
            format,
            verify: false,
            decrypted: false,
            read_only: false,
            even_if_tight: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum About {
    /// The source was in use, so the copy may not be of one moment.
    InUse,
    /// (Part of) the copy is an earlier state of the drive.
    Snapshot,
    Encrypted,
    Decrypted,
    /// One volume behind a new partition table; no computer starts from it.
    DataDisk,
    /// The drive does not look like one that a computer starts from.
    NotBootable,
    Unreadable,
    Layout,
    ReadOnly,
}

/// Something the user must be told.
#[derive(Debug, Clone, Serialize)]
pub struct Note {
    pub about: About,
    pub text: String,
}

/// What a conversion will do. From [`check`], before anything is written.
#[derive(Debug, Clone, Serialize)]
pub struct Check {
    /// Size of the new disk as the virtual machine sees it.
    pub disk_size: u64,
    /// Size of the file if the source holds no empty blocks.
    pub largest_file: u64,
    /// Free space at the destination, if known.
    pub free: Option<u64>,
    pub gpt: bool,
    /// The disk looks like one that a computer starts from.
    pub bootable: bool,
    pub notes: Vec<Note>,
}

/// A finished virtual disk.
#[derive(Debug, Clone, Serialize)]
pub struct Converted {
    pub path: PathBuf,
    pub format: Format,
    pub disk_size: u64,
    pub file_size: u64,
    /// SHA-256 of the whole disk as the virtual machine sees it.
    pub sha256: String,
    /// The file was read back and gave the same SHA-256.
    pub verified: bool,
    pub gpt: bool,
    pub bootable: bool,
    /// Bytes that could not be read and are zeros in the copy.
    pub unreadable_bytes: u64,
    /// Where they are on the source: offset and length. At most
    /// [`MOST_RANGES`]; `unreadable_ranges` counts them all.
    pub unreadable: Vec<(u64, u64)>,
    pub unreadable_ranges: u64,
    pub notes: Vec<Note>,
}

pub const MOST_RANGES: usize = 100_000;
const CHUNK: u64 = MIB;

struct Ready {
    src: FileSource,
    head: Vec<u8>,
    /// Where on the source the copied part starts, and its length.
    start: u64,
    len: u64,
    tail: (u64, Vec<u8>),
    size: u64,
    sector: u32,
    largest: u64,
    about: Check,
}

/// Look at the source and the destination without writing anything.
pub fn check(o: &Options) -> Result<Check> {
    Ok(prepare(o)?.about)
}

/// Make the virtual disk. `progress` gets what is being done, how far it is
/// and the total; returning false stops, which gives `None`. After a stop or
/// an error the unfinished file is removed.
pub fn convert(
    o: &Options,
    mut progress: impl FnMut(&str, u64, u64) -> bool,
) -> Result<Option<Converted>> {
    let r = prepare(o)?;
    let file = std::fs::File::create_new(&o.out)
        .with_context(|| format!("creating {}", o.out.display()))?;
    let unfinished = Unfinished::new(&o.out);
    let mut out = Writer::new(file, o.format, r.size, r.sector, r.largest)?;
    let mut read = Careful::new(&r.src);
    let mut sum = Sha256::new();
    let mut buf = vec![0; CHUNK as usize];
    let mut off = 0;
    while off < r.size {
        if !progress("copying", off, r.size) {
            return Ok(None);
        }
        let b = &mut buf[..CHUNK.min(r.size - off) as usize];
        b.fill(0);
        let mut go = || progress("copying", off, r.size);
        if !r.fill(off, b, &mut read, &mut go)? {
            return Ok(None);
        }
        sum.update(&*b);
        out.put(off, b).map_err(|e| explain(e, r.largest))?;
        off += b.len() as u64;
    }
    let name = o.out.file_name().unwrap_or_default().to_string_lossy();
    let file_size = out.finish(&name).map_err(|e| explain(e, r.largest))?;
    let sha256 = hex::encode(sum.finalize());

    if o.verify {
        let Some(back) = hash_disk(&o.out, &mut progress)? else {
            return Ok(None);
        };
        ensure!(
            back == sha256,
            "the finished file does not hold what was read from the source, so it was removed; the destination drive may be failing"
        );
    }

    let mut notes = r.about.notes;
    if read.bytes > 0 {
        notes.push(Note {
            about: About::Unreadable,
            text: format!(
                "{} bytes in {} place(s) of the source could not be read. They are zeros in the copy, so files that used them are damaged.",
                read.bytes, read.ranges
            ),
        });
    }
    place::give_to_user(&o.out);
    if o.read_only {
        let mut p = std::fs::metadata(&o.out)?.permissions();
        p.set_readonly(true);
        std::fs::set_permissions(&o.out, p).context("marking the file read-only")?;
        notes.push(Note {
            about: About::ReadOnly,
            text: "The file is marked read-only. A virtual machine must write to its disk, so attach a copy of this file and keep this one.".into(),
        });
    }
    unfinished.keep();
    Ok(Some(Converted {
        path: std::path::absolute(&o.out)?,
        format: o.format,
        disk_size: r.size,
        file_size,
        sha256,
        verified: o.verify,
        gpt: r.about.gpt,
        bootable: r.about.bootable,
        unreadable_bytes: read.bytes,
        unreadable: read.bad,
        unreadable_ranges: read.ranges,
        notes,
    }))
}

/// SHA-256 of the disk inside a virtual disk file. `None` when stopped.
pub fn hash_disk(
    path: &Path,
    mut progress: impl FnMut(&str, u64, u64) -> bool,
) -> Result<Option<String>> {
    let d = rx_media::vdisk::open(path)?.context("this file is not a virtual disk")?;
    let mut sum = Sha256::new();
    let mut buf = vec![0; CHUNK as usize];
    let mut off = 0;
    while off < d.size() {
        if !progress("checking", off, d.size()) {
            return Ok(None);
        }
        let b = &mut buf[..CHUNK.min(d.size() - off) as usize];
        d.read_at(off, b)
            .with_context(|| format!("reading {} back", path.display()))?;
        sum.update(&*b);
        off += b.len() as u64;
    }
    Ok(Some(hex::encode(sum.finalize())))
}

fn explain(e: anyhow::Error, largest: u64) -> anyhow::Error {
    use std::io::ErrorKind::{FileTooLarge, StorageFull};
    match e.downcast_ref::<std::io::Error>().map(|e| e.kind()) {
        Some(FileTooLarge) if largest < u64::MAX => anyhow::anyhow!(place::TOO_BIG),
        Some(StorageFull) => anyhow::anyhow!(
            "the destination drive is full; the unfinished file was removed. Choose a drive with more free space"
        ),
        _ => e.context("writing the virtual disk"),
    }
}

impl Ready {
    /// Fill `buf`, which is all zeros, with the new disk's data at `off`.
    fn fill(
        &self,
        off: u64,
        buf: &mut [u8],
        read: &mut Careful,
        go: &mut dyn FnMut() -> bool,
    ) -> Result<bool> {
        let end = off + buf.len() as u64;
        let head = self.head.len() as u64;
        // The part of `buf` that lies in `from..from + len` of the disk.
        let part = |from: u64, len: u64| {
            let (a, b) = (from.max(off), (from + len).min(end));
            (a < b).then(|| ((a - off) as usize..(b - off) as usize, a - from))
        };
        if let Some((r, at)) = part(0, head) {
            let n = r.len();
            buf[r].copy_from_slice(&self.head[at as usize..at as usize + n]);
        }
        if let Some((r, at)) = part(self.tail.0, self.tail.1.len() as u64) {
            put(
                buf,
                r.start,
                &self.tail.1[at as usize..at as usize + r.len()],
            );
        }
        match part(head, self.len) {
            Some((r, at)) => read.read(self.start + at, &mut buf[r], go),
            None => Ok(true),
        }
    }
}

/// Reads around bad sectors and remembers them.
struct Careful<'a> {
    src: &'a dyn BlockSource,
    bad: Vec<(u64, u64)>,
    ranges: u64,
    bytes: u64,
    end: Option<u64>,
    good: Option<u64>,
}

impl<'a> Careful<'a> {
    fn new(src: &'a dyn BlockSource) -> Self {
        Careful {
            src,
            bad: vec![],
            ranges: 0,
            bytes: 0,
            end: None,
            good: None,
        }
    }

    /// False if `go` said to stop.
    fn read(&mut self, at: u64, buf: &mut [u8], go: &mut dyn FnMut() -> bool) -> Result<bool> {
        if self.src.read_at(at, buf).is_ok() {
            self.good = Some(at);
            return Ok(true);
        }
        let mut any = false;
        for (i, part) in buf.chunks_mut(SECTOR as usize).enumerate() {
            if i % 64 == 63 && !go() {
                return Ok(false);
            }
            let at = at + i as u64 * SECTOR;
            // A second try often helps.
            if (0..2).any(|_| self.src.read_at(at, part).is_ok()) {
                any = true;
                self.good = Some(at);
                continue;
            }
            part.fill(0);
            let n = part.len() as u64;
            self.bytes += n;
            if self.end == Some(at) {
                if self.ranges as usize <= self.bad.len() {
                    if let Some(l) = self.bad.last_mut() {
                        l.1 += n;
                    }
                }
            } else {
                self.ranges += 1;
                if self.bad.len() < MOST_RANGES {
                    self.bad.push((at, n));
                }
            }
            self.end = Some(at + n);
        }
        if !any {
            // One long bad spot, or is the drive gone?
            let mut b = [0; SECTOR as usize];
            let alive = self
                .good
                .is_none_or(|g| (0..3).any(|_| self.src.read_at(g, &mut b[..1]).is_ok()));
            ensure!(
                alive,
                "the source stopped answering at byte {at}; it may have been unplugged. Nothing was kept"
            );
        }
        Ok(true)
    }
}

/// The source with the shadow copy that is shown and, if asked for, with the
/// volumes that were unlocked. Returns the start of what is decrypted.
fn open_source(o: &Options, notes: &mut Vec<Note>, live: bool) -> Result<(FileSource, Vec<u64>)> {
    let mut keep = Vec::new();
    let mut clear = Vec::new();
    for v in overlay::for_path(&o.source) {
        match v.volume.snapshot_of() {
            Some((n, under)) => {
                ensure!(
                    under.is_none() || o.decrypted,
                    "a shadow copy of an encrypted volume can only be copied decrypted"
                );
                if under.is_some() {
                    clear.push(v.start);
                }
                notes.push(Note {
                    about: About::Snapshot,
                    text: format!(
                        "The volume at byte {} is copied as it was in shadow copy {n}, all of one moment. Everything else is as it is now.",
                        v.start
                    ),
                });
                keep.push(if live { steady(&o.source, n, v)? } else { v });
            }
            None if o.decrypted => {
                clear.push(v.start);
                keep.push(v);
            }
            None => {}
        }
    }
    ensure!(
        !o.decrypted || !clear.is_empty(),
        "no encrypted volume on this source was unlocked"
    );
    let src = FileSource::open_with(&o.source, keep)
        .with_context(|| format!("opening {}", o.source.display()))?;
    Ok((src, clear))
}

/// On a drive in use, blocks move into the shadow copy while it is being read,
/// and our own reading of its records grows out of date. Windows keeps up, so
/// read the copy through Windows.
#[cfg(windows)]
fn steady(source: &Path, number: usize, v: Overlay) -> Result<Overlay> {
    use std::sync::Arc;
    struct Device(FileSource);
    impl overlay::Decrypt for Device {
        fn read(&self, at: u64, buf: &mut [u8], below: overlay::ReadBelow) -> rx_media::Result<()> {
            // The last sectors of a partition can lie outside the volume.
            let n = self.0.size().saturating_sub(at).min(buf.len() as u64) as usize;
            let (own, rest) = buf.split_at_mut(n);
            if !own.is_empty() {
                self.0.read_at(at, own)?;
            }
            if !rest.is_empty() {
                below(at + n as u64, rest)?;
            }
            Ok(())
        }
    }
    let id = rx_fs::vss::list(source)?
        .into_iter()
        .find(|s| s.number == number)
        .context("the shadow copy is gone")?
        .id;
    let all = crate::tools::powershell(
        "@{found=@(Get-CimInstance Win32_ShadowCopy | ForEach-Object { @{id=\"$($_.ID)\";device=\"$($_.DeviceObject)\"} })}",
        &[],
    )
    .context("asking Windows for its shadow copies")?;
    let device = all["found"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|s| {
            s["id"]
                .as_str()
                .is_some_and(|x| x.trim_matches(['{', '}']).eq_ignore_ascii_case(&id))
        })
        .and_then(|s| s["device"].as_str())
        .context("Windows does not offer this shadow copy, and reading it from a drive in use is not safe; choose another one")?;
    let volume = Arc::new(Device(FileSource::open_raw(device)?));
    ensure!(
        volume.0.size() > 0,
        "Windows does not say how large the shadow copy is"
    );
    Ok(Overlay { volume, ..v })
}

#[cfg(not(windows))]
fn steady(_: &Path, _: usize, v: Overlay) -> Result<Overlay> {
    Ok(v)
}

fn prepare(o: &Options) -> Result<Ready> {
    let ext = o.format.name();
    ensure!(
        o.out
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case(ext)),
        "the name of the new file must end in .{ext}"
    );
    ensure!(
        o.out.symlink_metadata().is_err(),
        "{} already exists; choose another name",
        o.out.display()
    );
    let out = std::path::absolute(&o.out)?;
    let dir = out.parent().context("this is not a file name")?;
    ensure!(dir.is_dir(), "the folder {} does not exist", dir.display());
    ensure!(
        !place::on_source(&o.source, &out)?,
        "{} is on the drive that is being copied; choose another drive",
        o.out.display()
    );

    let mut notes = Vec::new();
    let mut note = |about, text: String| notes.push(Note { about, text });
    let used = place::in_use(&o.source);
    if !used.volumes.is_empty() {
        note(
            About::InUse,
            format!(
                "This drive is in use ({}{}). It can change while it is copied: files that are open or changed meanwhile may be damaged in the copy, and the file system may need a repair when it is first used. For an exact copy, connect the drive to another computer or start this one from a rescue stick; on Windows, a shadow copy gives one volume as it was at one moment.",
                used.volumes.join(", "),
                if used.system { "; it runs this computer" } else { "" }
            ),
        );
    }
    let (src, clear) = open_source(o, &mut notes, !used.volumes.is_empty())?;
    let mut note = |about, text: String| notes.push(Note { about, text });
    ensure!(
        src.size() > 0,
        "the size of the source is not known, or it is empty"
    );

    // Encrypted volumes that stay encrypted in the copy.
    let locked: Vec<_> = rx_crypt::find(&o.source)
        .unwrap_or_default()
        .into_iter()
        .filter(|l| !clear.contains(&l.offset))
        .collect();
    let locked_at = |at: u64| locked.iter().find(|l| l.offset == at).map(|l| l.kind);
    let bare = locked_at(0).is_some()
        || rx_fs::bootsector::identify(&src.read_vec(0, 512).unwrap_or_default()).is_some();
    let table = if bare {
        vec![]
    } else {
        rx_partition::volumes(&src)
            .map(|t| t.partitions)
            .unwrap_or_default()
    };
    let slice = |start: u64, len: u64| SliceSource {
        inner: &src,
        start,
        len,
    };

    let one: Option<(u64, u64, Kind)> = match o.partition {
        Some(n) => {
            let p = table
                .iter()
                .find(|p| p.index == n)
                .with_context(|| format!("there is no partition {n} on this source"))?;
            let start = p.start_lba.checked_mul(SECTOR).unwrap_or(u64::MAX);
            ensure!(
                start < src.size() && p.sectors > 0,
                "partition {n} lies outside the drive"
            );
            let len = p.sectors.saturating_mul(SECTOR).min(src.size() - start);
            let kind = table::identify(&slice(start, len), locked_at(start));
            Some((start, len, kind.unwrap_or_else(table::unknown)))
        }
        None if table.iter().any(|p| p.scheme != Scheme::Lvm) => None,
        None => table::identify(&slice(0, src.size()), locked_at(0)).map(|k| (0, src.size(), k)),
    };

    let (start, len) = one.as_ref().map_or((0, src.size()), |p| (p.0, p.1));
    for l in &locked {
        if l.offset < start || l.offset - start >= len {
            continue;
        }
        note(
            About::Encrypted,
            format!(
                "The {} volume at byte {} stays encrypted in the copy. The virtual machine will ask for its {}; have it ready before you start.",
                l.kind,
                l.offset,
                if l.kind == "BitLocker" { "recovery key" } else { "passphrase" }
            ),
        );
    }
    if clear.iter().any(|&c| c >= start && c - start < len) {
        note(
            About::Decrypted,
            "The copy is NOT encrypted: anyone who has the file can read it.".into(),
        );
    }

    let (sector, gpt, bootable, head, tail, size);
    if let Some((_, _, kind)) = &one {
        let w = table::wrap(kind, len);
        note(
            About::DataDisk,
            format!(
                "This is one volume ({}) behind a new {} partition table: a data disk to add to a virtual machine that already has a system. To start Windows or Linux from the copy, convert the whole drive.",
                kind.name,
                if w.gpt { "GPT" } else { "MBR" }
            ),
        );
        (sector, gpt, bootable) = (kind.sector, w.gpt, false);
        (head, tail, size) = (w.head, w.tail, w.size);
    } else {
        sector = sector_size(&src, &table);
        gpt = sector == 4096 && magic(&src, 4096) || table.iter().any(|p| p.scheme == Scheme::Gpt);
        bootable = starts(&table);
        size = src.size().next_multiple_of(sector as u64);
        (head, tail) = (vec![], (size, vec![]));
        if table.is_empty() && sector == 512 {
            note(
                About::Layout,
                "No partition table or known file system was found; the source is copied as it is."
                    .into(),
            );
        } else if !bootable && sector == 512 {
            note(
                About::NotBootable,
                "This drive has no partition that a computer starts from, so it is a data disk: add it to a virtual machine that already has a system.".into(),
            );
        }
    }
    ensure!(
        sector == 512 || o.format == Format::Vhdx,
        "this drive has sectors of 4096 bytes, which only VHDX files (Hyper-V) can hold"
    );
    ensure!(
        size <= o.format.max_disk(),
        "a {} file cannot hold a disk of this size; use VHDX (Hyper-V) or VDI (VirtualBox)",
        ext.to_uppercase()
    );

    let most = largest_file(o.format, size);
    let room = place::room(dir);
    let largest = room.as_ref().map_or(u64::MAX, |r| r.largest);
    if let (Some(r), false) = (&room, o.even_if_tight) {
        let gib = |n: u64| n as f64 / (1u64 << 30) as f64;
        if most > r.largest {
            bail!("the destination is a FAT32 drive, where a file can be at most 4 GB, and this one can grow to {:.1} GiB. Save it on a drive with NTFS, exFAT or another modern file system", gib(most));
        }
        if most > r.free {
            bail!("the file can grow to {:.1} GiB, but the destination has {:.1} GiB free. Empty parts of the drive take no space, so it may still fit: you can choose to try anyway", gib(most), gib(r.free));
        }
    }
    // A volume read from a shadow copy does not change.
    if overlay::for_path(&o.source).iter().any(|v| {
        v.volume.snapshot_of().is_some() && v.start <= start && start + len <= v.start + v.len
    }) {
        notes.retain(|n| n.about != About::InUse);
    }
    let about = Check {
        disk_size: size,
        largest_file: most,
        free: room.map(|r| r.free),
        gpt,
        bootable,
        notes,
    };
    Ok(Ready {
        src,
        head,
        start,
        len,
        tail,
        size,
        sector,
        largest,
        about,
    })
}

fn magic(src: &dyn BlockSource, at: u64) -> bool {
    src.read_vec(at, 8).is_ok_and(|b| b == b"EFI PART")
}

/// Does the table have a partition that computers start from?
fn starts(table: &[Partition]) -> bool {
    table.iter().any(|p| match p.scheme {
        Scheme::Mbr => p.bootable,
        Scheme::Gpt => p.type_name == "EFI System",
        Scheme::Lvm => false,
    })
}

/// Partition tables count in sectors, so a copy needs sectors of the same size.
fn sector_size(src: &dyn BlockSource, table: &[Partition]) -> u32 {
    if magic(src, 512) {
        return 512;
    }
    let boot = |at: Option<u64>| {
        at.and_then(|a| src.read_vec(a, 512).ok())
            .is_some_and(|b| rx_fs::bootsector::identify(&b).is_some())
    };
    let large = magic(src, 4096)
        || table.iter().any(|p| {
            p.scheme == Scheme::Mbr
                && boot(p.start_lba.checked_mul(4096))
                && !boot(p.start_lba.checked_mul(512))
        });
    if large {
        4096
    } else {
        512
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rx_media::{MediaError, MemSource};

    fn image(dir: &Path, name: &str, data: &[u8]) -> PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, data).unwrap();
        p
    }

    /// The first sector of an NTFS volume, then a pattern.
    fn ntfs(len: usize) -> Vec<u8> {
        let mut d: Vec<u8> = (0..len).map(|i| (i / 512 % 251) as u8).collect();
        d[..512].fill(0);
        put(&mut d, 3, b"NTFS    ");
        put(&mut d, 11, &512u16.to_le_bytes());
        d[13] = 8;
        put(&mut d, 40, &((len / 512) as u64).to_le_bytes());
        put(&mut d, 510, &[0x55, 0xAA]);
        d
    }

    fn read(p: &Path) -> Vec<u8> {
        let s = FileSource::open_raw(p).unwrap();
        s.read_vec(0, s.size() as usize).unwrap()
    }

    fn has(notes: &[Note], a: About) -> bool {
        notes.iter().any(|n| n.about == a)
    }

    #[test]
    fn a_volume_gets_a_partition_table() {
        let t = tempfile::tempdir().unwrap();
        let data = ntfs(3 * MIB as usize + 512);
        let src = image(t.path(), "vol.img", &data);
        for f in Format::ALL {
            let out = t.path().join(format!("a.{}", f.name()));
            let mut o = Options::new(&src, &out, f);
            o.verify = true;
            let c = convert(&o, |_, _, _| true).unwrap().unwrap();
            assert!(c.verified && !c.gpt && !c.bootable);
            assert!(has(&c.notes, About::DataDisk));
            assert_eq!(c.disk_size, 5 * MIB);
            let back = read(&out);
            assert!(back[MIB as usize..][..data.len()] == data);
            assert_eq!(c.sha256, hex::encode(Sha256::digest(&back)));
            // Never twice to the same name.
            assert!(convert(&o, |_, _, _| true).is_err());
            assert!(out.exists());
        }
        assert!(std::fs::read(&src).unwrap() == data);
    }

    #[test]
    fn whole_drives_and_their_partitions() {
        let t = tempfile::tempdir().unwrap();
        let vol = ntfs(2 * MIB as usize);
        let w = table::wrap(&table::unknown(), vol.len() as u64);
        let mut disk = w.head.clone();
        disk.extend(&vol);
        // Not a whole number of sectors: an image that was cut off.
        disk.extend([5; 700]);
        let src = image(t.path(), "disk.img", &disk);
        let mut o = Options::new(&src, t.path().join("w.vmdk"), Format::Vmdk);
        let c = convert(&o, |_, _, _| true).unwrap().unwrap();
        assert!(has(&c.notes, About::NotBootable) && !has(&c.notes, About::DataDisk));
        let back = read(&o.out);
        assert!(back[..disk.len()] == disk);
        assert_eq!(back.len(), disk.len().next_multiple_of(512));

        o.partition = Some(1);
        o.out = t.path().join("p.vmdk");
        let c = convert(&o, |_, _, _| true).unwrap().unwrap();
        assert!(has(&c.notes, About::DataDisk));
        assert!(read(&o.out)[MIB as usize..][..vol.len()] == vol);
        o.partition = Some(4);
        o.out = t.path().join("q.vmdk");
        assert!(convert(&o, |_, _, _| true).is_err());
        assert!(!o.out.exists());
    }

    #[test]
    fn stopping_leaves_nothing() {
        let t = tempfile::tempdir().unwrap();
        let src = image(t.path(), "vol.img", &ntfs(4 * MIB as usize));
        for phase in ["copying", "checking"] {
            let mut o = Options::new(&src, t.path().join("s.vdi"), Format::Vdi);
            o.verify = true;
            let r = convert(&o, |p, done, _| p != phase || done < MIB).unwrap();
            assert!(r.is_none() && !o.out.exists());
        }
        let o = Options::new(&src, t.path().join("s.vdi"), Format::Vmdk);
        assert!(check(&o).unwrap_err().to_string().contains(".vmdk"));
    }

    #[test]
    fn read_only_result() {
        let t = tempfile::tempdir().unwrap();
        let src = image(t.path(), "vol.img", &ntfs(MIB as usize));
        let mut o = Options::new(&src, t.path().join("r.vdi"), Format::Vdi);
        o.read_only = true;
        let c = convert(&o, |_, _, _| true).unwrap().unwrap();
        assert!(has(&c.notes, About::ReadOnly));
        assert!(std::fs::metadata(&o.out).unwrap().permissions().readonly());
    }

    #[test]
    fn large_sectors_need_vhdx() {
        let t = tempfile::tempdir().unwrap();
        let mut d = ntfs(2 * MIB as usize);
        put(&mut d, 11, &4096u16.to_le_bytes());
        let src = image(t.path(), "vol.img", &d);
        let o = Options::new(&src, t.path().join("a.vdi"), Format::Vdi);
        assert!(check(&o).unwrap_err().to_string().contains("4096"));
        let o = Options::new(&src, t.path().join("a.vhdx"), Format::Vhdx);
        assert!(convert(&o, |_, _, _| true).unwrap().unwrap().gpt);
        assert!(read(&o.out)[MIB as usize..][..d.len()] == d);
    }

    /// Sectors in these ranges cannot be read. After `dies`, none can.
    struct Flaky(MemSource, Vec<(u64, u64)>, u64);
    impl BlockSource for Flaky {
        fn size(&self) -> u64 {
            self.0.size()
        }
        fn read_at(&self, o: u64, b: &mut [u8]) -> rx_media::Result<()> {
            use std::sync::atomic::{AtomicBool, Ordering};
            static GONE: AtomicBool = AtomicBool::new(false);
            let end = o + b.len() as u64;
            if end > self.2 {
                GONE.store(true, Ordering::Relaxed);
            }
            let gone = self.2 < u64::MAX && GONE.load(Ordering::Relaxed);
            if gone || self.1.iter().any(|r| o < r.0 + r.1 && r.0 < end) {
                return Err(MediaError::Io {
                    offset: o,
                    source: std::io::Error::other("bad"),
                });
            }
            self.0.read_at(o, b)
        }
        fn describe(&self) -> String {
            "flaky".into()
        }
    }
    fn flaky(bad: &[(u64, u64)], dies: u64) -> Flaky {
        let data = vec![7; 4 * MIB as usize];
        let m = MemSource {
            name: String::new(),
            data,
        };
        Flaky(m, bad.to_vec(), dies)
    }

    #[test]
    fn bad_sectors_are_zeroed_and_listed() {
        // The second range goes over the edge between two reads.
        let s = flaky(&[(1024, 512), (MIB - 512, 1536)], u64::MAX);
        let mut r = Careful::new(&s);
        let mut all = vec![];
        for i in 0..4 {
            let mut b = vec![1; MIB as usize];
            assert!(r.read(i * MIB, &mut b, &mut || true).unwrap());
            all.extend(b);
        }
        assert_eq!(r.bad, [(1024, 512), (MIB - 512, 1536)]);
        assert_eq!((r.bytes, r.ranges), (2048, 2));
        assert!(all[1024..1536].iter().all(|&b| b == 0));
        assert_eq!(all.iter().filter(|&&b| b == 0).count(), 2048);
        assert!(!r.read(0, &mut all[..MIB as usize], &mut || false).unwrap());
    }

    #[test]
    fn an_unplugged_drive_is_not_a_bad_spot() {
        let s = flaky(&[], 2 * MIB);
        let mut r = Careful::new(&s);
        let mut b = vec![0; MIB as usize];
        r.read(0, &mut b, &mut || true).unwrap();
        r.read(MIB, &mut b, &mut || true).unwrap();
        let e = r.read(2 * MIB, &mut b, &mut || true).unwrap_err();
        assert!(e.to_string().contains("unplugged"));
    }
}
