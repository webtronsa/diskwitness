//! LZVN and LZFSE, the compression formats Apple made. Every length and
//! distance is checked, and no more than `max` bytes are ever produced.

/// LZVN, up to `max` bytes added to `out`.
pub(crate) fn lzvn(raw: &[u8], max: usize, out: &mut Vec<u8>) -> Option<()> {
    let base = out.len();
    let mut at = 0;
    let mut back = 0;
    while out.len() - base < max {
        let op = *raw.get(at)? as usize;
        let byte = |n: usize| raw.get(at + n).map(|&b| b as usize);
        // Size of the step, plain bytes that follow it, bytes to repeat.
        let (size, plain, len) = match op {
            0x06 => return Some(()),
            0x0E | 0x16 => (1, 0, 0),
            0x1E | 0x26 | 0x2E | 0x36 | 0x3E | 0x70..=0x7F | 0xD0..=0xDF => return None,
            0xE0 => (2, byte(1)? + 16, 0),
            0xE1..=0xEF => (1, op & 15, 0),
            0xF0 => (2, 0, byte(1)? + 16),
            0xF1..=0xFF => (1, 0, op & 15),
            0xA0..=0xBF => {
                let w = byte(1)? | byte(2)? << 8;
                back = w >> 2;
                (3, op >> 3 & 3, ((op & 7) << 2 | w & 3) + 3)
            }
            _ => {
                let size = match op & 7 {
                    6 => 1, // the same distance as before
                    7 => {
                        back = byte(1)? | byte(2)? << 8;
                        3
                    }
                    high => {
                        back = high << 8 | byte(1)?;
                        2
                    }
                };
                (size, op >> 6, (op >> 3 & 7) + 3)
            }
        };
        at += size;
        let end = at + plain;
        if out.len() - base + plain + len > max {
            return None;
        }
        out.extend(raw.get(at..end)?);
        at = end;
        repeat(out, base, back, len)?;
    }
    Some(())
}

/// Repeat `len` bytes from `back` bytes ago, not reaching before `base`.
fn repeat(out: &mut Vec<u8>, base: usize, back: usize, len: usize) -> Option<()> {
    if len == 0 {
        return Some(());
    }
    if back == 0 || back > out.len() - base {
        return None;
    }
    let from = out.len() - back;
    for i in 0..len {
        out.push(out[from + i]);
    }
    Some(())
}

fn word(b: &[u8], o: usize) -> Option<usize> {
    Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?) as usize)
}

/// LZFSE, up to `max` bytes added to `out`: a series of blocks, each packed in
/// its own way.
pub(crate) fn lzfse(raw: &[u8], max: usize, out: &mut Vec<u8>) -> Option<()> {
    let base = out.len();
    let mut at = 0;
    while out.len() - base < max {
        let b = raw.get(at..)?;
        let full = match b.get(..4)? {
            b"bvx$" => return Some(()),
            _ => word(b, 4)?,
        };
        let start = out.len();
        if full > max - (start - base) {
            return None;
        }
        at += match &b[..4] {
            b"bvx-" => {
                out.extend(b.get(8..8 + full)?);
                8 + full
            }
            b"bvxn" => {
                let n = word(b, 8)?;
                lzvn(b.get(12..12usize.checked_add(n)?)?, full, out)?;
                12 + n
            }
            b"bvx2" => entropy_block(b, full, base, out)?,
            _ => return None,
        };
        if out.len() - start != full {
            return None;
        }
    }
    Some(())
}

/// Bits taken from the end of a buffer towards its start.
struct Bits<'a> {
    b: &'a [u8],
    left: usize,
}

impl<'a> Bits<'a> {
    /// `unused`: how many bits at the very end are padding.
    fn new(b: &'a [u8], unused: usize) -> Option<Self> {
        let left = (b.len() * 8).checked_sub(unused)?;
        Some(Bits { b, left })
    }
    /// At most 24 bits.
    fn take(&mut self, n: usize) -> Option<usize> {
        self.left = self.left.checked_sub(n)?;
        let mut w = [0u8; 4];
        let have = &self.b[(self.left / 8).min(self.b.len())..];
        let k = have.len().min(4);
        w[..k].copy_from_slice(&have[..k]);
        Some((u32::from_le_bytes(w) as usize >> (self.left % 8)) & ((1 << n) - 1))
    }
}

