//! Tape drives. They are opened for reading only, and only asked to move the
//! tape and to give blocks as they were written.

use crate::Reel;
use anyhow::Result;
use std::path::Path;

/// Give up after this many unreadable blocks in a row.
#[cfg(any(target_os = "linux", windows))]
const HOPELESS: u32 = 64;

pub fn is_drive(path: &Path) -> bool {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::FileTypeExt;
        std::fs::metadata(path).is_ok_and(|m| m.file_type().is_char_device())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let p = path.to_string_lossy().to_ascii_lowercase();
        p.strip_prefix(r"\\.\tape")
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()))
    }
}

#[cfg(any(target_os = "linux", windows))]
pub fn open(path: &Path) -> Result<Box<dyn Reel>> {
    Ok(Box::new(Drive::open(path)?))
}

#[cfg(not(any(target_os = "linux", windows)))]
pub fn open(_: &Path) -> Result<Box<dyn Reel>> {
    anyhow::bail!("tape drives can be read on Linux and Windows only; images work everywhere")
}

#[cfg(target_os = "linux")]
use linux as system;
#[cfg(windows)]
use win as system;

#[cfg(any(target_os = "linux", windows))]
use reading::Drive;

/// The part that is the same on both systems.
#[cfg(any(target_os = "linux", windows))]
mod reading {
    use super::{system, HOPELESS};
    use crate::{Object, Reel, MAX_BLOCK};
    use anyhow::{bail, Context, Result};
    use std::fs::File;
    use std::io::Read;
    use std::path::Path;

    /// What an error from a read means.
    pub enum Trouble {
        Mark,
        End,
        /// The block does not fit in the buffer.
        Larger,
        /// The system cannot read this much at once; the tape did not move.
        TooMuch,
        Unreadable,
    }

    pub struct Drive {
        name: String,
        file: File,
        buf: Vec<u8>,
        /// The most the system reads at once, as far as is known.
        most: usize,
        /// Size of every block, if the drive has it fixed.
        fixed: Option<usize>,
        partition: u32,
        partitions: u32,
        block: u64,
        /// Unreadable blocks in a row.
        failed: u32,
        /// Lost blocks still to be reported.
        lost: u64,
        /// The last read gave nothing.
        nothing: bool,
        notes: Vec<String>,
    }

    impl Drive {
        pub fn open(path: &Path) -> Result<Self> {
            let name = path.display().to_string();
            let file = File::open(path)
                .with_context(|| format!("opening {name} (is a tape loaded? administrator?)"))?;
            let fixed = system::any_block_size(&file);
            let partitions = system::partitions(&file).clamp(1, 4);
            let mut d = Self {
                name,
                file,
                buf: vec![0; fixed.unwrap_or(1 << 20).clamp(1, MAX_BLOCK)],
                most: MAX_BLOCK,
                fixed,
                partition: u32::MAX,
                partitions,
                block: 0,
                failed: 0,
                lost: 0,
                nothing: false,
                notes: Vec::new(),
            };
            d.seek(0, 0)?;
            Ok(d)
        }

        /// Past an unreadable block; false if the tape cannot get there.
        fn pass(&mut self) -> bool {
            self.failed += 1;
            if self.failed > HOPELESS {
                self.notes.push(format!(
                    "stopped at block {}: {HOPELESS} unreadable blocks in a row",
                    self.block
                ));
                return false;
            }
            let next = self.block + 1;
            match system::place(&self.file) {
                Some(b) if b > next => {
                    self.lost = b - next;
                    self.block = next;
                    true
                }
                Some(b) if b == next => {
                    self.block = next;
                    true
                }
                _ => {
                    let ok = system::seek(&self.file, None, next).is_ok();
                    self.block = next;
                    if !ok {
                        self.notes
                            .push(format!("the drive cannot get past block {}", next - 1));
                    }
                    ok
                }
            }
        }
    }

    impl Reel for Drive {
        fn name(&self) -> String {
            self.name.clone()
        }

        fn partitions(&mut self) -> u32 {
            self.partitions
        }

        fn block(&self) -> u64 {
            self.block
        }

        fn seek(&mut self, partition: u32, block: u64) -> Result<()> {
            if partition >= self.partitions {
                bail!("this tape has {} partition(s)", self.partitions);
            }
            if (partition, block) == (self.partition, self.block) && self.lost == 0 {
                return Ok(());
            }
            let change = (partition != self.partition && self.partitions > 1).then_some(partition);
            system::seek(&self.file, change, block)
                .with_context(|| format!("going to block {block} of partition {partition}"))?;
            (self.partition, self.block) = (partition, block);
            (self.failed, self.lost) = (0, 0);
            Ok(())
        }

