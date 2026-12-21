//! Ransomware triage and recovery for Windows (and any other) volumes.
//!
//! What this can and cannot do — stated plainly, because victims are under
//! pressure and deserve honesty:
//!
//! * Modern ransomware that uses AES/ChaCha20 with per-file keys wrapped by
//!   RSA/ECC **cannot be decrypted without the attacker's private key**. No
//!   tool, open or commercial, breaks that cryptography.
//! * What *does* work, and what this crate automates:
//!   1. **Volume Shadow Copies** that the malware failed to delete ([`shadow`]).
//!   2. **Deleted originals**: many families write an encrypted copy and
//!      delete the original, which stays in free space until overwritten.
//!      Carve the disk image with `diskwitness carve` ([`plan`] recommends this).
//!   3. **Intermittent / partial encryption**: most fast families (LockBit,
//!      BlackCat, Play, Black Basta…) encrypt only the first block or every
//!      Nth block. The plaintext regions are salvaged and embedded files are
//!      carved out of them ([`salvage`]).
//!   4. **Weak or broken crypto**: static XOR keys, keystream reuse across
//!      files. Given one original/encrypted pair the keystream is recovered
//!      and applied to other files, verified by file structure ([`keystream`]).
//!   5. **Known free decryptors**: the family is identified from extension
//!      and ransom-note names and matched to public decryptors
//!      ([`families`]); always confirm at <https://www.nomoreransom.org>.
//!
//! Everything here reads the affected files; outputs go to a separate
//! destination. Nothing is modified in place.

pub mod entropy;
pub mod families;
pub mod keystream;
pub mod magic;
pub mod plan;
pub mod salvage;
pub mod scan;
pub mod shadow;
