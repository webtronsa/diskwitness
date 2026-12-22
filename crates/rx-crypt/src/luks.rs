//! LUKS volumes, the disk encryption of Linux (versions 1 and 2), opened with
//! the owner's own passphrase or key file. Nothing here guesses passphrases.
//!
//! Follows the published LUKS1 and LUKS2 on-disk format specifications. The
//! volume key is stored once per key slot, stretched over many sectors and
//! encrypted with a key made slowly from the passphrase.

use crate::bitlocker::Secret;
use crate::cipher::{cbc_from, xts, Aes};
use anyhow::{bail, ensure, Context, Result};
use base64::Engine;
use rx_media::overlay::{Decrypt, ReadBelow};
use rx_media::BlockSource;
use serde_json::Value;
use sha1::Sha1;
use sha2::{Digest, Sha224, Sha256, Sha384, Sha512};

const MAGIC: &[u8; 6] = b"LUKS\xBA\xBE";
/// First bytes of the second copy of a version 2 header.
const SECOND: &[u8; 6] = b"SKUL\xBA\xBE";
const ACTIVE: u32 = 0x00AC_71F3;
/// Largest version 2 header the format allows.
const MAX_HEADER: u64 = 4 << 20;

fn be16(b: &[u8], o: usize) -> u16 {
    u16::from_be_bytes([b[o], b[o + 1]])
}
fn be32(b: &[u8], o: usize) -> u32 {
    u32::from_be_bytes(b[o..o + 4].try_into().unwrap())
}
fn be64(b: &[u8], o: usize) -> u64 {
    u64::from_be_bytes(b[o..o + 8].try_into().unwrap())
}
fn text(b: &[u8]) -> String {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..end]).into_owned()
}

/// Is this the start of a LUKS volume?
pub fn detect(head: &[u8]) -> bool {
    head.len() >= 8 && head[..6] == *MAGIC && matches!(be16(head, 6), 1 | 2)
}

#[derive(Clone, Copy)]
enum Hash {
    Sha1,
    Sha224,
    Sha256,
    Sha384,
    Sha512,
}

impl Hash {
    fn named(n: &str) -> Result<Self> {
        Ok(match n {
            "sha1" => Hash::Sha1,
            "sha224" => Hash::Sha224,
            "sha256" => Hash::Sha256,
            "sha384" => Hash::Sha384,
            "sha512" => Hash::Sha512,
            _ => bail!("this LUKS volume uses the hash {n}, which is not supported"),
        })
    }
    fn digest(self, b: &[u8]) -> Vec<u8> {
        match self {
            Hash::Sha1 => Sha1::digest(b).to_vec(),
            Hash::Sha224 => Sha224::digest(b).to_vec(),
            Hash::Sha256 => Sha256::digest(b).to_vec(),
            Hash::Sha384 => Sha384::digest(b).to_vec(),
            Hash::Sha512 => Sha512::digest(b).to_vec(),
        }
    }
    fn pbkdf2(self, pass: &[u8], salt: &[u8], rounds: u32, len: usize) -> Vec<u8> {
        let mut out = vec![0; len];
        match self {
            Hash::Sha1 => pbkdf2::pbkdf2_hmac::<Sha1>(pass, salt, rounds, &mut out),
            Hash::Sha224 => pbkdf2::pbkdf2_hmac::<Sha224>(pass, salt, rounds, &mut out),
            Hash::Sha256 => pbkdf2::pbkdf2_hmac::<Sha256>(pass, salt, rounds, &mut out),
            Hash::Sha384 => pbkdf2::pbkdf2_hmac::<Sha384>(pass, salt, rounds, &mut out),
            Hash::Sha512 => pbkdf2::pbkdf2_hmac::<Sha512>(pass, salt, rounds, &mut out),
        }
        out
    }
}

enum Kdf {
    Pbkdf2 {
        hash: Hash,
        rounds: u32,
    },
    Argon2 {
        id: bool,
        time: u32,
        memory: u32,
        lanes: u32,
    },
}

