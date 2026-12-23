//! The block-cipher modes BitLocker, LUKS and FileVault use, on top of the `aes` crate:
//! XTS, CBC with an encrypted-offset IV, the Elephant diffuser, and CCM for
//! the wrapped keys.

use aes::cipher::generic_array::GenericArray;
use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit};
use aes::{Aes128, Aes256};

/// AES with a 16- or 32-byte key.
pub enum Aes {
    K128(Box<Aes128>),
    K256(Box<Aes256>),
}

impl Aes {
    pub fn new(key: &[u8]) -> Option<Self> {
        match key.len() {
            16 => Some(Aes::K128(Box::new(Aes128::new_from_slice(key).ok()?))),
            32 => Some(Aes::K256(Box::new(Aes256::new_from_slice(key).ok()?))),
            _ => None,
        }
    }
    pub fn encrypt(&self, b: &mut [u8; 16]) {
        let g = GenericArray::from_mut_slice(b);
        match self {
            Aes::K128(k) => k.encrypt_block(g),
            Aes::K256(k) => k.encrypt_block(g),
        }
    }
    pub fn decrypt(&self, b: &mut [u8; 16]) {
        let g = GenericArray::from_mut_slice(b);
        match self {
            Aes::K128(k) => k.decrypt_block(g),
            Aes::K256(k) => k.decrypt_block(g),
        }
    }
}

fn xor(a: &mut [u8; 16], b: &[u8; 16]) {
    a.iter_mut().zip(b).for_each(|(a, b)| *a ^= b);
}

fn wide(n: u64) -> [u8; 16] {
    (n as u128).to_le_bytes()
}

/// Decrypts one sector in place. `offset` is its byte position in the volume.
pub enum SectorCipher {
    Xts {
        data: Aes,
        tweak: Aes,
    },
    Cbc {
        data: Aes,
    },
    /// CBC plus Elephant (Windows Vista and 7).
    Diffuser {
        data: Aes,
        sector: Aes,
    },
}

impl SectorCipher {
    pub fn decrypt(&self, offset: u64, s: &mut [u8]) {
        match self {
            SectorCipher::Xts { data, tweak } => {
                xts(data, tweak, offset / s.len() as u64, s);
            }
            SectorCipher::Cbc { data } => cbc(data, offset, s),
            SectorCipher::Diffuser { data, sector } => {
                cbc(data, offset, s);
                diffuse(s);
                let (mut a, mut b) = (wide(offset), wide(offset));
                b[15] = 0x80;
                sector.encrypt(&mut a);
                sector.encrypt(&mut b);
                let key = a.iter().chain(&b).cycle();
                s.iter_mut().zip(key).for_each(|(s, k)| *s ^= k);
            }
        }
    }
}

fn cbc(k: &Aes, offset: u64, s: &mut [u8]) {
    let mut prev = wide(offset);
    k.encrypt(&mut prev);
    cbc_from(k, prev, s);
}

/// XTS for the sector with this number.
pub fn xts(data: &Aes, tweak: &Aes, number: u64, s: &mut [u8]) {
    let mut t = wide(number);
    tweak.encrypt(&mut t);
    for b in s.as_chunks_mut::<16>().0 {
        xor(b, &t);
        data.decrypt(b);
        xor(b, &t);
        let n = u128::from_le_bytes(t);
        t = ((n << 1) ^ if n >> 127 != 0 { 0x87 } else { 0 }).to_le_bytes();
    }
}

/// Unwrap a key (RFC 3394). `None` if the check value is wrong, which here
/// means the wrong password or key.
pub fn unwrap(key: &[u8], wrapped: &[u8]) -> Option<Vec<u8>> {
    let k = Aes::new(key)?;
    let n = (wrapped.len() / 8).checked_sub(1)?;
    if n < 2 || !wrapped.len().is_multiple_of(8) {
        return None;
    }
    let mut a: [u8; 8] = wrapped[..8].try_into().ok()?;
    let mut out = wrapped[8..].to_vec();
    for t in (1..=6 * n).rev() {
        let r = &mut out[(t - 1) % n * 8..][..8];
        let mut b = [0u8; 16];
        b[..8].copy_from_slice(&(u64::from_be_bytes(a) ^ t as u64).to_be_bytes());
        b[8..].copy_from_slice(r);
        k.decrypt(&mut b);
        a.copy_from_slice(&b[..8]);
        r.copy_from_slice(&b[8..]);
    }
    (a == [0xA6; 8]).then_some(out)
}

/// CBC with this starting value.
pub fn cbc_from(k: &Aes, mut prev: [u8; 16], s: &mut [u8]) {
    for b in s.as_chunks_mut::<16>().0 {
        let c = *b;
        k.decrypt(b);
        xor(b, &prev);
        prev = c;
    }
}

/// Undo the Elephant diffusers: B, then A.
fn diffuse(s: &mut [u8]) {
    let mut d: Vec<u32> = s
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_le_bytes(*c))
        .collect();
    let n = d.len();
    for _ in 0..3 {
        for i in 0..n {
            let r = [0, 10, 0, 25][i % 4];
            d[i] = d[i].wrapping_add(d[(i + 2) % n] ^ d[(i + 5) % n].rotate_left(r));
        }
    }
    for _ in 0..5 {
        for i in 0..n {
            let r = [9, 0, 13, 0][i % 4];
            d[i] = d[i].wrapping_add(d[(i + n - 2) % n] ^ d[(i + n - 5) % n].rotate_left(r));
        }
    }
    for (c, v) in s.as_chunks_mut::<4>().0.iter_mut().zip(d) {
        *c = v.to_le_bytes();
    }
}

