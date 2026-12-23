//! FileVault: encrypted APFS volumes, opened with the owner's own password or
//! personal recovery key. Nothing here guesses passwords.
//!
//! The container's key bag holds each volume's key, wrapped with a second key.
//! The volume's own key bag holds that second key once per user, wrapped with
//! a key made slowly from the user's password. Only the file tree and file
//! contents are encrypted; everything else in the container is plain.
//!
//! On Macs with a T2 or Apple chip the internal drive's keys are also tied to
//! that chip, so those volumes can't be opened anywhere else.

use crate::bitlocker::{Protector, Secret};
use crate::cipher::{unwrap, xts, Aes};
use anyhow::{bail, ensure, Context, Result};
use rx_fs::apfs::{checksum_ok, extents, is_fs_node, xid, Container};
use rx_media::overlay::{Decrypt, ReadBelow};
use rx_media::BlockSource;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::sync::Mutex;

const CONTAINER_BAG: &[u8; 4] = b"syek";
const VOLUME_BAG: &[u8; 4] = b"scer";
const TAG_VOLUME_KEY: u16 = 2;
const TAG_UNLOCK: u16 = 3;
/// The container is encrypted by macOS, not by a chip.
const SOFTWARE: u64 = 4;
/// Keys are 128 bits, as CoreStorage made them.
const SHORT_KEY: u32 = 2;
/// The "user" whose password is the personal recovery key.
const RECOVERY: [u8; 16] = [
    0xEB, 0xC6, 0xC0, 0x64, 0, 0, 0x11, 0xAA, 0xAA, 0x11, 0, 0x30, 0x65, 0x43, 0xEC, 0xAC,
];
const MAX_ROUNDS: u32 = 20_000_000;
const CHIP: &str = "the key of this volume is held by the security chip (T2 or Apple chip) of the Mac it was made on, so it can only be opened on that Mac";

fn le16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn le32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn le64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

/// Is this an APFS container with an encrypted volume in it?
pub fn detect(vol: &dyn BlockSource) -> bool {
    rx_fs::apfs::detect(vol)
        && Container::open(vol)
            .and_then(|c| c.volumes())
            .is_ok_and(|v| v.iter().any(|v| v.encrypted))
}

struct Item {
    uuid: [u8; 16],
    tag: u16,
    data: Vec<u8>,
}

/// The entries of a key bag, which is encrypted with an ID that is on the disk.
fn items(b: &[u8]) -> Vec<Item> {
    let mut out = Vec::new();
    let mut at = 48;
    for _ in 0..le16(b, 34) {
        let Some(h) = b.get(at..at + 24) else { break };
        let len = le16(h, 18) as usize;
        let Some(d) = b.get(at + 24..at + 24 + len) else {
            break;
        };
        out.push(Item {
            uuid: h[..16].try_into().unwrap(),
            tag: le16(h, 16),
            data: d.to_vec(),
        });
        at += (24 + len).next_multiple_of(16);
    }
    out
}

fn key_bag(
    vol: &dyn BlockSource,
    c: &Container,
    (at, count): (u64, u64),
    id: &[u8; 16],
    kind: &[u8; 4],
) -> Option<Vec<Item>> {
    if at == 0 || !(1..=64).contains(&count) || at.checked_add(count)? > c.blocks {
        return None;
    }
    let mut b = vol.read_full(at * c.bs, (count * c.bs) as usize).ok()?;
    let good = |b: &[u8]| b[24..28] == *kind && checksum_ok(b);
    if !good(&b) {
        VolumeKey::new(id, id)?.decrypt(at, c.bs, &mut b);
        if !good(&b) {
            return None;
        }
    }
    Some(items(&b))
}

/// One tag-length-value entry: (tag, value, what follows it).
fn field(b: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (tag, first) = (*b.first()?, *b.get(1)? as usize);
    let (start, len) = match first {
        0..=0x7F => (2, first),
        0x81 => (3, *b.get(2)? as usize),
        0x82 => (4, (*b.get(2)? as usize) << 8 | *b.get(3)? as usize),
        _ => return None,
    };
    let rest = b.get(start..)?;
    (rest.len() >= len).then(|| (tag, &rest[..len], &rest[len..]))
}