/// One way in: a passphrase or key file.
struct Slot {
    kdf: Kdf,
    salt: Vec<u8>,
    /// Hash and number of pieces used to spread the key out.
    split: Hash,
    stripes: usize,
    /// Encryption of the slot itself, its key size, and where it is.
    cipher: String,
    slot_key: usize,
    at: u64,
}

pub struct Volume {
    pub version: u16,
    pub label: String,
    pub uuid: String,
    cipher: String,
    key_len: usize,
    slots: Vec<Slot>,
    /// How the right key is recognised: (hash, rounds, salt, digest).
    check: (Hash, u32, Vec<u8>, Vec<u8>),
    data_at: u64,
    data_len: u64,
    sector: u64,
    tweak: u64,
}

/// AES in the modes LUKS uses.
enum Mode {
    Xts(Aes, Aes),
    /// The sector number, 32 or 64 bits of it, as the starting value.
    Plain(Aes, u64),
    /// The sector number encrypted with a hash of the key.
    Essiv(Aes, Aes),
}

impl Mode {
    fn new(name: &str, key: &[u8]) -> Result<Self> {
        let known = || format!("this LUKS volume uses {name}, which is not supported; only AES is");
        let aes = |k: &[u8]| Aes::new(k).with_context(known);
        let half = key.len() / 2;
        Ok(match name {
            "aes-xts-plain64" | "aes-xts-plain" => {
                Mode::Xts(aes(&key[..half])?, aes(&key[half..])?)
            }
            "aes-cbc-plain64" => Mode::Plain(aes(key)?, u64::MAX),
            "aes-cbc-plain" => Mode::Plain(aes(key)?, u32::MAX as u64),
            "aes-cbc-essiv:sha256" => Mode::Essiv(aes(key)?, aes(&Sha256::digest(key))?),
            _ => bail!(known()),
        })
    }
    fn decrypt(&self, number: u64, s: &mut [u8]) {
        let wide = |n: u64| (n as u128).to_le_bytes();
        match self {
            Mode::Xts(data, tweak) => xts(data, tweak, number, s),
            Mode::Plain(k, mask) => cbc_from(k, wide(number & mask), s),
            Mode::Essiv(k, iv) => {
                let mut n = wide(number);
                iv.encrypt(&mut n);
                cbc_from(k, n, s);
            }
        }
    }
}

/// Put the pieces of a spread-out key back together.
fn merge(b: &[u8], len: usize, hash: Hash) -> Vec<u8> {
    let mut d = vec![0u8; len];
    let pieces = b.len() / len;
    for (n, piece) in b.chunks_exact(len).enumerate() {
        d.iter_mut().zip(piece).for_each(|(d, p)| *d ^= p);
        if n + 1 < pieces {
            let size = hash.digest(&[]).len();
            d = d
                .chunks(size)
                .enumerate()
                .flat_map(|(i, c)| {
                    let mut h = hash.digest(&[&(i as u32).to_be_bytes(), c].concat());
                    h.truncate(c.len());
                    h
                })
                .collect();
        }
    }
    d
}

fn number(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| v.as_str()?.parse().ok())
}

fn bytes(v: &Value) -> Result<Vec<u8>> {
    base64::engine::general_purpose::STANDARD
        .decode(v.as_str().context("damaged LUKS header")?)
        .context("damaged LUKS header")
}

impl Volume {
    pub fn open(vol: &dyn BlockSource) -> Result<Self> {
        let h = vol.read_vec(0, 4096)?;
        ensure!(h.len() == 4096 && detect(&h), "this is not a LUKS volume");
        let v = if be16(&h, 6) == 1 {
            Self::first(&h, vol.size())?
        } else {
            Self::second(vol, &h)?
        };
        ensure!(
            v.data_at < vol.size() && v.data_at.is_multiple_of(512),
            "damaged LUKS header"
        );
        ensure!(
            matches!(v.key_len, 16 | 32 | 64),
            "unsupported LUKS key size"
        );
        Ok(v)
    }

