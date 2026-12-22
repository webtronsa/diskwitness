//! BitLocker volumes (Windows 7 and later, and BitLocker To Go), opened with
//! the owner's own password, 48-digit recovery key or `.BEK` key file.
//! Nothing here guesses or attacks passwords.
//!
//! Format as documented by the libbde project. Three copies of the metadata
//! hold the volume key, wrapped once for each way to unlock.

use crate::cipher::{ccm_open, Aes, SectorCipher};
use anyhow::{bail, Context, Result};
use rx_media::overlay::{Decrypt, ReadBelow};
use rx_media::BlockSource;
use serde::Serialize;
use sha2::{Digest, Sha256};

const SIGNATURE: &[u8; 8] = b"-FVE-FS-";
/// 4967D63B-2E29-4AD8-8399-F6A339E3D001, as stored in the volume header.
const GUID: [u8; 16] = [
    0x3b, 0xd6, 0x67, 0x49, 0x29, 0x2e, 0xd8, 0x4a, 0x83, 0x99, 0xf6, 0xa3, 0x39, 0xe3, 0xd0, 0x01,
];
/// 92A84D3B-DD80-4D0E-9E4E-B1E3284EAED8: Windows 8 and later, when a volume was
/// encrypted while in use. Laid out the same, with a log of the progress.
const GUID_IN_USE: [u8; 16] = [
    0x3b, 0x4d, 0xa8, 0x92, 0x80, 0xdd, 0x0e, 0x4d, 0x9e, 0x4e, 0xb1, 0xe3, 0x28, 0x4e, 0xae, 0xd8,
];
/// Windows Vista leaves this much at the start unencrypted, in place.
const VISTA_PLAIN: u64 = 16 * 512;
/// Space set aside for each copy of the metadata.
const METADATA: u64 = 64 << 10;

fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn u64_at(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

/// What the owner can unlock a volume with.
pub enum Secret {
    /// A password or a 48-digit recovery key, as typed.
    Text(String),
    /// Contents of a `.BEK` startup or recovery key file.
    KeyFile(Vec<u8>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Protector {
    /// Protection is suspended: the key is on the drive, unprotected.
    Suspended,
    Tpm,
    KeyFile,
    TpmPin,
    RecoveryKey,
    Password,
    /// LUKS: a passphrase or a key file; the volume does not say which.
    Passphrase,
    Other,
}

impl Protector {
    fn from_code(c: u16) -> Self {
        match c {
            0x0000 => Protector::Suspended,
            0x0100 => Protector::Tpm,
            0x0200 => Protector::KeyFile,
            0x0500 => Protector::TpmPin,
            0x0800 => Protector::RecoveryKey,
            0x2000 => Protector::Password,
            _ => Protector::Other,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Protector::Suspended => "suspended (no key needed)",
            Protector::Tpm => "TPM chip",
            Protector::KeyFile => "key file",
            Protector::TpmPin => "TPM chip and PIN",
            Protector::RecoveryKey => "recovery key",
            Protector::Password => "password",
            Protector::Passphrase => "passphrase or key file",
            Protector::Other => "other",
        }
    }
}

/// One metadata entry: a typed value that may hold more entries.
struct Entry<'a> {
    kind: u16,
    value: u16,
    data: &'a [u8],
}

fn entries(mut b: &[u8]) -> Vec<Entry<'_>> {
    let mut v = Vec::new();
    while b.len() >= 8 {
        let n = u16_at(b, 0) as usize;
        if n < 8 || n > b.len() {
            break;
        }
        v.push(Entry {
            kind: u16_at(b, 2),
            value: u16_at(b, 4),
            data: &b[8..n],
        });
        b = &b[n..];
    }
    v
}

const KIND_VMK: u16 = 2;
const KIND_FVEK: u16 = 3;
const KIND_STARTUP: u16 = 6;
const KIND_LABEL: u16 = 7;
const KIND_HEADER_BLOCK: u16 = 15;
const VAL_KEY: u16 = 1;
const VAL_STRETCH: u16 = 3;
const VAL_CCM: u16 = 5;
const VAL_VMK: u16 = 8;
const VAL_EXTERNAL: u16 = 9;

/// A locked volume and everything needed to unlock it.
pub struct Volume {
    pub label: String,
    /// Shown by Windows next to the recovery key it asks for.
    pub recovery_ids: Vec<String>,
    pub protectors: Vec<Protector>,
    pub method: &'static str,
    method_code: u16,
    /// Encrypted up to here; plain after (encryption was not finished).
    encrypted: u64,
    size: u64,
    sector: u64,
    metadata: Vec<u8>,
    copies: [u64; 3],
    copy_len: u64,
    header_at: u64,
    header_len: u64,
    /// The moved first sectors are not encrypted.
    header_plain: bool,
    vista: bool,
}

/// Is this the first sector of a BitLocker volume?
pub fn detect(head: &[u8]) -> bool {
    offsets_at(head).is_some() || head.len() >= 512 && head[3..11] == *SIGNATURE
}

/// Where the header lists its metadata copies.
fn offsets_at(head: &[u8]) -> Option<usize> {
    if head.len() < 512 {
        return None;
    }
    if head[3..11] == *SIGNATURE && (head[160..176] == GUID || head[160..176] == GUID_IN_USE) {
        Some(176)
    } else if head[3..11] == *b"MSWIN4.1" && head[424..440] == GUID {
        Some(440) // BitLocker To Go, disguised as FAT32
    } else {
        None
    }
}

/// Vista keeps the place of the first copy where NTFS has its second file
/// table, counted in clusters. Later versions leave that field empty.
fn vista_offset(head: &[u8]) -> Option<u64> {
    if head.len() < 512 || head[3..11] != *SIGNATURE {
        return None;
    }
    let cluster = u16_at(head, 11) as u64 * head[13] as u64;
    u64_at(head, 56).checked_mul(cluster).filter(|&o| o > 0)
}

fn guid(b: &[u8]) -> String {
    rx_partition::guid_str(b)
}

impl Volume {
    pub fn open(vol: &dyn BlockSource) -> Result<Self> {
        let head = vol.read_full(0, 512)?;
        let sector = u16_at(&head, 11) as u64;
        if !matches!(sector, 512 | 1024 | 2048 | 4096) {
            bail!("unsupported sector size {sector}");
        }
        let listed = if let Some(at) = offsets_at(&head) {
            [0, 1, 2].map(|i| u64_at(&head, at + i * 8))
        } else if let Some(first) = vista_offset(&head) {
            // Only the first is listed here; it knows where the others are.
            let b = vol.read_vec(first, 64)?;
            if b.len() < 64 || b[..8] != *SIGNATURE {
                bail!("the first copy of the BitLocker metadata is damaged");
            }
            [first, u64_at(&b, 40), u64_at(&b, 48)]
        } else if detect(&head) {
            bail!("this kind of BitLocker volume is not known");
        } else {
            bail!("this is not a BitLocker volume");
        };
        // Any intact copy will do; failing that, one with only a bad checksum.
        let mut reason = None;
        for strict in [true, false] {
            for o in listed {
                match Self::metadata(vol, &head, o, strict) {
                    Ok(v) => return Ok(v),
                    Err(e) => reason = Some(e),
                }
            }
        }
        Err(reason.unwrap()).context("all three copies of the BitLocker metadata are damaged")
    }

    fn metadata(vol: &dyn BlockSource, head: &[u8], at: u64, strict: bool) -> Result<Self> {
        let sector = u16_at(head, 11) as u64;
        let b = vol.read_vec(at, METADATA as usize)?;
        if b.len() < 112 || b[..8] != *SIGNATURE {
            bail!("no metadata at byte {at}");
        }
        let vista = match u16_at(&b, 10) {
            1 => true,
            2 => false,
            n => bail!("unsupported metadata version {n}"),
        };
        // A volume caught in the middle of this has a log of which parts are
        // done, in a form nobody has published. Guessing would mix up data.
        if head[160..176] == GUID_IN_USE && !matches!(u16_at(&b, 12), 1 | 4) {
            bail!("Windows was still encrypting this volume while it was in use, and only Windows can open it in that state");
        }
        let size = u32_at(&b, 64) as usize;
        if size < 48 || u32_at(&b, 72) != 48 || 64 + size > b.len() {
            bail!("damaged metadata at byte {at}");
        }
        // The validation block after the metadata holds its CRC-32.
        let whole = u16_at(&b, 8) as usize * if vista { 1 } else { 16 };
        if strict && whole >= 64 + size && whole + 8 <= b.len() {
            let stored = u32_at(&b, whole + 4);
            if u16_at(&b, whole) >= 8 && crc32(&b[..whole]) != stored {
                bail!("metadata at byte {at} fails its checksum");
            }
        }
        let method_code = u16_at(&b, 100);
        let method = match method_code {
            0x8000 => "AES-128 CBC with diffuser",
            0x8001 => "AES-256 CBC with diffuser",
            0x8002 => "AES-128 CBC",
            0x8003 => "AES-256 CBC",
            0x8004 => "XTS-AES-128",
            0x8005 => "XTS-AES-256",
            m => bail!("unsupported BitLocker encryption method {m:#06x}"),
        };
        let mut v = Volume {
            label: String::new(),
            recovery_ids: vec![],
            protectors: vec![],
            method,
            method_code,
            encrypted: u64_at(&b, 16),
            size: vol.size(),
            sector,
            metadata: b[112..64 + size].to_vec(),
            copies: [32, 40, 48].map(|o| u64_at(&b, o)),
            copy_len: METADATA,
            header_plain: false,
            vista,
            header_at: u64_at(&b, 56),
            header_len: u32_at(&b, 28) as u64 * sector,
        };
        for e in entries(&v.metadata) {
            match (e.kind, e.value) {
                (KIND_LABEL, 2) => {
                    let u: Vec<u16> = e
                        .data
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|c| u16::from_le_bytes(*c))
                        .collect();
                    v.label = String::from_utf16_lossy(&u)
                        .trim_end_matches('\0')
                        .to_string();
                }
                (KIND_VMK, VAL_VMK) if e.data.len() >= 28 => {
                    let p = Protector::from_code(u16_at(e.data, 26));
                    if p == Protector::RecoveryKey {
                        v.recovery_ids.push(guid(e.data));
                    }
                    if !v.protectors.contains(&p) {
                        v.protectors.push(p);
                    }
                }
                (KIND_HEADER_BLOCK, 15) if e.data.len() >= 16 => {
                    v.header_at = u64_at(e.data, 0);
                    v.header_len = u64_at(e.data, 8);
                }
                _ => {}
            }
        }
        if vista {
            let cluster = sector * head[13] as u64;
            if !cluster.is_power_of_two() {
                bail!("damaged volume header");
            }
            v.encrypted = v.size;
            v.copies[0] = vista_offset(head).unwrap_or(at);
            v.copy_len = 0x4000u64.next_multiple_of(cluster);
            return Ok(v);
        }
        let fits = |o: u64, l: u64| o.checked_add(l).is_some_and(|e| e <= v.size);
        if v.header_len == 0
            || v.header_len > 16 << 20
            || !v.header_len.is_multiple_of(sector)
            || !v.header_at.is_multiple_of(sector)
            || !fits(v.header_at, v.header_len)
        {
            bail!("damaged metadata at byte {at}");
        }
        // Volumes encrypted while in use keep them as they were.
        let first = vol.read_vec(v.header_at, 11)?;
        v.header_plain = first.get(3..11).is_some_and(|n| {
            matches!(n, b"NTFS    " | b"EXFAT   " | b"MSDOS5.0" | b"ReFS\0\0\0\0")
        });
        Ok(v)
    }

    /// Suspended volumes need no secret. Otherwise `None` is refused.
    pub fn unlock(&self, secret: Option<&Secret>) -> Result<Unlocked> {
        let list = entries(&self.metadata);
        let master = self.master_key(&list, secret)?;
        let wrapped = list
            .iter()
            .find(|e| e.kind == KIND_FVEK && e.value == VAL_CCM)
            .context("the BitLocker metadata has no volume key")?;
        let key = unwrap(&master, wrapped.data).context("the volume key does not decrypt")?;
        Ok(Unlocked {
            cipher: self
                .cipher(&key)
                .context("the volume key has the wrong size")?,
            encrypted: self.encrypted,
            size: self.size,
            sector: self.sector,
            copies: self.copies,
            copy_len: self.copy_len,
            header_at: self.header_at,
            header_len: self.header_len,
            header_plain: self.header_plain,
            vista: self.vista,
        })
    }

    fn cipher(&self, k: &[u8]) -> Option<SectorCipher> {
        Some(match self.method_code {
            0x8000 => SectorCipher::Diffuser {
                data: Aes::new(k.get(..16)?)?,
                sector: Aes::new(k.get(32..48)?)?,
            },
            0x8001 => SectorCipher::Diffuser {
                data: Aes::new(k.get(..32)?)?,
                sector: Aes::new(k.get(32..64)?)?,
            },
            0x8002 => SectorCipher::Cbc {
                data: Aes::new(k.get(..16)?)?,
            },
            0x8003 => SectorCipher::Cbc {
                data: Aes::new(k.get(..32)?)?,
            },
            0x8004 => SectorCipher::Xts {
                data: Aes::new(k.get(..16)?)?,
                tweak: Aes::new(k.get(16..32)?)?,
            },
            _ => SectorCipher::Xts {
                data: Aes::new(k.get(..32)?)?,
                tweak: Aes::new(k.get(32..64)?)?,
            },
        })
    }

    fn master_key(&self, list: &[Entry], secret: Option<&Secret>) -> Result<Vec<u8>> {
        let vmks = || {
            list.iter()
                .filter(|e| e.kind == KIND_VMK && e.value == VAL_VMK && e.data.len() >= 28)
                .map(|e| {
                    (
                        Protector::from_code(u16_at(e.data, 26)),
                        e.data,
                        entries(&e.data[28..]),
                    )
                })
        };
        // Suspended protection: the key that wraps the master key is right there.
        for (p, _, inner) in vmks() {
            if p == Protector::Suspended {
                let clear = inner
                    .iter()
                    .find(|e| e.value == VAL_KEY)
                    .and_then(|e| e.data.get(4..));
                let sealed = inner.iter().find(|e| e.value == VAL_CCM);
                if let (Some(k), Some(s)) = (clear, sealed) {
                    if let Some(m) = unwrap(k, s.data) {
                        return Ok(m);
                    }
                }
            }
        }
        let secret = secret.context("this volume needs its password, recovery key or key file")?;
        match secret {
            Secret::KeyFile(b) => {
                let (id, key) = key_file(b).context("this is not a BitLocker key file (.BEK)")?;
                for (_, data, inner) in vmks() {
                    if data[..16] != id {
                        continue;
                    }
                    for e in inner.iter().filter(|e| e.value == VAL_CCM) {
                        if let Some(m) = unwrap(&key, e.data) {
                            return Ok(m);
                        }
                    }
                }
                bail!("this key file belongs to another drive");
            }
            Secret::Text(t) => {
                let recovery = recovery_key(t);
                let tries = [
                    recovery.map(|k| (Protector::RecoveryKey, Sha256::digest(k))),
                    Some((Protector::Password, password_hash(t))),
                ];
                for (want, hash) in tries.into_iter().flatten() {
                    for (_, _, inner) in vmks().filter(|v| v.0 == want) {
                        let Some(s) = inner
                            .iter()
                            .find(|e| e.value == VAL_STRETCH && e.data.len() >= 20)
                        else {
                            continue;
                        };
                        let key = stretch(&hash.into(), &s.data[4..20]);
                        for e in inner.iter().filter(|e| e.value == VAL_CCM) {
                            if let Some(m) = unwrap(&key, e.data) {
                                return Ok(m);
                            }
                        }
                    }
                }
                let has = |p| self.protectors.contains(&p);
                if recovery.is_some() {
                    bail!(
                        "that recovery key does not fit this volume{}",
                        match &self.recovery_ids[..] {
                            [] => String::new(),
                            ids => format!("; it needs the key with ID {}", ids.join(" or ")),
                        }
                    );
                }
                if !has(Protector::Password) {
                    bail!("this volume has no password; use its 48-digit recovery key");
                }
                bail!("wrong password");
            }
        }
    }
}