fn fields(mut b: &[u8]) -> BTreeMap<u8, &[u8]> {
    let mut out = BTreeMap::new();
    while let Some((tag, value, rest)) = field(b) {
        if tag == 0 {
            break;
        }
        out.insert(tag, value);
        b = rest;
    }
    out
}

fn hmac(key: &[u8; 32], data: &[u8]) -> [u8; 32] {
    let pad = |x: u8| {
        let mut p = [x; 64];
        p.iter_mut().zip(key).for_each(|(p, k)| *p ^= k);
        p
    };
    let inner = Sha256::new().chain_update(pad(0x36)).chain_update(data);
    Sha256::new()
        .chain_update(pad(0x5C))
        .chain_update(inner.finalize())
        .finalize()
        .into()
}

/// A wrapped key, and how to make the key that opens it.
#[derive(Clone)]
struct Wrapped {
    uuid: [u8; 16],
    short: bool,
    key: Vec<u8>,
    rounds: u32,
    salt: Vec<u8>,
}

impl Wrapped {
    /// `None` if it is damaged.
    fn parse(b: &[u8]) -> Option<Self> {
        let (tag, all, _) = field(b)?;
        let outer = fields(all);
        let inner = *outer.get(&0xA3)?;
        // A checksum over the inner part, header included.
        let at = inner.as_ptr() as usize - all.as_ptr() as usize;
        let head = if inner.len() < 0x80 { 2 } else { 3 };
        let salt = *outer.get(&0x82)?;
        let k = Sha256::new()
            .chain_update([1, 0x16, 0x20, 0x17, 0x15, 5])
            .chain_update(salt)
            .finalize();
        let sum = hmac(&k.into(), all.get(at.checked_sub(head)?..at + inner.len())?);
        if tag != 0x30 || sum[..] != **outer.get(&0x81)? {
            return None;
        }
        let f = fields(inner);
        let rounds = f.get(&0x84).copied().unwrap_or_default();
        Some(Wrapped {
            uuid: f.get(&0x81).copied()?.try_into().ok()?,
            short: le32(f.get(&0x82)?.get(..4)?, 0) & SHORT_KEY != 0,
            key: f.get(&0x83).filter(|k| k.len() == 40)?.to_vec(),
            rounds: rounds
                .iter()
                .try_fold(0u32, |n, &b| n.checked_mul(256)?.checked_add(b as u32))?,
            salt: f.get(&0x85).copied().unwrap_or_default().to_vec(),
        })
    }

    fn open(&self, with: &[u8]) -> Option<Vec<u8>> {
        if self.short {
            unwrap(with.get(..16)?, &self.key[..24])
        } else {
            unwrap(with, &self.key)
        }
    }

    fn open_with_password(&self, pass: &[u8]) -> Option<Vec<u8>> {
        let mut k = [0u8; 32];
        let k = &mut k[..if self.short { 16 } else { 32 }];
        pbkdf2::pbkdf2_hmac::<Sha256>(pass, &self.salt, self.rounds, k);
        self.open(k)
    }
}

/// The key that opens a volume's blocks.
struct VolumeKey {
    data: Aes,
    tweak: Aes,
}

impl VolumeKey {
    fn new(data: &[u8], tweak: &[u8]) -> Option<Self> {
        Some(VolumeKey {
            data: Aes::new(data)?,
            tweak: Aes::new(tweak)?,
        })
    }

    /// Decrypt whole sectors that were encrypted as if they started at `block`.
    fn decrypt(&self, block: u64, bs: u64, b: &mut [u8]) {
        let first = block.wrapping_mul(bs / 512);
        for (i, s) in b.as_chunks_mut::<512>().0.iter_mut().enumerate() {
            xts(&self.data, &self.tweak, first.wrapping_add(i as u64), s);
        }
    }

    /// Decrypt a block of the file tree, if this is one and the key fits.
    fn node(&self, block: u64, bs: u64, b: &[u8]) -> Option<Vec<u8>> {
        let mut h: [u8; 512] = b.get(..512)?.try_into().ok()?;
        self.decrypt(block, bs, &mut h);
        if !is_fs_node(&h) {
            return None;
        }
        let mut d = b.to_vec();
        self.decrypt(block, bs, &mut d);
        checksum_ok(&d).then_some(d)
    }
}

