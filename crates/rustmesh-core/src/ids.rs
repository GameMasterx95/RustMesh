use crate::{Error, Result};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fmt;

/// Public identifier of a project. Every query on project data takes one, so data
/// from two projects cannot be mixed by forgetting a filter.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, sqlx::Type)]
#[sqlx(transparent)]
#[serde(transparent)]
pub struct ProjectId(String);

impl ProjectId {
    pub fn generate() -> Self {
        const ALPHABET: &[u8; 32] = b"abcdefghijkmnpqrstuvwxyz23456789";
        let id: String =
            random_bytes::<20>().iter().map(|b| ALPHABET[(b & 31) as usize] as char).collect();
        Self(format!("prj_{id}"))
    }

    pub fn parse(s: &str) -> Result<Self> {
        let ok = s.strip_prefix("prj_").is_some_and(|r| {
            r.len() == 20 && r.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        });
        if ok { Ok(Self(s.to_owned())) } else { Err(Error::NotFound("project")) }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ProjectId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0; N];
    getrandom::fill(&mut b).expect("the operating system must provide randomness");
    b
}

/// A 256-bit random secret such as `sk_…`. Only [`hash_secret`] of it is ever stored.
pub fn new_secret(prefix: &str) -> String {
    format!("{prefix}_{}", URL_SAFE_NO_PAD.encode(random_bytes::<32>()))
}

pub fn digest(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// Secrets are uniformly random, so a plain digest is enough; passwords use Argon2.
pub fn hash_secret(secret: &str) -> Vec<u8> {
    Sha256::digest(secret.as_bytes()).to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_ids_round_trip_and_reject_garbage() {
        let id = ProjectId::generate();
        assert_eq!(ProjectId::parse(id.as_str()).unwrap(), id);
        for bad in ["", "prj_", "prj_short", "prj_ABCDEFGHIJKLMNOPQRST", "x' OR 1=1"] {
            assert!(ProjectId::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn secrets_are_unique() {
        assert_ne!(new_secret("sk"), new_secret("sk"));
    }
}
