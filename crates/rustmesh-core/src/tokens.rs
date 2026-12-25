use crate::{Error, ProjectId, Result, ids};
use ed25519_dalek::{SigningKey, pkcs8::EncodePrivateKey};
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation};
use serde::{Deserialize, Serialize};
use std::{fs, io::Write, os::unix::fs::OpenOptionsExt, path::Path};
use uuid::Uuid;

pub const ACCESS_TTL_SECS: i64 = 15 * 60;
const ISSUER: &str = "rustmesh";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Claims {
    pub iss: String,
    /// The project: a token of one project is never valid in another.
    pub aud: String,
    pub sub: Uuid,
    pub sid: Uuid,
    pub iat: i64,
    pub exp: i64,
}

/// Signs player access tokens with Ed25519, so other servers can verify them with
/// the public half only.
pub struct Signer {
    encoding: EncodingKey,
    decoding: DecodingKey,
    public: [u8; 32],
    seed: [u8; 32],
}

impl Signer {
    pub fn from_seed(seed: [u8; 32]) -> Result<Self> {
        let key = SigningKey::from_bytes(&seed);
        let der = key.to_pkcs8_der().map_err(Error::internal)?;
        Ok(Self {
            encoding: EncodingKey::from_ed_der(der.as_bytes()),
            decoding: DecodingKey::from_ed_der(key.verifying_key().as_bytes()),
            public: key.verifying_key().to_bytes(),
            seed,
        })
    }

    pub fn public_key(&self) -> [u8; 32] {
        self.public
    }

    /// The private half, for the standby server only.
    pub fn seed(&self) -> [u8; 32] {
        self.seed
    }

    /// Reads the key file, creating it (mode 0600) on the first start.
    pub fn load_or_create(path: &Path) -> Result<Self> {
        let at = |e: std::io::Error| Error::Internal(format!("{}: {e}", path.display()));
        match fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path) {
            Ok(mut f) => {
                f.write_all(&ids::random_bytes::<32>()).map_err(at)?;
                f.sync_all().map_err(at)?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(at(e)),
        }
        let seed = fs::read(path).map_err(at)?;
        let seed = seed
            .try_into()
            .map_err(|_| Error::Internal(format!("{}: not a 32-byte key", path.display())))?;
        Self::from_seed(seed)
    }

    pub fn issue(&self, project: &ProjectId, player: Uuid, session: Uuid) -> Result<String> {
        let now = chrono::Utc::now().timestamp();
        let claims = Claims {
            iss: ISSUER.into(),
            aud: project.to_string(),
            sub: player,
            sid: session,
            iat: now,
            exp: now + ACCESS_TTL_SECS,
        };
        jsonwebtoken::encode(&Header::new(Algorithm::EdDSA), &claims, &self.encoding)
            .map_err(Error::internal)
    }

    pub fn verify(&self, project: &ProjectId, token: &str) -> Result<Claims> {
        let mut v = Validation::new(Algorithm::EdDSA);
        v.set_audience(&[project.as_str()]);
        v.set_issuer(&[ISSUER]);
        v.set_required_spec_claims(&["exp", "aud", "iss", "sub"]);
        v.leeway = 5;
        jsonwebtoken::decode::<Claims>(token, &self.decoding, &v)
            .map(|d| d.claims)
            .map_err(|_| Error::unauthorized("invalid_token", "the session is invalid or expired"))
    }
}

pub const TICKET_TTL_SECS: i64 = 30;

/// Lets one player enter one room. Signed, so the server that hosts the room can check it
/// without asking the one that issued it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Ticket {
    iss: String,
    aud: String,
    exp: i64,
    pub room: Uuid,
    /// The player.
    pub sub: Uuid,
}

impl Signer {
    pub fn issue_ticket(&self, project: &ProjectId, room: Uuid, player: Uuid) -> Result<String> {
        let ticket = Ticket {
            iss: ISSUER.into(),
            aud: ticket_audience(project),
            exp: chrono::Utc::now().timestamp() + TICKET_TTL_SECS,
            room,
            sub: player,
        };
        jsonwebtoken::encode(&Header::new(Algorithm::EdDSA), &ticket, &self.encoding)
            .map_err(Error::internal)
    }

    pub fn verify_ticket(&self, project: &ProjectId, token: &str) -> Result<Ticket> {
        check_ticket(&self.decoding, project, token)
    }
}

/// The audience differs from an access token's, so neither passes for the other.
fn ticket_audience(project: &ProjectId) -> String {
    format!("room:{project}")
}

fn check_ticket(key: &DecodingKey, project: &ProjectId, token: &str) -> Result<Ticket> {
    let mut v = Validation::new(Algorithm::EdDSA);
    v.set_audience(&[ticket_audience(project)]);
    v.set_issuer(&[ISSUER]);
    v.set_required_spec_claims(&["exp", "aud", "iss", "sub"]);
    v.leeway = 5;
    jsonwebtoken::decode::<Ticket>(token, key, &v)
        .map(|d| d.claims)
        .map_err(|_| Error::unauthorized("invalid_ticket", "the ticket is invalid or expired"))
}

/// Checks tickets issued by another server, with the public half of its key.
pub fn verify_ticket_from(public: &[u8; 32], project: &ProjectId, token: &str) -> Result<Ticket> {
    check_ticket(&DecodingKey::from_ed_der(public), project, token)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_bound_to_their_project_and_key() {
        let signer = Signer::from_seed([7; 32]).unwrap();
        let (a, b) = (ProjectId::generate(), ProjectId::generate());
        let player = Uuid::now_v7();
        let token = signer.issue(&a, player, Uuid::now_v7()).unwrap();
        assert_eq!(signer.verify(&a, &token).unwrap().sub, player);
        assert!(signer.verify(&b, &token).is_err());
        let ticket = signer.issue_ticket(&a, Uuid::now_v7(), player).unwrap();
        assert_eq!(signer.verify_ticket(&a, &ticket).unwrap().sub, player);
        assert!(signer.verify_ticket(&b, &ticket).is_err());
        assert!(verify_ticket_from(&signer.public_key(), &a, &ticket).is_ok());
        assert!(verify_ticket_from(&[7; 32], &a, &ticket).is_err());
        assert!(signer.verify(&a, &ticket).is_err() && signer.verify_ticket(&a, &token).is_err());
        assert!(Signer::from_seed([8; 32]).unwrap().verify(&a, &token).is_err());
    }
}