/// An encrypted volume and the records that open it.
struct Target {
    name: String,
    uuid: [u8; 16],
    used: u64,
    key: Option<Wrapped>,
    users: Vec<([u8; 16], Option<Wrapped>)>,
    problem: Option<String>,
}

/// An APFS container with one or more encrypted volumes.
pub struct Volume {
    targets: Vec<Target>,
    software: bool,
}

impl Volume {
    pub fn open(vol: &dyn BlockSource) -> Result<Self> {
        let c = Container::open(vol)?;
        let id: [u8; 16] = c.head[72..88].try_into().unwrap();
        let software = le64(&c.head, 1264) & SOFTWARE != 0;
        let place = (le64(&c.head, 1296), le64(&c.head, 1304));
        let bag = key_bag(vol, &c, place, &id, CONTAINER_BAG);
        let lost = |what: &str| {
            Some(if software {
                format!("the {what} is damaged, so this volume can't be unlocked")
            } else {
                format!("the {what} can't be read. Either {CHIP}, or the drive is damaged")
            })
        };
        let mut targets = Vec::new();
        for v in c.volumes()?.into_iter().filter(|v| v.encrypted) {
            let mut t = Target {
                name: v.name,
                uuid: v.uuid,
                used: v.used,
                key: None,
                users: vec![],
                problem: None,
            };
            let find = |tag| {
                let all = bag.iter().flatten();
                let mut own = all.filter(|i| i.uuid == t.uuid && i.tag == tag);
                own.next().map(|i| &i.data)
            };
            t.key = find(TAG_VOLUME_KEY).and_then(|d| Wrapped::parse(d));
            let users = find(TAG_UNLOCK)
                .filter(|d| d.len() >= 16)
                .and_then(|d| key_bag(vol, &c, (le64(d, 0), le64(d, 8)), &t.uuid, VOLUME_BAG));
            if bag.is_none() {
                t.problem = lost("container's list of keys");
            } else if t.key.is_none() {
                t.problem = lost("volume's key record");
            } else if users.is_none() {
                t.problem = lost("volume's list of passwords");
            }
            t.users = users
                .into_iter()
                .flatten()
                .filter(|i| i.tag == TAG_UNLOCK)
                .map(|i| (i.uuid, Wrapped::parse(&i.data)))
                .collect();
            if t.problem.is_none() && t.users.is_empty() {
                t.problem = lost("volume's list of passwords");
            }
            targets.push(t);
        }
        ensure!(!targets.is_empty(), "no encrypted APFS volume here");
        // Blocks nobody claims most likely belong to the largest volume.
        targets.sort_by_key(|t| std::cmp::Reverse(t.used));
        Ok(Volume { targets, software })
    }

    pub fn label(&self) -> String {
        let names: Vec<_> = self.targets.iter().map(|t| t.name.as_str()).collect();
        names.join(", ")
    }

    pub fn protectors(&self) -> Vec<Protector> {
        let mut out = Vec::new();
        for (id, _) in self.targets.iter().flat_map(|t| &t.users) {
            let p = if *id == RECOVERY {
                Protector::RecoveryKey
            } else {
                Protector::Password
            };
            if !out.contains(&p) {
                out.push(p);
            }
        }
        out
    }

    /// Why none of the volumes can be unlocked, if that is known already.
    pub fn problem(&self) -> Option<String> {
        if self.targets.iter().any(|t| t.problem.is_none()) {
            return None;
        }
        self.targets.iter().find_map(|t| t.problem.clone())
    }