/// What one state of the decoder gives, and how to find the next state.
#[derive(Clone, Copy)]
struct Step {
    value: usize,
    value_bits: usize,
    state_bits: usize,
    next: usize,
}

/// `counts`: how many of the states belong to each symbol. `extra`: how many
/// bits each symbol adds to its value; none means the value is the symbol.
fn table(counts: &[u16], states: usize, extra: Option<&[u8]>) -> Option<Vec<Step>> {
    let mut t = Vec::with_capacity(states);
    let mut value = 0;
    for (i, &f) in counts.iter().enumerate() {
        let f = f as usize;
        let value_bits = extra.map_or(0, |e| e[i] as usize);
        if f > states - t.len() {
            return None;
        }
        if f > 0 {
            let k = (f.leading_zeros() - states.leading_zeros()) as usize;
            let split = ((2 * states) >> k) - f;
            for j in 0..f {
                let (state_bits, next) = if j < split {
                    (k, ((f + j) << k) - states)
                } else {
                    (k - 1, (j - split) << (k - 1))
                };
                t.push(Step {
                    value,
                    value_bits,
                    state_bits,
                    next,
                });
            }
        }
        value += 1 << value_bits;
    }
    Some(t)
}

fn step(t: &[Step], state: &mut usize, bits: &mut Bits) -> Option<usize> {
    let s = t.get(*state)?;
    let v = bits.take(s.state_bits + s.value_bits)?;
    *state = s.next + (v >> s.value_bits);
    Some(s.value + (v & ((1 << s.value_bits) - 1)))
}

const L_EXTRA: [u8; 20] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 3, 5, 8];
const M_EXTRA: [u8; 20] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 3, 5, 8, 11];

/// The symbol counts, each stored in 2 to 14 bits.
fn counts(b: &[u8]) -> Option<Vec<u16>> {
    let mut v = vec![0u16; 360];
    if b.is_empty() {
        return Some(v);
    }
    let mut at = 0;
    for c in &mut v {
        let mut w = [0u8; 4];
        let have = b.get(at / 8..)?;
        let k = have.len().min(4);
        w[..k].copy_from_slice(&have[..k]);
        let bits = u32::from_le_bytes(w) >> (at % 8);
        let (n, value) = match bits & 31 {
            x if x & 3 == 0 => (2, 0),
            x if x & 3 == 2 => (2, 1),
            x if x & 7 == 1 => (3, 2),
            x if x & 7 == 5 => (3, 3),
            x if x & 7 == 3 => (5, 4 + (x >> 3)),
            x if x & 15 == 7 => (8, 8 + (bits >> 4 & 15)),
            _ => (14, 24 + (bits >> 4 & 1023)),
        };
        at += n;
        *c = value as u16;
    }
    (at <= b.len() * 8).then_some(v)
}

