//! Checks the ID tokens that "Sign in with Google" gives to a game.
use jsonwebtoken::{Algorithm, DecodingKey, Validation, jwk::JwkSet};
use rustmesh_core::{Error, Result, methods, players::External};
use serde::Deserialize;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

pub const CERTS_URL: &str = "https://www.googleapis.com/oauth2/v3/certs";
const MAX_AGE: Duration = Duration::from_secs(3600);
/// Tokens with made-up key ids must not make us call Google every time.
const MIN_REFRESH: Duration = Duration::from_secs(30);

pub struct Google {
    http: reqwest::Client,
    url: String,
    keys: Mutex<Option<(Instant, JwkSet)>>,
}

#[derive(Deserialize)]
struct Claims {
    sub: String,
    email: Option<String>,
}

const INVALID: Error = Error::unauthorized("invalid_google_token", "Google sign-in was not valid");

impl Google {
    pub fn new(url: String) -> Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(8))
            .build()
            .map_err(Error::internal)?;
        Ok(Self { http, url, keys: Mutex::new(None) })
    }

    async fn key(&self, kid: &str) -> Result<DecodingKey> {
        let mut cache = self.keys.lock().await;
        let find = |set: &JwkSet| set.find(kid).map(DecodingKey::from_jwk);
        if let Some((at, set)) = &*cache {
            let known = find(set);
            if (known.is_some() && at.elapsed() < MAX_AGE)
                || (known.is_none() && at.elapsed() < MIN_REFRESH)
            {
                return known.ok_or(INVALID)?.map_err(|_| INVALID);
            }
        }
        let fetched = async {
            self.http.get(&self.url).send().await?.error_for_status()?.json::<JwkSet>().await
        }
        .await;
        match fetched {
            Ok(set) => *cache = Some((Instant::now(), set)),
            // Known keys stay good while Google cannot be reached.
            Err(e) if cache.is_some() => tracing::warn!("cannot refresh Google keys: {e}"),
            Err(e) => return Err(Error::Internal(format!("cannot fetch Google keys: {e}"))),
        }
        cache.as_ref().and_then(|(_, set)| find(set)).ok_or(INVALID)?.map_err(|_| INVALID)
    }

    /// Accepts only tokens issued by Google for one of the project's own client IDs.
    pub async fn verify(&self, token: &str, client_ids: &[String]) -> Result<External> {
        let header = jsonwebtoken::decode_header(token).map_err(|_| INVALID)?;
        if header.alg != Algorithm::RS256 {
            return Err(INVALID);
        }
        let key = self.key(header.kid.as_deref().ok_or(INVALID)?).await?;
        let mut v = Validation::new(Algorithm::RS256);
        v.set_audience(client_ids);
        v.set_issuer(&["https://accounts.google.com", "accounts.google.com"]);
        v.set_required_spec_claims(&["exp", "aud", "iss", "sub"]);
        let claims = jsonwebtoken::decode::<Claims>(token, &key, &v).map_err(|_| INVALID)?.claims;
        Ok(External { method: methods::GOOGLE, subject: claims.sub, label: claims.email })
    }
}