        fn read(&mut self) -> Result<Object> {
            if self.lost > 0 {
                self.lost -= 1;
                self.block += 1;
                return Ok(Object::Bad(Vec::new()));
            }
            loop {
                let trouble = match self.file.read(&mut self.buf) {
                    Ok(0) => {
                        // Both a mark and the end give nothing; only a mark
                        // takes up a place.
                        let twice = std::mem::replace(&mut self.nothing, true);
                        match system::place(&self.file) {
                            Some(b) if b <= self.block => Trouble::End,
                            None if twice => Trouble::End,
                            _ => Trouble::Mark,
                        }
                    }
                    Ok(n) => {
                        self.block += 1;
                        self.failed = 0;
                        self.nothing = false;
                        return Ok(Object::Data(self.buf[..n].to_vec()));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => {
                        let t = system::meaning(&e);
                        if matches!(t, Trouble::Unreadable) && self.failed == 0 {
                            self.notes.push(format!("block {}: {e}", self.block));
                        }
                        t
                    }
                };
                match trouble {
                    Trouble::Mark => {
                        self.block += 1;
                        self.failed = 0;
                        return Ok(Object::Mark);
                    }
                    Trouble::End => return Ok(Object::End),
                    Trouble::Larger if self.fixed.is_none() && self.buf.len() < self.most => {
                        self.buf = vec![0; (self.buf.len() * 2).min(self.most)];
                        system::seek(&self.file, None, self.block)?;
                    }
                    Trouble::TooMuch if self.fixed.is_none() && self.buf.len() > 4096 => {
                        self.most = self.buf.len() / 2;
                        self.buf = vec![0; self.most];
                    }
                    _ => {
                        if !self.pass() {
                            return Ok(Object::End);
                        }
                        return Ok(Object::Bad(Vec::new()));
                    }
                }
            }
        }

        fn to_mark(&mut self) -> Result<bool> {
            self.lost = 0;
            if system::to_mark(&self.file).is_ok() {
                if let Some(b) = system::place(&self.file) {
                    self.block = b;
                    return Ok(true);
                }
            }
            // The drive could not do it in one go, or cannot tell where it is.
            if system::seek(&self.file, None, self.block).is_err() {
                return Ok(false);
            }
            loop {
                match self.read()? {
                    Object::Mark => return Ok(true),
                    Object::End => return Ok(false),
                    _ => {}
                }
            }
        }

        fn notes(&mut self) -> Vec<String> {
            std::mem::take(&mut self.notes)
        }
    }
}

/// The st driver: see st(4).
#[cfg(target_os = "linux")]
mod linux {
    use super::reading::Trouble;
    use std::fs::File;
    use std::io::{Error, Result};
    use std::os::fd::AsRawFd;

    #[repr(C)]
    struct Operation {
        op: libc::c_short,
        count: libc::c_int,
    }

    #[repr(C)]
    #[derive(Default)]
    struct Status {
        kind: libc::c_long,
        partition: libc::c_long,
        /// Density and block size.
        medium: libc::c_long,
        state: libc::c_long,
        error: libc::c_long,
        file: libc::c_int,
        block: libc::c_int,
    }

    const FORWARD_MARKS: libc::c_short = 1;
    const SET_BLOCK: libc::c_short = 20;
    const SEEK: libc::c_short = 22;
    const SET_OPTIONS: libc::c_short = 24;
    const SET_PARTITION: libc::c_short = 33;
    /// Switch on: use partitions, count blocks as they were written.
    const OPTIONS: libc::c_int = 0x3000_0000 | 0x400 | 0x800;

    /// The number of a request: 1 writes to the kernel, 2 reads from it.
    const fn request(way: u32, number: u32, size: usize) -> u32 {
        way << 30 | (size as u32) << 16 | (b'm' as u32) << 8 | number
    }

    fn call<T>(f: &File, request: u32, data: &mut T) -> Result<()> {
        // SAFETY: `data` lives through the call and has the size that is part
        // of the request number.
        let r = unsafe { libc::ioctl(f.as_raw_fd(), request as _, data as *mut T) };
        if r < 0 {
            return Err(Error::last_os_error());
        }
        Ok(())
    }

    fn operation(f: &File, op: libc::c_short, count: libc::c_int) -> Result<()> {
        let mut o = Operation { op, count };
        call(f, request(1, 1, size_of::<Operation>()), &mut o)
    }

    /// Ask for blocks of any size; gives the size if the drive has it fixed.
    pub fn any_block_size(f: &File) -> Option<usize> {
        // Only the administrator may set options, and most tapes do without.
        let _ = operation(f, SET_OPTIONS, OPTIONS);
        if operation(f, SET_BLOCK, 0).is_ok() {
            return None;
        }
        let mut s = Status::default();
        call(f, request(2, 2, size_of::<Status>()), &mut s).ok()?;
        Some((s.medium & 0xff_ffff) as usize).filter(|n| *n > 0)
    }

    pub fn partitions(f: &File) -> u32 {
        let mut n = 1;
        while n < 4 && operation(f, SET_PARTITION, n).is_ok() {
            n += 1;
        }
        let _ = operation(f, SET_PARTITION, 0);
        n as u32
    }

