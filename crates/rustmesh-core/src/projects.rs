use crate::{Error, ProjectId, Result, ids};
use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::PgPool;

pub const MAX_IMAGE_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub has_image: bool,
    pub registration_open: bool,
    pub allowed_origins: Vec<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub player_count: i64,
    pub key_hint: String,
    pub key_created_at: DateTime<Utc>,
    /// Set while the previous key still works after a rotation.
    pub old_key_expires_at: Option<DateTime<Utc>>,
}

const SELECT: &str = "SELECT p.id, p.name, p.image IS NOT NULL AS has_image, p.registration_open,
    p.allowed_origins, p.created_at, p.updated_at,
    (SELECT count(*) FROM players WHERE project_id = p.id) AS player_count,
    k.hint AS key_hint, k.created_at AS key_created_at,
    (SELECT max(expires_at) FROM project_keys
      WHERE project_id = p.id AND expires_at > now()) AS old_key_expires_at
    FROM projects p JOIN project_keys k ON k.project_id = p.id AND k.expires_at IS NULL";

/// What the player API needs to know on every request.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Access {
    pub registration_open: bool,
    pub allowed_origins: Vec<String>,
    /// The script version in use, if any.
    pub script_version: Option<i32>,
}

fn clean_name(name: &str) -> Result<&str> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 60 {
        return Err(Error::invalid("invalid_name", "name must be 1 to 60 characters"));
    }
    Ok(name)
}

/// Accepts exact web origins only (`https://game.example.com`, `http://localhost:5173`).
fn clean_origin(origin: &str) -> Result<String> {
    let o = origin.trim().trim_end_matches('/').to_ascii_lowercase();
    let host = o.strip_prefix("https://").or_else(|| o.strip_prefix("http://"));
    let ok = host.is_some_and(|h| {
        !h.is_empty()
            && h.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']'))
    });
    if ok {
        Ok(o)
    } else {
        Err(Error::invalid("invalid_origin", format!("not a website origin: {origin}")))
    }
}

fn new_key() -> (String, Vec<u8>, String) {
    let key = ids::new_secret("sk");
    let hint = format!("sk_…{}", &key[key.len() - 4..]);
    let hash = ids::hash_secret(&key);
    (key, hash, hint)
}

/// Returns the project and its private key, which cannot be read again later.
pub async fn create(db: &PgPool, name: &str) -> Result<(Project, String)> {
    let name = clean_name(name)?;
    let id = ProjectId::generate();
    let (key, hash, hint) = new_key();
    let mut tx = db.begin().await?;
    sqlx::query("INSERT INTO projects (id, name) VALUES ($1, $2)")
        .bind(&id)
        .bind(name)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO project_keys (key_hash, project_id, hint) VALUES ($1, $2, $3)")
        .bind(hash)
        .bind(&id)
        .bind(hint)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok((get(db, &id).await?, key))
}

pub async fn list(db: &PgPool) -> Result<Vec<Project>> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!("{SELECT} ORDER BY p.created_at DESC")))
        .fetch_all(db)
        .await?)
}

pub async fn get(db: &PgPool, id: &ProjectId) -> Result<Project> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!("{SELECT} WHERE p.id = $1")))
        .bind(id)
        .fetch_optional(db)
        .await?
        .ok_or(Error::NotFound("project"))
}

