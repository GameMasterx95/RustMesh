use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustmesh_core::{Error, Result, ids};
use serde::{Deserialize, Serialize};
use std::{fs, io::Write, os::unix::fs::OpenOptionsExt, path::Path};

/// SHA-256 of a server's certificate.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Fingerprint(pub [u8; 32]);

impl Fingerprint {
    pub fn of(cert: &[u8]) -> Self {
        Self(ids::digest(cert))
    }

    pub fn from_slice(b: &[u8]) -> Option<Self> {
        b.try_into().ok().map(Self)
    }
}

impl std::fmt::Debug for Fingerprint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&B64.encode(self.0))
    }
}

impl Serialize for Fingerprint {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&B64.encode(self.0))
    }
}

impl<'de> Deserialize<'de> for Fingerprint {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = String::deserialize(d)?;
        let bytes = B64.decode(&text).ok().and_then(|b| Self::from_slice(&b));
        bytes.ok_or_else(|| serde::de::Error::custom("not a fingerprint"))
    }
}

/// This server's certificate, made on the first start and kept in the data folder.
#[derive(Clone)]
pub struct Identity {
    pub cert: CertificateDer<'static>,
    key: Vec<u8>,
    pub fingerprint: Fingerprint,
}

#[derive(Serialize, Deserialize)]
struct Stored {
    cert: String,
    key: String,
}

/// Writes a private file whole or not at all.
pub fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let new = path.with_extension("new");
    let mut f =
        fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&new)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    fs::rename(new, path)
}

impl Identity {
    pub fn load_or_create(path: &Path) -> Result<Self> {
        let at = |e: std::io::Error| Error::Internal(format!("{}: {e}", path.display()));
        if !path.exists() {
            let made = rcgen::generate_simple_self_signed(vec!["rustmesh".to_owned()])
                .map_err(Error::internal)?;
            let stored = Stored {
                cert: B64.encode(made.cert.der()),
                key: B64.encode(made.signing_key.serialize_der()),
            };
            write_private(path, &serde_json::to_vec(&stored).map_err(Error::internal)?)
                .map_err(at)?;
        }
        let bad = |e: String| Error::Internal(format!("{}: {e}", path.display()));
        let stored: Stored =
            serde_json::from_slice(&fs::read(path).map_err(at)?).map_err(|e| bad(e.to_string()))?;
        let cert = B64.decode(stored.cert).map_err(|e| bad(e.to_string()))?;
        let key = B64.decode(stored.key).map_err(|e| bad(e.to_string()))?;
        let fingerprint = Fingerprint::of(&cert);
        Ok(Self { cert: cert.into(), key, fingerprint })
    }

    pub fn key(&self) -> PrivateKeyDer<'static> {
        PrivatePkcs8KeyDer::from(self.key.clone()).into()
    }
}

/// What a server shows so that another can link it: who it is, and a secret to prove that
/// whoever links it was given the key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeKey {
    pub fingerprint: Fingerprint,
    pub secret: [u8; 32],
}

impl NodeKey {
    pub fn parse(text: &str) -> Result<Self> {
        let bytes = text.trim().strip_prefix("nk_").and_then(|t| B64.decode(t).ok());
        let parts = bytes.as_deref().and_then(|b| {
            let (f, s) = b.split_first_chunk::<32>()?;
            Some(Self { fingerprint: Fingerprint(*f), secret: s.try_into().ok()? })
        });
        parts.ok_or_else(|| Error::invalid("invalid_node_key", "that is not a server's link key"))
    }
}

impl std::fmt::Display for NodeKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut bytes = self.fingerprint.0.to_vec();
        bytes.extend(self.secret);
        write!(f, "nk_{}", B64.encode(bytes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_keys_round_trip() {
        let key = NodeKey { fingerprint: Fingerprint([3; 32]), secret: [9; 32] };
        assert_eq!(NodeKey::parse(&format!(" {key}\n")).unwrap(), key);
        for bad in ["", "nk_", "nk_abc", "sk_x", &key.to_string()[..60]] {
            assert!(NodeKey::parse(bad).is_err(), "{bad}");
        }
    }
}