    fn first(h: &[u8], size: u64) -> Result<Self> {
        let hash = Hash::named(&text(&h[72..104]))?;
        let key_len = be32(h, 108) as usize;
        let cipher = format!("{}-{}", text(&h[8..40]), text(&h[40..72]));
        let slots = (0..8)
            .map(|i| &h[208 + i * 48..256 + i * 48])
            .filter(|s| be32(s, 0) == ACTIVE)
            .map(|s| Slot {
                kdf: Kdf::Pbkdf2 {
                    hash,
                    rounds: be32(s, 4),
                },
                salt: s[8..40].to_vec(),
                split: hash,
                stripes: be32(s, 44) as usize,
                cipher: cipher.clone(),
                slot_key: key_len,
                at: be32(s, 40) as u64 * 512,
            })
            .collect();
        let data_at = be32(h, 104) as u64 * 512;
        ensure!(
            data_at > 0,
            "the header of this volume is kept elsewhere, which is not supported"
        );
        Ok(Volume {
            version: 1,
            label: String::new(),
            uuid: text(&h[168..208]),
            cipher,
            key_len,
            slots,
            check: (
                hash,
                be32(h, 164),
                h[132..164].to_vec(),
                h[112..132].to_vec(),
            ),
            data_at,
            data_len: size.saturating_sub(data_at),
            sector: 512,
            tweak: 0,
        })
    }

    /// The settings of a version 2 header, if its checksum is right.
    fn settings(vol: &dyn BlockSource, at: u64, magic: &[u8; 6]) -> Option<(u64, Vec<u8>)> {
        let h = vol.read_vec(at, 4096).ok()?;
        if h.len() < 4096 || h[..6] != *magic {
            return None;
        }
        let size = be64(&h, 8);
        if !(8192..=MAX_HEADER).contains(&size) {
            return None;
        }
        let mut b = vol.read_vec(at, size as usize).ok()?;
        b.get_mut(448..512)?.fill(0);
        let sum = Hash::named(&text(&h[72..104])).ok()?.digest(&b);
        (sum[..] == h[448..448 + sum.len()]).then(|| (be64(&h, 16), b))
    }