/// Decrypt a wrapped key: 12-byte nonce, 16-byte tag, then a key entry.
fn unwrap(key: &[u8], b: &[u8]) -> Option<Vec<u8>> {
    if b.len() < 28 {
        return None;
    }
    let plain = ccm_open(
        key,
        b[..12].try_into().unwrap(),
        b[12..28].try_into().unwrap(),
        &b[28..],
    )?;
    // An entry header (8) and the encryption method (4) come before the key.
    plain.get(12..).map(<[u8]>::to_vec)
}

fn password_hash(p: &str) -> sha2::digest::Output<Sha256> {
    let utf16: Vec<u8> = p.encode_utf16().flat_map(u16::to_le_bytes).collect();
    Sha256::digest(Sha256::digest(utf16))
}

/// Eight groups of six digits, each 11 times a 16-bit number.
fn recovery_key(t: &str) -> Option<[u8; 16]> {
    let digits: Vec<u8> = t.bytes().filter(u8::is_ascii_digit).collect();
    if digits.len() != 48
        || t.chars()
            .any(|c| !c.is_ascii_digit() && c != '-' && !c.is_whitespace())
    {
        return None;
    }
    let mut out = [0; 16];
    for (g, o) in digits
        .as_chunks::<6>()
        .0
        .iter()
        .zip(out.as_chunks_mut::<2>().0)
    {
        let n = g.iter().fold(0u32, |n, d| n * 10 + (d - b'0') as u32);
        if !n.is_multiple_of(11) {
            return None;
        }
        *o = u16::try_from(n / 11).ok()?.to_le_bytes();
    }
    Some(out)
}