    /// Unlock every volume the secret fits.
    pub fn unlock(&self, vol: &dyn BlockSource, secret: Option<&Secret>) -> Result<Unlocked> {
        if let Some(p) = self.problem() {
            bail!(p);
        }
        let secret = secret.context("this volume needs its password or recovery key")?;
        let passwords = match secret {
            Secret::Text(t) => spellings(t),
            Secret::KeyFile(b) => vec![b.clone()],
        };
        let c = Container::open(vol)?;
        let vols = c.volumes()?;
        let mut keys = Vec::new();
        let mut opened = Vec::new();
        let mut problem = None;
        for t in &self.targets {
            let Some(wrapped) = &t.key else { continue };
            let mut second = None;
            for (_, user) in &t.users {
                let Some(w) = user.as_ref().filter(|w| w.rounds <= MAX_ROUNDS) else {
                    problem = Some("a password record of this volume is damaged, and the password fits none of the others".to_string());
                    continue;
                };
                second = passwords.iter().find_map(|p| w.open_with_password(p));
                if second.is_some() {
                    break;
                }
            }
            let Some(second) = second else { continue };
            let key = wrapped.open(&second).and_then(|k| {
                if wrapped.short {
                    let more = Sha256::new().chain_update(&k).chain_update(wrapped.uuid);
                    VolumeKey::new(&k, &more.finalize()[..16])
                } else {
                    VolumeKey::new(&k[..16], &k[16..])
                }
            });
            // The password is right. Does the key really open the volume?
            let root = vols.iter().find(|v| v.uuid == t.uuid).and_then(|v| {
                let at = *c.nodes(v).get(&v.root_oid)?;
                Some((
                    at,
                    vol.read_full(at.checked_mul(c.bs)?, c.bs as usize).ok()?,
                ))
            });
            match (key, root) {
                (Some(k), Some((at, b))) if checksum_ok(&b) || k.node(at, c.bs, &b).is_some() => {
                    keys.push(k);
                    opened.push(t.uuid);
                }
                _ => {
                    problem = Some(if self.software {
                        "the password is right, but the volume's key or its file tree is damaged"
                            .into()
                    } else {
                        format!("the password is right, but its contents can't be decrypted. Either {CHIP}, or the drive is damaged")
                    })
                }
            }
        }
        if keys.is_empty() {
            match problem {
                Some(p) => bail!(p),
                None if self.software => bail!("wrong password or recovery key"),
                None => bail!("wrong password or recovery key. If it is the right one, {CHIP}"),
            }
        }
        let mut live: Vec<u64> = vols
            .iter()
            .filter(|v| !v.encrypted || opened.contains(&v.uuid))
            .flat_map(|v| c.nodes(v).into_values())
            .collect();
        live.sort_unstable();
        Ok(Unlocked {
            plain: plain_areas(&c),
            bs: c.bs,
            blocks: c.blocks,
            keys,
            live,
            state: Mutex::default(),
        })
    }
}

/// A recovery key may be typed in small letters or without its dashes.
fn spellings(t: &str) -> Vec<Vec<u8>> {
    let mut out = vec![t.as_bytes().to_vec()];
    let bare: Vec<u8> = t
        .bytes()
        .filter(|b| !b"- ".contains(b))
        .map(|b| b.to_ascii_uppercase())
        .collect();
    if bare.len() == 24 && bare.iter().all(u8::is_ascii_alphanumeric) {
        let key = bare.chunks(4).collect::<Vec<_>>().join(&b'-');
        if key != out[0] {
            out.push(key);
        }
    }
    out
}

/// Areas (first block, end) that are never encrypted but can't be recognised
/// by a checksum: the checkpoints, the key bag and the allocation bitmaps.
fn plain_areas(c: &Container) -> Vec<(u64, u64)> {
    let h = &c.head;
    let count = |o| (le32(h, o) & 0x7FFF_FFFF) as u64;
    let mut v = vec![
        (0, 1),
        (le64(h, 112), count(104)),
        (le64(h, 120), count(108)),
        (le64(h, 1296), le64(h, 1304)),
    ];
    if let Some(s) = c.space_manager() {
        v.push((le64(&s, 168), le32(&s, 164) as u64));
        v.push((le64(&s, 176), le64(&s, 152)));
    }
    v.into_iter()
        .map(|(at, n)| (at, at.saturating_add(n)))
        .collect()
}

/// Who a run of blocks belongs to.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Span {
    end: u64,
    /// Newer claims win; what exists now wins from all.
    rank: u64,
    /// Which key opens it; none for a volume that is not encrypted.
    key: Option<usize>,
    /// The block number it was encrypted with, which can differ from its own.
    tweak: u64,
}