    fn second(vol: &dyn BlockSource, h: &[u8]) -> Result<Self> {
        let found: Vec<_> = [(0, MAGIC), (be64(h, 8), SECOND)]
            .into_iter()
            .filter_map(|(at, m)| Self::settings(vol, at, m))
            .collect();
        let (_, b) = found
            .into_iter()
            .max_by_key(|f| f.0)
            .context("both copies of the LUKS header are damaged")?;
        let j: Value =
            serde_json::from_str(&text(&b[4096..])).context("the LUKS settings are damaged")?;
        if let Some(r) = j["config"]["requirements"]["mandatory"].as_array() {
            let r: Vec<_> = r.iter().filter_map(Value::as_str).collect();
            ensure!(
                r.is_empty(),
                "this LUKS volume is in the middle of a change or needs a feature that is not supported ({})",
                r.join(", ")
            );
        }
        let damaged = "damaged LUKS header";
        let segments = j["segments"].as_object().context(damaged)?;
        ensure!(
            segments.len() == 1,
            "this LUKS volume is in the middle of being encrypted, which is not supported"
        );
        let (seg_id, seg) = segments.iter().next().context(damaged)?;
        ensure!(
            seg["type"] == "crypt" && seg["integrity"].is_null(),
            "this kind of LUKS volume is not supported"
        );
        let check = j["digests"]
            .as_object()
            .context(damaged)?
            .values()
            .find(|d| {
                d["segments"]
                    .as_array()
                    .is_some_and(|s| s.iter().any(|x| x == seg_id))
            })
            .context(damaged)?;
        let mut slots = Vec::new();
        let mut key_len = 0;
        for s in j["keyslots"].as_object().context(damaged)?.values() {
            if s["type"] != "luks2" || s["area"]["type"] != "raw" {
                continue;
            }
            let k = &s["kdf"];
            let n = |v: &Value| number(v).and_then(|n| u32::try_from(n).ok());
            let kdf = match k["type"].as_str() {
                Some("pbkdf2") => Kdf::Pbkdf2 {
                    hash: Hash::named(k["hash"].as_str().context(damaged)?)?,
                    rounds: n(&k["iterations"]).context(damaged)?,
                },
                Some(t @ ("argon2i" | "argon2id")) => Kdf::Argon2 {
                    id: t == "argon2id",
                    time: n(&k["time"]).context(damaged)?,
                    memory: n(&k["memory"]).context(damaged)?,
                    lanes: n(&k["cpus"]).context(damaged)?,
                },
                _ => continue,
            };
            key_len = number(&s["key_size"]).context(damaged)? as usize;
            slots.push(Slot {
                kdf,
                salt: bytes(&k["salt"])?,
                split: Hash::named(s["af"]["hash"].as_str().context(damaged)?)?,
                stripes: number(&s["af"]["stripes"]).context(damaged)? as usize,
                cipher: s["area"]["encryption"].as_str().context(damaged)?.into(),
                slot_key: number(&s["area"]["key_size"]).context(damaged)? as usize,
                at: number(&s["area"]["offset"]).context(damaged)?,
            });
        }
        let data_at = number(&seg["offset"]).context(damaged)?;
        let rest = vol.size().saturating_sub(data_at);
        let sector = number(&seg["sector_size"]).unwrap_or(512);
        ensure!(matches!(sector, 512 | 1024 | 2048 | 4096), damaged);
        Ok(Volume {
            version: 2,
            label: text(&b[24..72]),
            uuid: text(&b[168..208]),
            cipher: seg["encryption"].as_str().context(damaged)?.into(),
            key_len,
            slots,
            check: (
                Hash::named(check["hash"].as_str().context(damaged)?)?,
                number(&check["iterations"])
                    .and_then(|n| u32::try_from(n).ok())
                    .context(damaged)?,
                bytes(&check["salt"])?,
                bytes(&check["digest"])?,
            ),
            data_at,
            // "dynamic": up to the end of the volume.
            data_len: number(&seg["size"]).map_or(rest, |n| n.min(rest)),
            sector,
            tweak: number(&seg["iv_tweak"]).unwrap_or(0),
        })
    }

    /// The encryption, as shown to people.
    pub fn method(&self) -> String {
        format!(
            "LUKS{} {} ({} bit)",
            self.version,
            self.cipher,
            self.key_len * 8
        )
    }

    fn try_slot(&self, vol: &dyn BlockSource, s: &Slot, pass: &[u8]) -> Result<Option<Vec<u8>>> {
        ensure!(
            matches!(s.slot_key, 16 | 32 | 64) && (1..=8192).contains(&s.stripes),
            "damaged LUKS key slot"
        );
        let key = match s.kdf {
            Kdf::Pbkdf2 { hash, rounds } => hash.pbkdf2(pass, &s.salt, rounds, s.slot_key),
            Kdf::Argon2 {
                id,
                time,
                memory,
                lanes,
            } => {
                ensure!(memory <= 4 << 20, "damaged LUKS key slot");
                let bad = |e| anyhow::anyhow!("damaged LUKS key slot: {e}");
                let p = argon2::Params::new(memory, time, lanes, Some(s.slot_key)).map_err(bad)?;
                let kind = if id {
                    argon2::Algorithm::Argon2id
                } else {
                    argon2::Algorithm::Argon2i
                };
                let mut out = vec![0; s.slot_key];
                argon2::Argon2::new(kind, argon2::Version::V0x13, p)
                    .hash_password_into(pass, &s.salt, &mut out)
                    .map_err(bad)?;
                out
            }
        };
        let len = self.key_len * s.stripes;
        let mut b = vol.read_vec(s.at, len.next_multiple_of(512))?;
        ensure!(b.len() >= len, "damaged LUKS key slot");
        let mode = Mode::new(&s.cipher, &key)?;
        for (i, sec) in b.as_chunks_mut::<512>().0.iter_mut().enumerate() {
            mode.decrypt(i as u64, sec);
        }
        let master = merge(&b[..len], self.key_len, s.split);
        let (hash, rounds, salt, want) = &self.check;
        Ok((hash.pbkdf2(&master, salt, *rounds, want.len()) == *want).then_some(master))
    }

