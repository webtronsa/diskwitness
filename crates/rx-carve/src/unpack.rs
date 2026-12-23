//! Unpacking (deflate, zlib or plain storage) whose state can be copied, so
//! that several possible second pieces can be tried after the same first one.

use miniz_oxide::inflate::stream::{inflate, InflateState};
use miniz_oxide::{DataFormat, MZError, MZFlush, MZStatus};

#[derive(Clone)]
pub struct Unpacker {
    /// None for data that was stored without packing.
    state: Option<Box<InflateState>>,
    crc: crc32fast::Hasher,
    /// Bytes unpacked so far.
    pub out: u64,
    /// The packed data reached its own end mark.
    pub done: bool,
}

impl Unpacker {
    fn new(state: Option<Box<InflateState>>) -> Self {
        Self {
            state,
            crc: crc32fast::Hasher::new(),
            out: 0,
            done: false,
        }
    }
    pub fn deflate() -> Self {
        Self::new(Some(InflateState::new_boxed(DataFormat::Raw)))
    }
    /// Deflate with a header and a checksum, which is verified.
    pub fn zlib() -> Self {
        Self::new(Some(InflateState::new_boxed(DataFormat::Zlib)))
    }
    pub fn stored() -> Self {
        Self::new(None)
    }

    /// Unpack `data`; returns how much of it was used. The error is the
    /// place in `data` where it stopped making sense, or gave over `limit`.
    pub fn feed(&mut self, data: &[u8], limit: u64) -> Result<usize, usize> {
        let Some(state) = &mut self.state else {
            self.crc.update(data);
            self.out += data.len() as u64;
            return if self.out > limit {
                Err(data.len())
            } else {
                Ok(data.len())
            };
        };
        let mut buf = [0u8; 16384];
        let mut used = 0;
        while !self.done {
            let r = inflate(state, &data[used..], &mut buf, MZFlush::None);
            used += r.bytes_consumed;
            self.out += r.bytes_written as u64;
            self.crc.update(&buf[..r.bytes_written]);
            match r.status {
                Ok(MZStatus::StreamEnd) => self.done = true,
                Ok(_) if r.bytes_consumed + r.bytes_written > 0 => {}
                Ok(_) | Err(MZError::Buf) => break,
                Err(_) => return Err(used),
            }
            if self.out > limit {
                return Err(used);
            }
        }
        Ok(used)
    }

    pub fn crc(&self) -> u32 {
        self.crc.clone().finalize()
    }
}