#[derive(Default)]
struct Owners(BTreeMap<u64, Span>);

impl Owners {
    fn get(&self, block: u64) -> Option<(Option<usize>, u64)> {
        let (start, s) = self.0.range(..=block).next_back()?;
        (block < s.end).then(|| (s.key, s.tweak.wrapping_add(block - start)))
    }

    fn claim(&mut self, start: u64, new: Span) {
        let from = self
            .0
            .range(..=start)
            .next_back()
            .map_or(start, |(&s, _)| s);
        let over: Vec<(u64, Span)> = self
            .0
            .range(from..new.end)
            .filter(|(_, s)| s.end > start)
            .map(|(&a, &s)| (a, s))
            .collect();
        let part = |s: Span, was: u64, from: u64, end: u64| {
            let tweak = s.tweak.wrapping_add(from - was);
            (from, Span { end, tweak, ..s })
        };
        let mut at = start;
        for (a, old) in over {
            if old.rank >= new.rank {
                if a > at {
                    self.0.extend([part(new, start, at, a)]);
                }
                at = old.end;
                continue;
            }
            self.0.remove(&a);
            if a < start {
                self.0.extend([part(old, a, a, start)]);
            }
            if old.end > new.end {
                self.0.extend([part(old, a, new.end, old.end)]);
            }
        }
        if at < new.end {
            self.0.extend([part(new, start, at, new.end)]);
        }
    }
}

#[derive(Default)]
struct State {
    /// Have the current file trees been read?
    walked: bool,
    owners: Owners,
}

/// The decrypted view. Blocks of the file tree are recognised by their
/// checksum. For file contents the file tree tells which key they need, so
/// every tree node that passes through here, old ones included, is noted.
pub struct Unlocked {
    bs: u64,
    blocks: u64,
    plain: Vec<(u64, u64)>,
    keys: Vec<VolumeKey>,
    /// Blocks of the current file trees.
    live: Vec<u64>,
    state: Mutex<State>,
}

impl Unlocked {
    /// If this is a block with a checksum, decrypt it if needed and return
    /// the key it needed.
    fn node(&self, n: u64, b: &mut [u8]) -> Option<Option<usize>> {
        // Object types are small numbers; most data fails this test.
        if le16(b, 24) < 0x100 && le32(b, 28) < 0x100 && checksum_ok(b) {
            return Some(None);
        }
        for (i, k) in self.keys.iter().enumerate() {
            if let Some(d) = k.node(n, self.bs, b) {
                b.copy_from_slice(&d);
                return Some(Some(i));
            }
        }
        None
    }

    fn note(&self, owners: &mut Owners, key: Option<usize>, b: &[u8], rank: u64) {
        if !is_fs_node(b) {
            return;
        }
        for (at, len, tweak) in extents(b) {
            let end = at.saturating_add(len.div_ceil(self.bs));
            if at == 0 || len == 0 || end > self.blocks {
                continue;
            }
            // Without a tweak the data was stored as it is.
            let key = key.filter(|_| tweak != 0);
            let span = Span {
                end,
                rank,
                key,
                tweak,
            };
            owners.claim(at, span);
        }
    }

    fn walk(&self, owners: &mut Owners, below: ReadBelow) {
        let mut b = vec![0; self.bs as usize];
        for &n in self.live.iter().filter(|&&n| n < self.blocks) {
            if below(n * self.bs, &mut b).is_ok() {
                if let Some(key) = self.node(n, &mut b) {
                    self.note(owners, key, &b, u64::MAX);
                }
            }
        }
    }