pub async fn access(db: &PgPool, id: &ProjectId) -> Result<Access> {
    sqlx::query_as(
        "SELECT registration_open, allowed_origins, script_version FROM projects WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(db)
    .await?
    .ok_or(Error::NotFound("project"))
}

pub async fn update(
    db: &PgPool,
    id: &ProjectId,
    name: Option<&str>,
    registration_open: Option<bool>,
    allowed_origins: Option<&[String]>,
) -> Result<Project> {
    let name = name.map(clean_name).transpose()?;
    let origins = allowed_origins
        .map(|list| {
            if list.len() > 50 {
                return Err(Error::invalid("invalid_origin", "at most 50 origins"));
            }
            list.iter().map(|o| clean_origin(o)).collect::<Result<Vec<_>>>()
        })
        .transpose()?;
    sqlx::query(
        "UPDATE projects SET name = coalesce($2, name),
            registration_open = coalesce($3, registration_open),
            allowed_origins = coalesce($4, allowed_origins), updated_at = now()
         WHERE id = $1",
    )
    .bind(id)
    .bind(name)
    .bind(registration_open)
    .bind(origins)
    .execute(db)
    .await?;
    get(db, id).await
}

pub async fn delete(db: &PgPool, id: &ProjectId) -> Result<()> {
    let done = sqlx::query("DELETE FROM projects WHERE id = $1").bind(id).execute(db).await?;
    if done.rows_affected() == 0 { Err(Error::NotFound("project")) } else { Ok(()) }
}

/// Decides the type from the bytes; SVG is refused because it can carry scripts.
fn image_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if bytes.len() > 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

pub async fn set_image(db: &PgPool, id: &ProjectId, bytes: Option<&[u8]>) -> Result<()> {
    let kind = match bytes {
        None => None,
        Some(b) if b.len() > MAX_IMAGE_BYTES => {
            return Err(Error::invalid("image_too_large", "images can be up to 2 MB"));
        }
        Some(b) => Some(image_type(b).ok_or_else(|| {
            Error::invalid("invalid_image", "the image must be PNG, JPEG or WebP")
        })?),
    };
    let done = sqlx::query(
        "UPDATE projects SET image = $2, image_type = $3, updated_at = now() WHERE id = $1",
    )
    .bind(id)
    .bind(bytes)
    .bind(kind)
    .execute(db)
    .await?;
    if done.rows_affected() == 0 { Err(Error::NotFound("project")) } else { Ok(()) }
}

pub async fn image(db: &PgPool, id: &ProjectId) -> Result<(String, Vec<u8>)> {
    sqlx::query_as("SELECT image_type, image FROM projects WHERE id = $1 AND image IS NOT NULL")
        .bind(id)
        .fetch_optional(db)
        .await?
        .ok_or(Error::NotFound("image"))
}

/// Issues a new private key. With `keep_old` the previous one works 24 more hours;
/// otherwise every earlier key stops working at once.
pub async fn rotate_key(db: &PgPool, id: &ProjectId, keep_old: bool) -> Result<String> {
    let (key, hash, hint) = new_key();
    let mut tx = db.begin().await?;
    // Serialises concurrent rotations of the same project.
    sqlx::query("SELECT 1 FROM projects WHERE id = $1 FOR UPDATE")
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::NotFound("project"))?;
    let retire = if keep_old {
        "UPDATE project_keys SET expires_at = now() + interval '24 hours'
         WHERE project_id = $1 AND expires_at IS NULL"
    } else {
        "DELETE FROM project_keys WHERE project_id = $1"
    };
    sqlx::query(retire).bind(id).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO project_keys (key_hash, project_id, hint) VALUES ($1, $2, $3)")
        .bind(hash)
        .bind(id)
        .bind(hint)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(key)
}

pub async fn check_key(db: &PgPool, id: &ProjectId, key: &str) -> Result<()> {
    sqlx::query(
        "SELECT 1 FROM project_keys WHERE key_hash = $1 AND project_id = $2
         AND (expires_at IS NULL OR expires_at > now())",
    )
    .bind(ids::hash_secret(key))
    .bind(id)
    .fetch_optional(db)
    .await?
    .map(|_| ())
    .ok_or(Error::unauthorized("invalid_key", "the private key is not valid for this project"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origins_are_normalised_and_checked() {
        assert_eq!(
            clean_origin(" https://Game.Example.com/ ").unwrap(),
            "https://game.example.com"
        );
        assert_eq!(clean_origin("http://localhost:5173").unwrap(), "http://localhost:5173");
        for bad in ["*", "game.com", "https://", "https://a.com/path", "javascript:alert(1)"] {
            assert!(clean_origin(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn image_type_comes_from_the_bytes() {
        assert_eq!(image_type(b"\x89PNG\r\n\x1a\nrest"), Some("image/png"));
        assert_eq!(image_type(b"<svg onload=alert(1)>"), None);
    }
}