    pub fn place(f: &File) -> Option<u64> {
        let mut b: libc::c_long = 0;
        call(f, request(2, 3, size_of::<libc::c_long>()), &mut b).ok()?;
        u64::try_from(b).ok()
    }

    pub fn seek(f: &File, partition: Option<u32>, block: u64) -> Result<()> {
        if let Some(p) = partition {
            operation(f, SET_PARTITION, p as libc::c_int)?;
        }
        let block = libc::c_int::try_from(block).map_err(Error::other)?;
        operation(f, SEEK, block)
    }

    pub fn to_mark(f: &File) -> Result<()> {
        operation(f, FORWARD_MARKS, 1)
    }

    pub fn meaning(e: &Error) -> Trouble {
        match e.raw_os_error() {
            Some(libc::ENOMEM) => Trouble::Larger,
            Some(libc::EOVERFLOW | libc::EBUSY | libc::EINVAL) => Trouble::TooMuch,
            Some(libc::ENOSPC | libc::ENXIO | libc::ENODEV | libc::ENOMEDIUM) => Trouble::End,
            _ => Trouble::Unreadable,
        }
    }
}

/// The tape functions of Windows.
#[cfg(windows)]
mod win {
    use super::reading::Trouble;
    use std::ffi::c_void;
    use std::fs::File;
    use std::io::{Error, Result};
    use std::os::windows::io::AsRawHandle;

    #[repr(C)]
    #[derive(Default)]
    struct Medium {
        capacity: i64,
        remaining: i64,
        block_size: u32,
        partitions: u32,
        write_protected: u8,
    }

    const MEDIUM: u32 = 0;
    const LOGICAL_POSITION: u32 = 1;
    const TO_LOGICAL_BLOCK: u32 = 2;
    const TO_MARK: u32 = 6;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetTapeParameters(h: *mut c_void, op: u32, size: *mut u32, info: *mut Medium) -> u32;
        fn SetTapeParameters(h: *mut c_void, op: u32, block_size: *const u32) -> u32;
        fn GetTapePosition(
            h: *mut c_void,
            kind: u32,
            partition: *mut u32,
            low: *mut u32,
            high: *mut u32,
        ) -> u32;
        fn SetTapePosition(
            h: *mut c_void,
            method: u32,
            partition: u32,
            low: u32,
            high: u32,
            immediate: i32,
        ) -> u32;
    }

    fn result(code: u32) -> Result<()> {
        match code {
            0 => Ok(()),
            n => Err(Error::from_raw_os_error(n as i32)),
        }
    }

    fn medium(f: &File) -> Option<Medium> {
        let mut m = Medium::default();
        let mut size = size_of::<Medium>() as u32;
        // SAFETY: `m` is as large as `size` says and lives through the call.
        let r = unsafe { GetTapeParameters(f.as_raw_handle(), MEDIUM, &mut size, &mut m) };
        (r == 0).then_some(m)
    }

    /// Ask for blocks of any size; gives the size if the drive has it fixed.
    pub fn any_block_size(f: &File) -> Option<usize> {
        let any = 0u32;
        // SAFETY: this operation reads one number, the block size.
        if unsafe { SetTapeParameters(f.as_raw_handle(), MEDIUM, &any) } == 0 {
            return None;
        }
        medium(f).map(|m| m.block_size as usize).filter(|n| *n > 0)
    }

    pub fn partitions(f: &File) -> u32 {
        medium(f).map_or(1, |m| m.partitions)
    }

    pub fn place(f: &File) -> Option<u64> {
        let (mut partition, mut low, mut high) = (0, 0, 0);
        let h = f.as_raw_handle();
        // SAFETY: three numbers that live through the call.
        let r =
            unsafe { GetTapePosition(h, LOGICAL_POSITION, &mut partition, &mut low, &mut high) };
        (r == 0).then_some((high as u64) << 32 | low as u64)
    }

    pub fn seek(f: &File, partition: Option<u32>, block: u64) -> Result<()> {
        // Windows counts partitions from 1; 0 stays in this one.
        let p = partition.map_or(0, |p| p + 1);
        let (low, high) = (block as u32, (block >> 32) as u32);
        // SAFETY: only numbers are passed.
        result(unsafe { SetTapePosition(f.as_raw_handle(), TO_LOGICAL_BLOCK, p, low, high, 0) })
    }

    pub fn to_mark(f: &File) -> Result<()> {
        // SAFETY: only numbers are passed.
        result(unsafe { SetTapePosition(f.as_raw_handle(), TO_MARK, 0, 1, 0, 0) })
    }

    pub fn meaning(e: &Error) -> Trouble {
        match e.raw_os_error() {
            Some(1101 | 1103) => Trouble::Mark,
            // End of the tape, no more data, no tape, changed tape.
            Some(1100 | 1104 | 1110 | 1112) => Trouble::End,
            Some(234) => Trouble::Larger,
            // Invalid parameter, not enough resources.
            Some(87 | 1450) => Trouble::TooMuch,
            _ => Trouble::Unreadable,
        }
    }
}