/// BitLocker's deliberately slow step: about a million rounds of SHA-256.
fn stretch(initial: &[u8; 32], salt: &[u8]) -> [u8; 32] {
    let mut b = [0u8; 88];
    b[32..64].copy_from_slice(initial);
    b[64..80].copy_from_slice(salt);
    for n in 0..0x10_0000u64 {
        b[80..].copy_from_slice(&n.to_le_bytes());
        let h: [u8; 32] = Sha256::digest(b).into();
        b[..32].copy_from_slice(&h);
    }
    b[..32].try_into().unwrap()
}

/// (key ID, key) from a `.BEK` file.
fn key_file(b: &[u8]) -> Option<([u8; 16], Vec<u8>)> {
    let size = u32_at(b.get(..48)?, 0) as usize;
    let list = entries(b.get(48..size)?);
    let e = list
        .iter()
        .find(|e| e.kind == KIND_STARTUP && e.value == VAL_EXTERNAL && e.data.len() > 24)?;
    let key = entries(&e.data[24..])
        .iter()
        .find(|k| k.value == VAL_KEY)
        .and_then(|k| k.data.get(4..36))?
        .to_vec();
    Some((e.data[..16].try_into().unwrap(), key))
}

fn crc32(b: &[u8]) -> u32 {
    !b.iter().fold(!0u32, |c, &x| {
        (0..8).fold(c ^ x as u32, |c, _| {
            (c >> 1) ^ (0xEDB8_8320 & 0u32.wrapping_sub(c & 1))
        })
    })
}

