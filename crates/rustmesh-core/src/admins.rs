use crate::{Error, Result, ids, password};
use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

pub const DEFAULT_USERNAME: &str = "admin";
/// Published in the docs, so whoever signs in with it must replace it first.
pub const DEFAULT_PASSWORD: &str = "rustmesh";
pub const SESSION_DAYS: i32 = 7;

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Admin {
    pub id: Uuid,
    pub username: String,
    pub must_change_password: bool,
}

fn clean_username(name: &str) -> Result<&str> {
    let name = name.trim();
    if name.chars().count() < 3 || name.chars().count() > 32 || name.contains(char::is_whitespace) {
        return Err(Error::invalid(
            "invalid_username",
            "username must be 3 to 32 characters, no spaces",
        ));
    }
    Ok(name)
}

fn check_not_default(new: &str) -> Result<()> {
    if new == DEFAULT_PASSWORD {
        return Err(Error::invalid("default_password", "choose a password other than the default"));
    }
    password::check_strength(new)
}

/// Creates the first administrator if there is none. Later starts change nothing.
pub async fn seed(db: &PgPool, username: Option<&str>, pass: Option<&str>) -> Result<()> {
    if sqlx::query("SELECT 1 FROM admins").fetch_optional(db).await?.is_some() {
        return Ok(());
    }
    let username = clean_username(username.unwrap_or(DEFAULT_USERNAME))?;
    let pass = pass.unwrap_or(DEFAULT_PASSWORD);
    sqlx::query(
        "INSERT INTO admins (id, username, password_hash, must_change_password)
         VALUES ($1, $2, $3, $4)",
    )
    .bind(Uuid::now_v7())
    .bind(username)
    .bind(password::hash(pass).await?)
    .bind(pass == DEFAULT_PASSWORD)
    .execute(db)
    .await?;
    Ok(())
}

/// Recovery from the command line: a new random password, closing every session.
pub async fn reset(db: &PgPool) -> Result<(String, String)> {
    let secret = ids::new_secret("pw");
    let hash = password::hash(&secret).await?;
    let (id, username): (Uuid, String) = sqlx::query_as(
        "UPDATE admins SET password_hash = $1, must_change_password = true, updated_at = now()
         WHERE id = (SELECT id FROM admins ORDER BY created_at LIMIT 1) RETURNING id, username",
    )
    .bind(hash)
    .fetch_optional(db)
    .await?
    .ok_or(Error::NotFound("administrator"))?;
    sqlx::query("DELETE FROM admin_sessions WHERE admin_id = $1").bind(id).execute(db).await?;
    Ok((username, secret))
}

pub async fn login(db: &PgPool, username: &str, pass: &str) -> Result<(Admin, String)> {
    let row: Option<(Uuid, String)> =
        sqlx::query_as("SELECT id, password_hash FROM admins WHERE lower(username) = lower($1)")
            .bind(username.trim())
            .fetch_optional(db)
            .await?;
    let (id, hash) = row.unzip();
    if !password::verify(pass, hash).await? {
        return Err(Error::unauthorized("invalid_credentials", "wrong username or password"));
    }
    let token = ids::new_secret("cs");
    sqlx::query("DELETE FROM admin_sessions WHERE expires_at < now()").execute(db).await?;
    sqlx::query(
        "INSERT INTO admin_sessions (token_hash, admin_id, expires_at)
         VALUES ($1, $2, now() + make_interval(days => $3))",
    )
    .bind(ids::hash_secret(&token))
    .bind(id)
    .bind(SESSION_DAYS)
    .execute(db)
    .await?;
    let admin = by_session(db, &token).await?;
    Ok((admin, token))
}

pub async fn by_session(db: &PgPool, token: &str) -> Result<Admin> {
    sqlx::query_as(
        "SELECT a.id, a.username, a.must_change_password
         FROM admin_sessions s JOIN admins a ON a.id = s.admin_id
         WHERE s.token_hash = $1 AND s.expires_at > now()",
    )
    .bind(ids::hash_secret(token))
    .fetch_optional(db)
    .await?
    .ok_or(Error::unauthorized("not_signed_in", "sign in to continue"))
}

pub async fn logout(db: &PgPool, token: &str) -> Result<()> {
    sqlx::query("DELETE FROM admin_sessions WHERE token_hash = $1")
        .bind(ids::hash_secret(token))
        .execute(db)
        .await?;
    Ok(())
}

pub async fn confirm_password(db: &PgPool, id: Uuid, pass: &str) -> Result<()> {
    let hash = sqlx::query_scalar("SELECT password_hash FROM admins WHERE id = $1")
        .bind(id)
        .fetch_optional(db)
        .await?;
    if password::verify(pass, hash).await? {
        Ok(())
    } else {
        Err(Error::forbidden("wrong_password", "the current password is not correct"))
    }
}

/// Changes username and, optionally, password. A new password closes the other sessions.
pub async fn update(
    db: &PgPool,
    admin: &Admin,
    session: &str,
    username: &str,
    new_password: Option<&str>,
) -> Result<Admin> {
    let username = clean_username(username)?;
    if admin.must_change_password && new_password.is_none() {
        return Err(Error::invalid("default_password", "choose a new password"));
    }
    let hash = match new_password {
        Some(p) => {
            check_not_default(p)?;
            Some(password::hash(p).await?)
        }
        None => None,
    };
    let mut tx = db.begin().await?;
    if hash.is_some() {
        sqlx::query("DELETE FROM admin_sessions WHERE admin_id = $1 AND token_hash <> $2")
            .bind(admin.id)
            .bind(ids::hash_secret(session))
            .execute(&mut *tx)
            .await?;
    }
    let admin = sqlx::query_as(
        "UPDATE admins SET username = $2, password_hash = coalesce($3, password_hash),
            must_change_password = must_change_password AND $3 IS NULL, updated_at = now()
         WHERE id = $1 RETURNING id, username, must_change_password",
    )
    .bind(admin.id)
    .bind(username)
    .bind(hash)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(admin)
}