    /// Decrypt whole blocks, the first of which is block `first`.
    fn open_blocks(&self, first: u64, buf: &mut [u8], below: ReadBelow) {
        let mut state = self.state.lock().unwrap();
        let state = &mut *state;
        for (n, b) in (first..).zip(buf.chunks_exact_mut(self.bs as usize)) {
            let plain = self.plain.iter().any(|&(a, e)| (a..e).contains(&n));
            // Erased blocks stay empty.
            if plain || b.iter().all(|&x| x == 0) {
                continue;
            }
            if let Some(key) = self.node(n, b) {
                let rank = xid(b);
                self.note(&mut state.owners, key, b, rank);
                continue;
            }
            if !state.walked {
                state.walked = true;
                self.walk(&mut state.owners, below);
            }
            match state.owners.get(n) {
                Some((None, _)) => {}
                Some((Some(k), tweak)) => self.keys[k].decrypt(tweak, self.bs, b),
                None => self.keys[0].decrypt(n, self.bs, b),
            }
        }
    }
}

impl Decrypt for Unlocked {
    fn read(&self, offset: u64, buf: &mut [u8], below: ReadBelow) -> rx_media::Result<()> {
        // What follows the container is not part of it.
        let end = self.blocks * self.bs;
        let have = end.saturating_sub(offset).min(buf.len() as u64) as usize;
        let (buf, rest) = buf.split_at_mut(have);
        if !rest.is_empty() {
            below(offset + have as u64, rest)?;
        }
        if buf.is_empty() {
            return Ok(());
        }
        let first = offset / self.bs;
        let skip = (offset % self.bs) as usize;
        if skip == 0 && buf.len().is_multiple_of(self.bs as usize) {
            below(offset, buf)?;
            self.open_blocks(first, buf, below);
        } else {
            let mut t = vec![0; (skip + buf.len()).next_multiple_of(self.bs as usize)];
            below(first * self.bs, &mut t)?;
            self.open_blocks(first, &mut t, below);
            buf.copy_from_slice(&t[skip..skip + buf.len()]);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RFC 4231, test case 1 (its 20-byte key, padded with zeros).
    #[test]
    fn hmac_matches_the_standard() {
        let mut key = [0u8; 32];
        key[..20].fill(0x0B);
        let sum = hmac(&key, b"Hi There");
        assert_eq!(sum[..6], [0xB0, 0x34, 0x4C, 0x61, 0xD8, 0xDB]);
        assert_eq!(sum[28..], [0x2E, 0x32, 0xCF, 0xF7]);
    }

    #[test]
    fn newest_claim_wins() {
        let span = |end, rank, key, tweak| Span {
            end,
            rank,
            key: Some(key),
            tweak,
        };
        let mut o = Owners::default();
        o.claim(10, span(20, 5, 0, 110));
        o.claim(15, span(30, 3, 1, 215)); // older: only 20..30 is left
        assert_eq!(o.get(14), Some((Some(0), 114)));
        assert_eq!(o.get(19), Some((Some(0), 119)));
        assert_eq!(o.get(20), Some((Some(1), 220)));
        o.claim(12, span(14, 9, 2, 0)); // newer: splits the first
        assert_eq!(o.get(11), Some((Some(0), 111)));
        assert_eq!(o.get(13), Some((Some(2), 1)));
        assert_eq!(o.get(14), Some((Some(0), 114)));
        o.claim(5, span(40, 1, 3, 1000)); // oldest: fills what is free
        assert_eq!(o.get(5), Some((Some(3), 1000)));
        assert_eq!(o.get(35), Some((Some(3), 1030)));
        assert_eq!(o.get(25), Some((Some(1), 225)));
        assert_eq!((o.get(4), o.get(40)), (None, None));
    }

    #[test]
    fn recovery_key_spellings() {
        let want = b"ABCD-EF12-ABCD-EF12-ABCD-EF12".to_vec();
        assert_eq!(spellings("ABCD-EF12-ABCD-EF12-ABCD-EF12"), [want.clone()]);
        assert_eq!(spellings("abcdef12 abcdef12 abcdef12")[1], want);
        assert_eq!(spellings("a password").len(), 1);
    }

    #[test]
    fn damaged_records_are_refused() {
        let mut seed = 3u32;
        for n in 0..3000usize {
            let mut b: Vec<u8> = (0..n % 200)
                .map(|_| {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (seed >> 24) as u8
                })
                .collect();
            if let Some(f) = b.first_mut() {
                *f = 0x30;
            }
            assert!(Wrapped::parse(&b).is_none());
            b.resize(4096, 0);
            let _ = items(&b);
        }
    }
}
