//! The PIN that keeps a viewer from changing the wall by accident.
//!
//! This is a gate against a stray hand on a remote, not a security boundary:
//! anyone who can edit the configuration file or rebuild the program can get
//! past it. What the file holds is therefore a stretched, salted hash rather
//! than the PIN itself, so a glance at the configuration does not give it away.
//!
//! The stretch is PBKDF2-HMAC-SHA256. Because this gate only stops a stray
//! hand on a remote - anybody who owns the machine can edit the file or
//! rebuild the program - its work factor is deliberately light: a couple of
//! thousand rounds keeps the digits out of plain sight without making a
//! television hesitate on every keypad press. Rounds travel with the record,
//! so a PIN written by an older, heavier build still checks out; the count is
//! capped before any derivation runs, because it is the one part of the input
//! the authentication does not cover.

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use pbkdf2::pbkdf2_hmac;
use sha2::Sha256;

use crate::config::PinRecord;

/// Shortest PIN this gate accepts. Digits only, as long as the viewer likes.
pub const PIN_MIN_LEN: usize = 4;
/// PBKDF2 iterations for a new PIN. Light on purpose: this is a gate against
/// a stray hand, not a security boundary, and 2,000 rounds keeps a keypad
/// press instant even on the slowest box we run on. Records keep their own
/// count, so ones written with a higher value still verify unchanged.
pub const DEFAULT_ROUNDS: u32 = 2_000;
/// Most iterations a stored hash may ask for before it is refused.
pub const MAX_ROUNDS: u32 = 1_000_000;
/// Bytes of salt mixed into every derivation.
const SALT_LEN: usize = 16;
/// Bytes PBKDF2 produces.
const HASH_LEN: usize = 32;

/// Why a PIN was refused. The UI turns these into the two messages a viewer
/// needs - "digits only, at least four" while setting one, and "wrong PIN"
/// while checking one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinError {
    /// Fewer than [`PIN_MIN_LEN`] characters.
    TooShort,
    /// Something other than an ASCII digit.
    NotDigits,
    /// The stored hash could not be read or named an unreasonable round count.
    InvalidHash,
}

impl std::fmt::Display for PinError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = match self {
            Self::TooShort => "the PIN needs at least four digits",
            Self::NotDigits => "the PIN has to be digits only",
            Self::InvalidHash => "the PIN record in the configuration is damaged",
        };
        f.write_str(text)
    }
}

impl std::error::Error for PinError {}

/// Whether a string is a PIN this gate accepts: digits only, long enough.
pub fn valid_pin(pin: &str) -> Result<(), PinError> {
    if pin.len() < PIN_MIN_LEN {
        return Err(PinError::TooShort);
    }
    if !pin.bytes().all(|b| b.is_ascii_digit()) {
        return Err(PinError::NotDigits);
    }
    Ok(())
}

/// Derives the hash for a PIN under a salt and a round count.
pub fn hash_pin(pin: &str, salt: &[u8], rounds: u32) -> [u8; HASH_LEN] {
    let mut key = [0u8; HASH_LEN];
    pbkdf2_hmac::<Sha256>(pin.as_bytes(), salt, rounds, &mut key);
    key
}

/// Makes a fresh record for a PIN, with a new salt every time.
///
/// The salt comes from the system: reusing one would let two PINs be checked
/// against each other, which is the one thing a salt exists to prevent.
pub fn set_pin(pin: &str) -> Result<PinRecord, PinError> {
    valid_pin(pin)?;
    let mut salt = [0u8; SALT_LEN];
    getrandom::getrandom(&mut salt).map_err(|_| PinError::InvalidHash)?;
    let hash = hash_pin(pin, &salt, DEFAULT_ROUNDS);
    Ok(PinRecord {
        salt: BASE64.encode(salt),
        hash: BASE64.encode(hash),
        rounds: DEFAULT_ROUNDS,
        len: pin.len(),
    })
}

/// Checks a PIN against a stored record, without early exit on a mismatch.
///
/// Every byte of the two hashes is visited whether or not the first one
/// differs, so a wrong guess takes the same path as a right one. Decoding
/// failures take a different path, but they say nothing about the PIN.
pub fn verify_pin(pin: &str, record: &PinRecord) -> bool {
    if record.rounds == 0 || record.rounds > MAX_ROUNDS {
        return false;
    }
    let (Ok(salt), Ok(expected)) = (
        BASE64.decode(record.salt.as_bytes()),
        BASE64.decode(record.hash.as_bytes()),
    ) else {
        return false;
    };
    if salt.len() != SALT_LEN || expected.len() != HASH_LEN {
        return false;
    }
    let actual = hash_pin(pin, &salt, record.rounds);
    let mut diff = 0u8;
    for (a, b) in actual.iter().zip(expected.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_digits_of_enough_length_are_accepted() {
        assert!(valid_pin("1234").is_ok());
        assert!(valid_pin("1234567890").is_ok());
        assert_eq!(valid_pin("123"), Err(PinError::TooShort));
        assert_eq!(valid_pin("12a4"), Err(PinError::NotDigits));
        assert_eq!(valid_pin("12 4"), Err(PinError::NotDigits));
        assert_eq!(valid_pin(""), Err(PinError::TooShort));
    }

    #[test]
    fn a_pin_cannot_be_set_unless_it_is_valid() {
        assert!(set_pin("1234").is_ok());
        assert!(set_pin("12a4").is_err());
        assert!(set_pin("123").is_err());
    }

    #[test]
    fn the_right_pin_opens_and_a_wrong_one_does_not() {
        let record = set_pin("4821").unwrap();
        assert!(verify_pin("4821", &record));
        assert!(!verify_pin("4822", &record));
        assert!(!verify_pin("", &record));
        assert!(!verify_pin("48210", &record));
    }

    #[test]
    fn every_record_has_its_own_salt() {
        let a = set_pin("4821").unwrap();
        let b = set_pin("4821").unwrap();
        assert_ne!(a.salt, b.salt, "two PINs share no salt");
        assert_ne!(a.hash, b.hash, "so the same PIN hashes differently");
        assert!(verify_pin("4821", &a));
        assert!(verify_pin("4821", &b));
    }

    #[test]
    fn neither_the_pin_nor_its_digest_is_plain_in_the_record() {
        let record = set_pin("4821").unwrap();
        assert!(!record.salt.contains("4821"));
        assert!(!record.hash.contains("4821"));
        assert_eq!(BASE64.decode(&record.hash).unwrap().len(), HASH_LEN);
        assert_eq!(BASE64.decode(&record.salt).unwrap().len(), SALT_LEN);
    }

    #[test]
    fn a_damaged_or_greedy_record_is_refused() {
        let mut record = set_pin("4821").unwrap();
        assert!(!verify_pin("4821", &PinRecord { rounds: 0, ..record.clone() }));
        assert!(!verify_pin("4821", &PinRecord { rounds: MAX_ROUNDS + 1, ..record.clone() }));

        record.hash = "not base64!".to_string();
        assert!(!verify_pin("4821", &record));
        record = set_pin("4821").unwrap();
        record.salt = BASE64.encode([0u8; 4]);
        assert!(!verify_pin("4821", &record));
    }
}
