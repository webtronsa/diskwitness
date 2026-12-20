//! Statistical tests that tell ciphertext from plaintext and from ordinary
//! compressed data.
//!
//! Entropy alone can't separate AES output from a JPEG or a ZIP: both are
//! near 8 bits/byte. The chi-square test on the byte histogram can — good
//! ciphertext is uniform (χ² ≈ 255 ± 23 for 255 degrees of freedom), while
//! compressed formats are measurably lumpy. A block is classed as
//! `Encrypted` only when both tests agree.

use serde::Serialize;

pub const BLOCK: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockClass {
    Zero,
    /// Low-entropy structured data: text, tables, executable code.
    Plain,
    /// High entropy but not uniform: compressed media and archives.
    Compressed,
    /// Statistically indistinguishable from random: likely ciphertext.
    Encrypted,
}

pub fn histogram(b: &[u8]) -> [u32; 256] {
    let mut h = [0u32; 256];
    for &x in b {
        h[x as usize] += 1;
    }
    h
}

/// Shannon entropy in bits per byte.
pub fn shannon(b: &[u8]) -> f64 {
    if b.is_empty() {
        return 0.0;
    }
    let n = b.len() as f64;
    histogram(b)
        .iter()
        .filter(|&&c| c > 0)
        .map(|&c| {
            let p = c as f64 / n;
            -p * p.log2()
        })
        .sum()
}

/// Pearson χ² statistic against the uniform distribution.
pub fn chi_square(b: &[u8]) -> f64 {
    if b.is_empty() {
        return 0.0;
    }
    let e = b.len() as f64 / 256.0;
    histogram(b)
        .iter()
        .map(|&o| (o as f64 - e).powi(2) / e)
        .sum()
}

pub fn classify(b: &[u8]) -> BlockClass {
    if b.iter().all(|&x| x == 0) {
        return BlockClass::Zero;
    }
    if b.len() < 256 {
        return BlockClass::Plain;
    }
    let h = shannon(b);
    // Expected entropy of uniform data shrinks for small samples.
    let uniform_h = 8.0 - 255.0 / (2.0 * b.len() as f64 * std::f64::consts::LN_2);
    if h < 7.2 {
        return BlockClass::Plain;
    }
    // Upper tail p ≈ 0.001 for 255 dof is ≈ 330; scale lightly for size.
    let chi_limit = 330.0;
    if h >= uniform_h - 0.05 && chi_square(b) < chi_limit {
        BlockClass::Encrypted
    } else {
        BlockClass::Compressed
    }
}

#[cfg(test)]
pub(crate) fn pseudo_random(n: usize, seed: u64) -> Vec<u8> {
    // splitmix64: good enough to look like ciphertext in tests.
    let mut s = seed;
    (0..n)
        .map(|_| {
            s = s.wrapping_add(0x9E3779B97F4A7C15);
            let mut z = s;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D049BB133111EB);
            (z ^ (z >> 31)) as u8
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_is_encrypted_text_is_plain() {
        assert_eq!(classify(&pseudo_random(BLOCK, 1)), BlockClass::Encrypted);
        let text = "The quick brown fox jumps over the lazy dog. ".repeat(100);
        assert_eq!(classify(&text.as_bytes()[..BLOCK]), BlockClass::Plain);
        assert_eq!(classify(&[0u8; BLOCK]), BlockClass::Zero);
    }

    #[test]
    fn skewed_high_entropy_is_compressed() {
        // High entropy but non-uniform: values 0..=239 heavy, rest rare.
        let r = pseudo_random(BLOCK, 7);
        let skew: Vec<u8> = r
            .iter()
            .map(|&x| if x > 239 { x % 200 } else { x })
            .collect();
        assert_eq!(classify(&skew), BlockClass::Compressed);
    }
}