/// A block of plain bytes and (plain length, repeat length, distance) steps,
/// both entropy coded. Returns the size of the block.
fn entropy_block(b: &[u8], full: usize, base: usize, out: &mut Vec<u8>) -> Option<usize> {
    let h = b.get(8..32)?;
    let field = |i: usize, shift: u32, bits: u32| -> usize {
        let v = u64::from_le_bytes(h[i * 8..i * 8 + 8].try_into().unwrap());
        (v >> shift & ((1 << bits) - 1)) as usize
    };
    let (plain, plain_size, steps) = (field(0, 0, 20), field(0, 20, 20), field(0, 40, 20));
    let steps_size = field(1, 40, 20);
    let head = field(2, 0, 32);
    if plain > 40_000 || steps > 10_000 || !plain.is_multiple_of(4) || head < 32 {
        return None;
    }
    let counts = counts(b.get(32..head)?)?;
    let middle = head + plain_size;
    let end = middle + steps_size;

    let t = table(&counts[104..], 1024, None)?;
    let mut bits = Bits::new(b.get(head..middle)?, 7 - field(0, 60, 3))?;
    let mut states = [0, 10, 20, 30].map(|s| field(1, s, 10));
    let mut bytes = Vec::with_capacity(plain);
    for i in 0..plain {
        bytes.push(step(&t, &mut states[i % 4], &mut bits)? as u8);
    }

    let d_extra: Vec<u8> = (0..64).map(|i| i / 4).collect();
    let lt = table(&counts[..20], 64, Some(&L_EXTRA))?;
    let mt = table(&counts[20..40], 64, Some(&M_EXTRA))?;
    let dt = table(&counts[40..104], 256, Some(&d_extra))?;
    let mut bits = Bits::new(b.get(middle..end)?, 7 - field(1, 60, 3))?;
    let (mut l, mut m, mut d) = (field(2, 32, 10), field(2, 42, 10), field(2, 52, 10));
    let (start, mut used, mut back) = (out.len(), 0, 0);
    for _ in 0..steps {
        let n = step(&lt, &mut l, &mut bits)?;
        let len = step(&mt, &mut m, &mut bits)?;
        // Zero: the same distance as before.
        match step(&dt, &mut d, &mut bits)? {
            0 => {}
            new => back = new,
        }
        if out.len() - start + n + len > full {
            return None;
        }
        out.extend(bytes.get(used..used + n)?);
        used += n;
        repeat(out, base, back, len)?;
    }
    Some(end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lzvn_by_hand() {
        // Three plain bytes and 10 from 3 back; "same distance" and long forms.
        let raw = [0xF8, 3, b'a', b'b', b'c', 0xE1, b'x', 0xF4, 6, 0, 0];
        let mut out = b"before".to_vec();
        assert!(lzvn(&raw, 100, &mut out).is_none()); // 0xF8 with no distance yet
        let raw = [0xC0, 3, b'a', b'b', b'c', 0xE1, b'x', 0xF4, 0x06, 0];
        let mut out = b"before".to_vec();
        lzvn(&raw, 100, &mut out).unwrap();
        assert_eq!(out, b"beforeabcabcxbcxb");
        // Reaching back before the start, and too much output.
        assert!(lzvn(&[0x40, 2, b'a', 6], 100, &mut Vec::new()).is_none());
        assert!(lzvn(&raw, 5, &mut Vec::new()).is_none());
        assert!(lzvn(&raw[..4], 100, &mut Vec::new()).is_none());
    }

    #[test]
    fn lzfse_plain_blocks() {
        let mut raw = b"bvx-\x03\0\0\0abcbvxn\x04\0\0\0\x05\0\0\0".to_vec();
        raw.extend([0x40 | 1 << 6, 1, b'z', 0x06, 0]);
        let mut out = Vec::new();
        raw.extend(b"bvx$");
        lzfse(&raw, 100, &mut out).unwrap();
        assert_eq!(out, b"abczzzz");
        assert!(lzfse(&raw, 6, &mut Vec::new()).is_none());
        assert!(lzfse(&raw[..20], 100, &mut Vec::new()).is_none());
    }

    #[test]
    fn every_state_leads_somewhere() {
        for f in [[64u16, 0, 0], [63, 1, 0], [21, 22, 21], [1, 2, 61]] {
            let t = table(&f, 64, None).unwrap();
            assert_eq!(t.len(), 64);
            assert!(t.iter().all(|s| s.next + (1 << s.state_bits) <= 64));
        }
        assert!(table(&[60, 5], 64, None).is_none());
    }

    #[test]
    fn noise_does_not_panic() {
        let mut seed = 5u32;
        for n in 0..4000 {
            let mut raw: Vec<u8> = (0..n % 600)
                .map(|_| {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (seed >> 24) as u8
                })
                .collect();
            let _ = lzvn(&raw, 5000, &mut Vec::new());
            if raw.len() > 40 {
                raw[..8].copy_from_slice(b"bvx2\0\x10\0\0");
                // A sensible header size, so that the tables are reached.
                raw[24..28].copy_from_slice(&(32 + (n as u32 % 300)).to_le_bytes());
                raw[10] &= 0xF0;
                let _ = lzfse(&raw, 5000, &mut Vec::new());
            }
        }
    }
}
