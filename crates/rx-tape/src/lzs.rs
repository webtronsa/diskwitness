//! LZS decompression, as described in RFC 1974 and RFC 2395.

struct Bits<'a> {
    data: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    fn get(&mut self, n: usize) -> Option<usize> {
        let mut v = 0;
        for _ in 0..n {
            let b = *self.data.get(self.at / 8)?;
            v = v << 1 | (b >> (7 - self.at % 8) & 1) as usize;
            self.at += 1;
        }
        Some(v)
    }
}

/// Unpack exactly `size` bytes, or nothing.
pub fn unpack(data: &[u8], size: usize) -> Option<Vec<u8>> {
    let mut b = Bits { data, at: 0 };
    let mut out: Vec<u8> = Vec::with_capacity(size.min(1 << 20));
    while out.len() < size {
        if b.get(1)? == 0 {
            out.push(b.get(8)? as u8);
            continue;
        }
        let back = if b.get(1)? == 1 {
            b.get(7)?
        } else {
            b.get(11)?
        };
        let from = out.len().checked_sub(back).filter(|_| back > 0)?;
        let mut len = 2 + b.get(2)?;
        if len == 5 {
            len += b.get(2)?;
            if len == 8 {
                loop {
                    let more = b.get(4)?;
                    len += more;
                    if more < 15 || len > size {
                        break;
                    }
                }
            }
        }
        for i in 0..len.min(size - out.len()) {
            out.push(out[from + i]);
        }
    }
    Some(out)
}