    pub fn unlock(&self, vol: &dyn BlockSource, secret: Option<&Secret>) -> Result<Unlocked> {
        let pass = match secret.context("this volume needs its passphrase or key file")? {
            Secret::Text(t) => t.as_bytes(),
            Secret::KeyFile(b) => b,
        };
        ensure!(
            !self.slots.is_empty(),
            "every key slot of this LUKS volume has been erased, so nothing can open it"
        );
        let mut problem = None;
        for s in &self.slots {
            match self.try_slot(vol, s, pass) {
                Ok(Some(key)) => {
                    return Ok(Unlocked {
                        mode: Mode::new(&self.cipher, &key)?,
                        at: self.data_at,
                        len: self.data_len,
                        sector: self.sector,
                        tweak: self.tweak,
                    })
                }
                Ok(None) => {}
                Err(e) => problem = Some(e),
            }
        }
        match problem {
            Some(e) => Err(e),
            None => bail!("wrong passphrase or key file"),
        }
    }
}

/// The decrypted view. It starts where the volume starts; the space the header
/// took is left over at the end, and reads as zeros.
pub struct Unlocked {
    mode: Mode,
    at: u64,
    len: u64,
    sector: u64,
    tweak: u64,
}

impl Decrypt for Unlocked {
    fn read(&self, offset: u64, buf: &mut [u8], below: ReadBelow) -> rx_media::Result<()> {
        let have = self.len.saturating_sub(offset).min(buf.len() as u64) as usize;
        let (buf, rest) = buf.split_at_mut(have);
        rest.fill(0);
        if buf.is_empty() {
            return Ok(());
        }
        let first = offset - offset % self.sector;
        let skip = (offset - first) as usize;
        let decrypt = |b: &mut [u8]| {
            for (i, s) in b.chunks_exact_mut(self.sector as usize).enumerate() {
                // Counted in sectors of 512 bytes, whatever the size used.
                let n = (first + i as u64 * self.sector) / 512 + self.tweak;
                self.mode.decrypt(n, s);
            }
        };
        if skip == 0 && buf.len().is_multiple_of(self.sector as usize) {
            below(self.at + first, buf)?;
            decrypt(buf);
        } else {
            let mut t = vec![0; (skip + buf.len()).next_multiple_of(self.sector as usize)];
            below(self.at + first, &mut t)?;
            decrypt(&mut t);
            buf.copy_from_slice(&t[skip..skip + buf.len()]);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn damaged_headers_are_refused() {
        assert!(!detect(b"LUKS"));
        for version in [1u8, 2] {
            for fill in [0u8, 0xFF, 0x20] {
                let mut d = vec![fill; 64 << 10];
                d[..6].copy_from_slice(MAGIC);
                d[6..8].copy_from_slice(&[0, version]);
                let m = rx_media::MemSource {
                    name: "m".into(),
                    data: d,
                };
                assert!(Volume::open(&m).is_err());
            }
        }
    }

    #[test]
    fn key_pieces_fit_together() {
        // Two pieces: the second is what the first one's hash must be mixed with.
        let first = [7u8; 32];
        let h = Sha256::digest([&[0u8; 4][..], &first].concat());
        let second: Vec<u8> = h.iter().map(|b| b ^ 0x55).collect();
        let all = [first.to_vec(), second].concat();
        assert_eq!(merge(&all, 32, Hash::Sha256), [0x55; 32]);
    }
}
