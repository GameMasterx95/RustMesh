use crate::{Error, Result};
use argon2::{
    Argon2,
    password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash},
};
use std::sync::LazyLock;
use tokio::sync::Semaphore;

/// Each Argon2id run takes 19 MiB and a full core. The bound keeps a burst of logins
/// from exhausting the machine; extra requests wait their turn.
static SLOTS: LazyLock<Semaphore> = LazyLock::new(|| {
    Semaphore::new(std::thread::available_parallelism().map_or(2, |n| n.get()).min(16))
});

/// Checked when an account does not exist, so both cases take the same time.
static DUMMY: LazyLock<String> =
    LazyLock::new(|| hash_now("no account has this password").expect("argon2 works"));

pub fn check_strength(password: &str) -> Result<()> {
    if password.chars().count() < 8 || password.len() > 256 {
        return Err(Error::invalid("invalid_password", "password must be 8 to 256 characters"));
    }
    Ok(())
}

fn hash_now(password: &str) -> Result<String> {
    Ok(Argon2::default().hash_password(password.as_bytes()).map_err(Error::internal)?.to_string())
}

pub async fn hash(password: &str) -> Result<String> {
    check_strength(password)?;
    let password = password.to_owned();
    let _slot = SLOTS.acquire().await.map_err(Error::internal)?;
    tokio::task::spawn_blocking(move || hash_now(&password)).await.map_err(Error::internal)?
}

/// Pass `None` when the account was not found: it still does the work, then says no.
pub async fn verify(password: &str, stored: Option<String>) -> Result<bool> {
    if password.len() > 256 {
        return Ok(false);
    }
    let password = password.to_owned();
    let _slot = SLOTS.acquire().await.map_err(Error::internal)?;
    tokio::task::spawn_blocking(move || {
        let exists = stored.is_some();
        let stored = stored.unwrap_or_else(|| DUMMY.clone());
        let parsed = PasswordHash::new(&stored).map_err(Error::internal)?;
        Ok(Argon2::default().verify_password(password.as_bytes(), &parsed).is_ok() && exists)
    })
    .await
    .map_err(Error::internal)?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn verifies_only_the_right_password() {
        let h = hash("correct horse").await.unwrap();
        assert!(h.starts_with("$argon2id$"));
        assert!(verify("correct horse", Some(h.clone())).await.unwrap());
        assert!(!verify("wrong horse", Some(h)).await.unwrap());
        assert!(!verify("no account has this password", None).await.unwrap());
        assert!(hash("short").await.is_err());
    }
}