/// The decrypted view: what Windows shows once the drive is unlocked.
pub struct Unlocked {
    cipher: SectorCipher,
    encrypted: u64,
    size: u64,
    sector: u64,
    copies: [u64; 3],
    copy_len: u64,
    header_at: u64,
    header_len: u64,
    header_plain: bool,
    vista: bool,
}

impl Unlocked {
    /// Decrypt whole sectors. All of `buf` is on one side of every boundary.
    fn sectors(
        &self,
        at: u64,
        buf: &mut [u8],
        below: ReadBelow,
    ) -> Result<(), rx_media::MediaError> {
        // The metadata and the moved boot sectors read as empty space.
        let hidden = self
            .copies
            .iter()
            .any(|&c| at >= c && at < c.saturating_add(self.copy_len))
            || !self.vista && at >= self.header_at && at < self.header_at + self.header_len;
        if hidden {
            buf.fill(0);
            return Ok(());
        }
        if self.vista && at < VISTA_PLAIN {
            below(at, buf)?;
            if at == 0 && buf.len() >= 64 {
                // Put back the two fields BitLocker borrowed.
                buf[3..11].copy_from_slice(b"NTFS    ");
                buf[56..64].copy_from_slice(&self.header_at.to_le_bytes());
            }
            return Ok(());
        }
        // The first sectors live elsewhere, and are encrypted for that place.
        let from = if !self.vista && at < self.header_len {
            self.header_at + at
        } else {
            at
        };
        below(from, buf)?;
        if at < self.encrypted && (from == at || !self.header_plain) {
            for (i, s) in buf.chunks_exact_mut(self.sector as usize).enumerate() {
                self.cipher.decrypt(from + i as u64 * self.sector, s);
            }
        }
        Ok(())
    }

