//! Keys that nobody can guess.

use age::secrecy::ExposeSecret;

use crate::checksum::sha256;

/// 64 hex digits. They are the hash of a new age key, which holds 256 random bits from the
/// system: so random numbers need no crate of their own.
pub fn random_key() -> String {
    let key = age::x25519::Identity::generate().to_string();
    sha256(key.expose_secret().as_bytes())
}

/// Whether two keys are the same. How long a comparison of their hashes takes says nothing
/// about how much of a guess was right.
pub fn same_key(a: &str, b: &str) -> bool {
    sha256(a.as_bytes()) == sha256(b.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_key_is_another_one() {
        let (a, b) = (random_key(), random_key());
        assert_eq!(a.len(), 64);
        assert!(a.bytes().all(|c| c.is_ascii_hexdigit()), "{a}");
        assert_ne!(a, b);
        assert!(same_key(&a, &a.clone()) && !same_key(&a, &b));
        assert!(!same_key(&a, "") && !same_key(&a, &a[..63]));
    }
}
