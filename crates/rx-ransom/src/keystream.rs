//! Known-plaintext recovery for weak ransomware crypto.
//!
//! Some families XOR files with a static key, or reuse the same stream-cipher
//! key and nonce for every file (a classic implementation bug). In both cases
//! `ciphertext XOR plaintext` gives the keystream, and that keystream
//! decrypts every other file. The victim only needs one original file that
//! also exists encrypted — from an e-mail attachment, a backup, a download,
//! or a stock Windows file such as a sample picture.
//!
//! The analysis is honest about failure: if the keystream derived from the
//! pair looks random and applying it to other files doesn't produce valid
//! file structures, the family uses per-file keys and this method can't help.

use crate::magic;
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct Keystream {
    #[serde(skip)]
    pub bytes: Vec<u8>,
    /// Smallest repeating period, if the keystream is periodic (static XOR key).
    pub period: Option<usize>,
    /// The cipher touched only this many leading bytes (the rest was left
    /// as plaintext, so the keystream is zero after it).
    pub encrypted_prefix: usize,
    pub kind: KeystreamKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum KeystreamKind {
    /// Original and encrypted are identical over the compared range.
    NotEncrypted,
    /// Repeating XOR key: decrypts files of any length.
    RepeatingKey,
    /// Non-repeating stream: decrypts other files only if the malware reused
    /// the key/nonce, and only up to the keystream's length.
    Stream,
}

/// Smallest period of `s` using the KMP prefix function. Returns `None`
/// unless the period repeats at least twice.
pub fn smallest_period(s: &[u8]) -> Option<usize> {
    let n = s.len();
    if n < 2 {
        return None;
    }
    let mut pi = vec![0usize; n];
    for i in 1..n {
        let mut k = pi[i - 1];
        while k > 0 && s[i] != s[k] {
            k = pi[k - 1];
        }
        if s[i] == s[k] {
            k += 1;
        }
        pi[i] = k;
    }
    let p = n - pi[n - 1];
    (p * 2 <= n).then_some(p)
}

/// Derive the keystream from a known original and its encrypted copy.
/// `header_skip` drops bytes the malware prepended to the ciphertext.
pub fn derive(original: &[u8], encrypted: &[u8], header_skip: usize) -> Keystream {
    let enc = encrypted.get(header_skip..).unwrap_or(&[]);
    let n = original.len().min(enc.len());
    let mut ks: Vec<u8> = original[..n]
        .iter()
        .zip(&enc[..n])
        .map(|(a, b)| a ^ b)
        .collect();
    let encrypted_prefix = ks.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
    if encrypted_prefix == 0 {
        return Keystream {
            bytes: vec![],
            period: None,
            encrypted_prefix: 0,
            kind: KeystreamKind::NotEncrypted,
        };
    }
    ks.truncate(encrypted_prefix);
    let period = smallest_period(&ks);
    if let Some(p) = period {
        ks.truncate(p);
    }
    Keystream {
        kind: if period.is_some() {
            KeystreamKind::RepeatingKey
        } else {
            KeystreamKind::Stream
        },
        bytes: ks,
        period,
        encrypted_prefix,
    }
}

impl Keystream {
    /// Decrypt `data`. For a repeating key the whole file (up to the
    /// encrypted prefix seen in the pair, unless `whole` is set) is XORed;
    /// for a stream only the covered prefix is.
    pub fn apply(&self, data: &[u8], header_skip: usize, whole: bool) -> Vec<u8> {
        let body = data.get(header_skip..).unwrap_or(&[]);
        let mut out = body.to_vec();
        match self.kind {
            KeystreamKind::NotEncrypted => {}
            KeystreamKind::RepeatingKey => {
                let limit = if whole {
                    out.len()
                } else {
                    out.len().min(self.encrypted_prefix)
                };
                let p = self.bytes.len();
                for (i, b) in out[..limit].iter_mut().enumerate() {
                    *b ^= self.bytes[i % p];
                }
            }
            KeystreamKind::Stream => {
                for (b, k) in out.iter_mut().zip(&self.bytes) {
                    *b ^= k;
                }
            }
        }
        out
    }
}

/// Check a decryption result: header magic for its type, then a structural
/// carve for formats we can validate end to end.
pub fn verify(ext: &str, data: &[u8]) -> bool {
    match magic::check(ext, data) {
        magic::HeaderCheck::Matches => {}
        _ => return false,
    }
    // Text may begin with anything, also like a web page or a mail.
    if magic::is_text_ext(ext) {
        return true;
    }
    // If a structural carver knows this header, it must also accept the file.
    let src = rx_media::MemSource {
        name: "decrypted".into(),
        data: data.to_vec(),
    };
    let carvers = rx_carve::default_carvers();
    let mut known = carvers.iter().filter(|c| c.starts(data)).peekable();
    if known.peek().is_none() {
        return true;
    }
    known.any(|c| c.length(&src, 0).is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn periods() {
        assert_eq!(smallest_period(b"abcabcabc"), Some(3));
        assert_eq!(smallest_period(b"abcabcab"), Some(3));
        assert_eq!(smallest_period(b"abcd"), None);
    }

    #[test]
    fn recovers_static_xor_key_and_decrypts_other_file() {
        let key = b"S3cr3tK3y!";
        let xor = |d: &[u8]| {
            d.iter()
                .enumerate()
                .map(|(i, b)| b ^ key[i % key.len()])
                .collect::<Vec<_>>()
        };
        let known =
            b"%PDF-1.7 known original document with enough length to see the period".repeat(4);
        let ks = derive(&known, &xor(&known), 0);
        assert_eq!(ks.kind, KeystreamKind::RepeatingKey);
        assert_eq!(ks.bytes, key);

        let victim = b"Another file the user lost, longer than the sample pair ...\r\n".repeat(10);
        let out = ks.apply(&xor(&victim), 0, true);
        assert_eq!(out, victim);
        assert!(verify("txt", &out));
        // A truncated "ZIP" fails structural verification.
        assert!(!verify("zip", b"PK\x03\x04 no central directory"));
    }

    #[test]
    fn stream_reuse_and_prefix_only() {
        let stream: Vec<u8> = (0..100u32)
            .map(|i| (i * 37 + 11) as u8 ^ (i >> 3) as u8)
            .collect();
        let mut orig = b"SQLite format 3\0".to_vec();
        orig.resize(300, b'x');
        let mut enc = orig.clone();
        for (b, k) in enc.iter_mut().zip(&stream) {
            *b ^= k;
        }
        let ks = derive(&orig, &enc, 0);
        assert_eq!(ks.encrypted_prefix, 100);
        assert_eq!(ks.apply(&enc, 0, false), orig);
        assert_eq!(
            derive(b"same", b"same", 0).kind,
            KeystreamKind::NotEncrypted
        );
    }
}