    /// The next offset after `at` where the rules change.
    fn boundary(&self, at: u64) -> u64 {
        self.copies
            .iter()
            .flat_map(|&c| [c, c.saturating_add(self.copy_len)])
            .chain([self.encrypted, self.size])
            .chain(if self.vista {
                [VISTA_PLAIN; 3]
            } else {
                [
                    self.header_len,
                    self.header_at,
                    self.header_at + self.header_len,
                ]
            })
            .filter(|&b| b > at)
            .min()
            .unwrap_or(u64::MAX)
    }
}

impl Decrypt for Unlocked {
    fn read(&self, offset: u64, buf: &mut [u8], below: ReadBelow) -> rx_media::Result<()> {
        let sec = self.sector;
        let mut at = offset;
        let mut rest = buf;
        while !rest.is_empty() {
            let start = at - at % sec;
            let stop = self.boundary(at).next_multiple_of(sec).max(start + sec);
            let skip = (at - start) as usize;
            let n = (rest.len() as u64).min(stop - at) as usize;
            let (now, later) = rest.split_at_mut(n);
            if skip == 0 && (n as u64).is_multiple_of(sec) {
                self.sectors(at, now, below)?;
            } else {
                let mut tmp = vec![0; (skip + n).next_multiple_of(sec as usize)];
                self.sectors(start, &mut tmp, below)?;
                now.copy_from_slice(&tmp[skip..skip + n]);
            }
            at += n as u64;
            rest = later;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_keys_are_checked() {
        // 11 × 1 … 11 × 8
        let k = "000011-000022-000033-000044-000055-000066-000077-000088";
        assert_eq!(recovery_key(k).unwrap()[..4], [1, 0, 2, 0]);
        assert!(recovery_key(&k.replace("000022", "000023")).is_none());
        assert!(recovery_key("hunter2").is_none());
        // 11 × 65536 is too big for a group.
        assert!(recovery_key(&k.replace("000011", "720896")).is_none());
    }

    #[test]
    fn crc_matches_the_common_check_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    /// A small Vista volume built from the published layout, with the key
    /// stored in the clear.
    #[test]
    fn vista_volume() {
        let (master, key) = ([7u8; 32], [9u8; 64]);
        let entry = |kind: u16, value: u16, data: &[u8]| {
            let mut e = ((data.len() + 8) as u16).to_le_bytes().to_vec();
            e.extend(kind.to_le_bytes());
            e.extend(value.to_le_bytes());
            e.extend([1, 0]);
            e.extend(data);
            e
        };
        let plain_key = |k: &[u8]| entry(0, VAL_KEY, &[&[0, 0x80, 0, 0], k].concat());
        let seal = |with: &[u8], k: &[u8]| {
            let mut e = vec![3; 12];
            e.extend(crate::cipher::ccm_seal(with, &[3; 12], &plain_key(k)));
            e
        };
        let mut vmk = vec![0; 28];
        vmk.extend(plain_key(&[5; 32]));
        vmk.extend(entry(0, VAL_CCM, &seal(&[5; 32], &master)));
        let list = [
            entry(KIND_VMK, VAL_VMK, &vmk),
            entry(KIND_FVEK, VAL_CCM, &seal(&master, &key)),
        ]
        .concat();
        let mut d = vec![0u8; 1 << 20];
        d[3..11].copy_from_slice(SIGNATURE);
        d[11..14].copy_from_slice(&[0, 2, 8]);
        d[56] = 0x40; // cluster 64: byte 256K
        for at in [0x40000usize, 0x60000, 0x80000] {
            let m = &mut d[at..];
            m[..8].copy_from_slice(SIGNATURE);
            m[10] = 1;
            for (i, o) in [0x40000u64, 0x60000, 0x80000].iter().enumerate() {
                m[32 + i * 8..40 + i * 8].copy_from_slice(&o.to_le_bytes());
            }
            m[56] = 5;
            m[64..68].copy_from_slice(&(48 + list.len() as u32).to_le_bytes());
            m[72] = 48;
            m[100..102].copy_from_slice(&0x8002u16.to_le_bytes());
            m[112..112 + list.len()].copy_from_slice(&list);
        }
        d[0x1000] = 0xAB; // inside the plain start
        let m = rx_media::MemSource {
            name: "m".into(),
            data: d.clone(),
        };
        let v = Volume::open(&m).unwrap();
        assert_eq!(v.protectors, [Protector::Suspended]);
        let u = v.unlock(None).unwrap();
        let below = |o: u64, b: &mut [u8]| {
            b.copy_from_slice(&d[o as usize..o as usize + b.len()]);
            Ok(())
        };
        let mut out = vec![1u8; 1 << 20];
        u.read(0, &mut out, &below).unwrap();
        assert_eq!(
            (&out[3..11], out[56], out[0x1000]),
            (&b"NTFS    "[..], 5, 0xAB)
        );
        assert!(out[0x60000..0x64000].iter().all(|&b| b == 0));
        // Past the plain start everything goes through the cipher, at its own
        // address; past the metadata it does again.
        let mut want = d[0x2000..0x2200].to_vec();
        SectorCipher::Cbc {
            data: Aes::new(&key[..16]).unwrap(),
        }
        .decrypt(0x2000, &mut want);
        assert_eq!(out[0x2000..0x2200], want);
        assert!(out[0x44000..0x44200].iter().any(|&b| b != 0));
    }

    #[test]
    fn garbage_does_not_panic() {
        assert!(!detect(&[0; 512]));
        assert!(!detect(&[0; 10]));
        assert!(key_file(&[0xFF; 60]).is_none());
        let mut head = vec![0u8; 1 << 20];
        head[3..11].copy_from_slice(SIGNATURE);
        head[11..13].copy_from_slice(&512u16.to_le_bytes());
        head[160..176].copy_from_slice(&GUID);
        head[176..184].copy_from_slice(&u64::MAX.to_le_bytes());
        let m = rx_media::MemSource {
            name: "m".into(),
            data: head,
        };
        assert!(Volume::open(&m).is_err());
    }
}