/// AES-CCM with a 12-byte nonce and 16-byte tag. `None` if the tag is wrong,
/// which here means the wrong password or key.
pub fn ccm_open(key: &[u8], nonce: &[u8; 12], tag: &[u8; 16], data: &[u8]) -> Option<Vec<u8>> {
    let k = Aes::new(key)?;
    let block = |first: u8, n: u32| {
        let mut b = [0u8; 16];
        b[0] = first;
        b[1..13].copy_from_slice(nonce);
        b[13..].copy_from_slice(&n.to_be_bytes()[1..]);
        b
    };
    let mut out = data.to_vec();
    for (i, c) in out.chunks_mut(16).enumerate() {
        let mut s = block(2, i as u32 + 1);
        k.encrypt(&mut s);
        c.iter_mut().zip(s).for_each(|(c, s)| *c ^= s);
    }
    let mut mac = block(0x3A, data.len() as u32);
    k.encrypt(&mut mac);
    for c in out.chunks(16) {
        mac.iter_mut().zip(c).for_each(|(m, c)| *m ^= c);
        k.encrypt(&mut mac);
    }
    let mut s0 = block(2, 0);
    k.encrypt(&mut s0);
    xor(&mut mac, &s0);
    (mac == *tag).then_some(out)
}

/// The other direction, for tests: tag, then the sealed data.
#[cfg(test)]
pub fn ccm_seal(key: &[u8], nonce: &[u8; 12], data: &[u8]) -> Vec<u8> {
    let k = Aes::new(key).unwrap();
    let block = |first: u8, n: u32| {
        let mut b = [0u8; 16];
        b[0] = first;
        b[1..13].copy_from_slice(nonce);
        b[13..].copy_from_slice(&n.to_be_bytes()[1..]);
        b
    };
    let mut mac = block(0x3A, data.len() as u32);
    k.encrypt(&mut mac);
    for c in data.chunks(16) {
        mac.iter_mut().zip(c).for_each(|(m, c)| *m ^= c);
        k.encrypt(&mut mac);
    }
    let mut s0 = block(2, 0);
    k.encrypt(&mut s0);
    xor(&mut mac, &s0);
    let mut out = mac.to_vec();
    for (i, c) in data.chunks(16).enumerate() {
        let mut s = block(2, i as u32 + 1);
        k.encrypt(&mut s);
        out.extend(c.iter().zip(s).map(|(c, s)| c ^ s));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    /// IEEE 1619 XTS-AES-128, vector 2 (sector number 0x3333333333).
    #[test]
    fn xts_matches_the_standard() {
        let c = SectorCipher::Xts {
            data: Aes::new(&[0x11; 16]).unwrap(),
            tweak: Aes::new(&[0x22; 16]).unwrap(),
        };
        let mut b = hex("c454185e6a16936e39334038acef838bfb186fff7480adc4289382ecd6d394f0");
        c.decrypt(0x33_3333_3333 * 32, &mut b);
        assert_eq!(b, [0x44; 32]);
    }

    /// A forward Elephant pass, written from the published design, must be
    /// undone exactly.
    #[test]
    fn diffuser_round_trip() {
        let plain: Vec<u8> = (0..512u32).map(|i| (i * 7 + 3) as u8).collect();
        let mut d: Vec<u32> = plain
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| u32::from_le_bytes(*c))
            .collect();
        let n = d.len();
        for _ in 0..5 {
            for i in (0..n).rev() {
                let r = [9, 0, 13, 0][i % 4];
                d[i] = d[i].wrapping_sub(d[(i + n - 2) % n] ^ d[(i + n - 5) % n].rotate_left(r));
            }
        }
        for _ in 0..3 {
            for i in (0..n).rev() {
                let r = [0, 10, 0, 25][i % 4];
                d[i] = d[i].wrapping_sub(d[(i + 2) % n] ^ d[(i + 5) % n].rotate_left(r));
            }
        }
        let mut b: Vec<u8> = d.iter().flat_map(|v| v.to_le_bytes()).collect();
        assert_ne!(b, plain);
        diffuse(&mut b);
        assert_eq!(b, plain);
    }

    /// RFC 3394, sections 4.1 and 4.6.
    #[test]
    fn unwrap_matches_the_standard() {
        let kek: Vec<u8> = (0..32).collect();
        let short = hex("1fa68b0a8112b447aef34bd8fb5a7b829d3e862371d2cfe5");
        let data = hex("00112233445566778899aabbccddeeff000102030405060708090a0b0c0d0e0f");
        assert_eq!(unwrap(&kek[..16], &short).unwrap(), data[..16]);
        let mut long =
            hex("28c9f404c4b810f4cbccb35cfb87f8263f5786e2d80ed326cbc7f0e71a99f43bfb988b9b7a02dd21");
        assert_eq!(unwrap(&kek, &long).unwrap(), data);
        long[20] ^= 1;
        assert!(unwrap(&kek, &long).is_none());
        assert!(unwrap(&kek, &long[..7]).is_none());
        assert!(unwrap(&kek, &[]).is_none());
    }

    #[test]
    fn ccm_rejects_a_wrong_key() {
        assert!(ccm_open(&[1; 32], &[0; 12], &[0; 16], &[0; 44]).is_none());
    }
}
