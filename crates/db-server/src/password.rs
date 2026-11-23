//! Password hashing for user access and the hosted Studio: Argon2id, salted, PHC strings.
use argon2::{
    Argon2,
    password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString},
};

/// The stored form of a password of 12 to 256 bytes. The password itself is never kept.
pub fn hash(password: &str) -> Result<String, &'static str> {
    if !(12..=256).contains(&password.len()) {
        return Err("Passwords must contain 12..256 bytes");
    }
    let mut salt = [0; 16];
    getrandom::getrandom(&mut salt).map_err(|_| "OS entropy unavailable")?;
    let salt = SaltString::encode_b64(&salt).map_err(|_| "Password salt failed")?;
    Ok(Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map_err(|_| "Password hashing failed")?
        .to_string())
}

/// Deliberately slow. Callers bound how many run at once.
pub fn verify(hash: &str, password: &str) -> bool {
    password.len() <= 256
        && PasswordHash::new(hash).is_ok_and(|parsed| {
            Argon2::default()
                .verify_password(password.as_bytes(), &parsed)
                .is_ok()
        })
}

pub fn well_formed(hash: &str) -> bool {
    PasswordHash::new(hash).is_ok()
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_hash_verifies_only_its_own_password_and_never_contains_it() {
        let stored = super::hash("correct horse battery").unwrap();
        assert!(!stored.contains("correct horse"));
        assert!(super::well_formed(&stored));
        assert!(super::verify(&stored, "correct horse battery"));
        assert!(!super::verify(&stored, "correct horse batterz"));
        assert_ne!(stored, super::hash("correct horse battery").unwrap());
        assert!(super::hash("short").is_err());
        assert!(!super::verify("not a hash", "correct horse battery"));
    }
}
