use crate::{Error, ProjectId, Result, ids, password, tokens::Signer};
use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

const SESSION_DAYS: i32 = 30;

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Player {
    pub id: Uuid,
    pub email: String,
    pub username: Option<String>,
    pub disabled: bool,
    pub created_at: DateTime<Utc>,
    pub last_login_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Serialize)]
pub struct Session {
    pub player: Player,
    pub access_token: String,
    pub refresh_token: String,
    /// Seconds until the access token expires.
    pub expires_in: i64,
}

const COLUMNS: &str = "id, email, username, disabled, created_at, last_login_at";

fn clean_email(email: &str) -> Result<String> {
    let e = email.trim().to_lowercase();
    let ok = e.len() <= 254
        && !e.contains(|c: char| c.is_whitespace() || c.is_control())
        && e.split_once('@').is_some_and(|(user, host)| {
            !user.is_empty()
                && !host.contains('@')
                && host.contains('.')
                && host.split('.').all(|part| !part.is_empty())
        });
    if ok { Ok(e) } else { Err(Error::invalid("invalid_email", "the email is not valid")) }
}

/// No `@` allowed, so a username can never be mistaken for someone's email at login.
fn clean_username(name: &str) -> Result<String> {
    let n = name.trim();
    let ok = (3..=32).contains(&n.len())
        && n.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'));
    if ok {
        Ok(n.to_owned())
    } else {
        Err(Error::invalid(
            "invalid_username",
            "username must be 3 to 32 letters, digits, dots, dashes or underscores",
        ))
    }
}

fn unique_error(e: sqlx::Error) -> Error {
    match e.as_database_error().and_then(|d| d.constraint()) {
        Some("players_email_key") => {
            Error::Conflict { code: "email_taken", message: "that email already has an account" }
        }
        Some("players_username_key") => {
            Error::Conflict { code: "username_taken", message: "that username is taken" }
        }
        // The project was deleted meanwhile.
        Some("players_project_id_fkey") => Error::NotFound("project"),
        _ => e.into(),
    }
}

pub async fn create(
    db: &PgPool,
    project: &ProjectId,
    email: &str,
    pass: &str,
    username: Option<&str>,
) -> Result<Player> {
    let email = clean_email(email)?;
    let username = username.filter(|u| !u.trim().is_empty()).map(clean_username).transpose()?;
    let hash = password::hash(pass).await?;
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "INSERT INTO players (project_id, id, email, username, password_hash)
         VALUES ($1, $2, $3, $4, $5) RETURNING {COLUMNS}"
    )))
    .bind(project)
    .bind(Uuid::now_v7())
    .bind(email)
    .bind(username)
    .bind(hash)
    .fetch_one(db)
    .await
    .map_err(unique_error)
}

/// `login` is an email or a username.
pub async fn login(
    db: &PgPool,
    signer: &Signer,
    project: &ProjectId,
    login: &str,
    pass: &str,
) -> Result<Session> {
    let login = login.trim().to_lowercase();
    let column = if login.contains('@') { "email" } else { "username" };
    let row: Option<(Uuid, String, bool)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT id, password_hash, disabled FROM players
         WHERE project_id = $1 AND lower({column}) = $2"
    )))
    .bind(project)
    .bind(login)
    .fetch_optional(db)
    .await?;
    let (id, hash, disabled) = match row {
        Some((id, hash, disabled)) => (id, Some(hash), disabled),
        None => (Uuid::nil(), None, false),
    };
    if !password::verify(pass, hash).await? {
        return Err(Error::unauthorized("invalid_credentials", "wrong login or password"));
    }
    // Said only to someone who knows the password.
    if disabled {
        return Err(Error::forbidden("account_disabled", "this account is disabled"));
    }
    open_session(db, signer, project, id).await
}

pub async fn open_session(
    db: &PgPool,
    signer: &Signer,
    project: &ProjectId,
    player: Uuid,
) -> Result<Session> {
    let mut tx = db.begin().await?;
    let player: Player = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "UPDATE players SET last_login_at = now()
         WHERE project_id = $1 AND id = $2 AND NOT disabled RETURNING {COLUMNS}"
    )))
    .bind(project)
    .bind(player)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Error::NotFound("player"))?;
    sqlx::query(
        "DELETE FROM player_sessions WHERE project_id = $1 AND player_id = $2 AND expires_at < now()",
    )
    .bind(project)
    .bind(player.id)
    .execute(&mut *tx)
    .await?;
    let sid = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO player_sessions (project_id, id, player_id, expires_at)
         VALUES ($1, $2, $3, now() + make_interval(days => $4))",
    )
    .bind(project)
    .bind(sid)
    .bind(player.id)
    .bind(SESSION_DAYS)
    .execute(&mut *tx)
    .await?;
    let refresh_token = add_refresh(&mut tx, project, sid).await?;
    tx.commit().await?;
    make_session(signer, project, player, sid, refresh_token)
}

fn make_session(
    signer: &Signer,
    project: &ProjectId,
    player: Player,
    sid: Uuid,
    refresh_token: String,
) -> Result<Session> {
    Ok(Session {
        access_token: signer.issue(project, player.id, sid)?,
        refresh_token,
        expires_in: crate::tokens::ACCESS_TTL_SECS,
        player,
    })
}

async fn add_refresh(
    tx: &mut Transaction<'_, Postgres>,
    project: &ProjectId,
    sid: Uuid,
) -> Result<String> {
    let token = ids::new_secret("rt");
    sqlx::query(
        "INSERT INTO refresh_tokens (project_id, token_hash, session_id) VALUES ($1, $2, $3)",
    )
    .bind(project)
    .bind(ids::hash_secret(&token))
    .bind(sid)
    .execute(&mut **tx)
    .await?;
    Ok(token)
}

/// Swaps a refresh token for a new pair. Replaying a used token means someone else
/// holds a copy, so the whole session is closed.
pub async fn refresh(
    db: &PgPool,
    signer: &Signer,
    project: &ProjectId,
    token: &str,
) -> Result<Session> {
    const INVALID: Error =
        Error::unauthorized("invalid_token", "the session is invalid or expired");
    let hash = ids::hash_secret(token);
    let mut tx = db.begin().await?;
    let (sid, used): (Uuid, Option<DateTime<Utc>>) = sqlx::query_as(
        "SELECT session_id, used_at FROM refresh_tokens
         WHERE project_id = $1 AND token_hash = $2 FOR UPDATE",
    )
    .bind(project)
    .bind(&hash)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(INVALID)?;
    if used.is_some() {
        sqlx::query("DELETE FROM player_sessions WHERE project_id = $1 AND id = $2")
            .bind(project)
            .bind(sid)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        tracing::warn!(%project, session = %sid, "refresh token replayed, session closed");
        return Err(Error::unauthorized("token_reused", "the session was closed for safety"));
    }
    sqlx::query(
        "UPDATE refresh_tokens SET used_at = now() WHERE project_id = $1 AND token_hash = $2",
    )
    .bind(project)
    .bind(&hash)
    .execute(&mut *tx)
    .await?;
    let player: Player = sqlx::query_as(
        "SELECT p.id, p.email, p.username, p.disabled, p.created_at, p.last_login_at
         FROM player_sessions s JOIN players p ON p.project_id = s.project_id AND p.id = s.player_id
         WHERE s.project_id = $1 AND s.id = $2 AND s.expires_at > now() AND NOT p.disabled",
    )
    .bind(project)
    .bind(sid)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(INVALID)?;
    sqlx::query(
        "UPDATE player_sessions SET expires_at = now() + make_interval(days => $3)
         WHERE project_id = $1 AND id = $2",
    )
    .bind(project)
    .bind(sid)
    .bind(SESSION_DAYS)
    .execute(&mut *tx)
    .await?;
    let refresh_token = add_refresh(&mut tx, project, sid).await?;
    tx.commit().await?;
    make_session(signer, project, player, sid, refresh_token)
}

/// Verifies an access token and that its session is still open, so logging out or
/// disabling an account takes effect at once.
pub async fn authenticate(
    db: &PgPool,
    signer: &Signer,
    project: &ProjectId,
    token: &str,
) -> Result<(Player, Uuid)> {
    let claims = signer.verify(project, token)?;
    let player = sqlx::query_as(
        "SELECT p.id, p.email, p.username, p.disabled, p.created_at, p.last_login_at
         FROM player_sessions s JOIN players p ON p.project_id = s.project_id AND p.id = s.player_id
         WHERE s.project_id = $1 AND s.id = $2 AND s.player_id = $3
           AND s.expires_at > now() AND NOT p.disabled",
    )
    .bind(project)
    .bind(claims.sid)
    .bind(claims.sub)
    .fetch_optional(db)
    .await?
    .ok_or(Error::unauthorized("invalid_token", "the session is invalid or expired"))?;
    Ok((player, claims.sid))
}

/// Closes one session, or all of the player's when `session` is `None`.
pub async fn logout(
    db: &PgPool,
    project: &ProjectId,
    player: Uuid,
    session: Option<Uuid>,
) -> Result<()> {
    sqlx::query(
        "DELETE FROM player_sessions
         WHERE project_id = $1 AND player_id = $2 AND ($3::uuid IS NULL OR id = $3)",
    )
    .bind(project)
    .bind(player)
    .bind(session)
    .execute(db)
    .await?;
    Ok(())
}

/// The player's own password change. Other devices are signed out.
pub async fn change_password(
    db: &PgPool,
    project: &ProjectId,
    player: Uuid,
    session: Uuid,
    current: &str,
    new: &str,
) -> Result<()> {
    let stored =
        sqlx::query_scalar("SELECT password_hash FROM players WHERE project_id = $1 AND id = $2")
            .bind(project)
            .bind(player)
            .fetch_optional(db)
            .await?;
    if !password::verify(current, stored).await? {
        return Err(Error::forbidden("wrong_password", "the current password is not correct"));
    }
    set_password(db, project, player, new, Some(session)).await
}

/// Sets a password and closes every session except `keep`.
pub async fn set_password(
    db: &PgPool,
    project: &ProjectId,
    player: Uuid,
    new: &str,
    keep: Option<Uuid>,
) -> Result<()> {
    let hash = password::hash(new).await?;
    let mut tx = db.begin().await?;
    let done =
        sqlx::query("UPDATE players SET password_hash = $3 WHERE project_id = $1 AND id = $2")
            .bind(project)
            .bind(player)
            .bind(hash)
            .execute(&mut *tx)
            .await?;
    if done.rows_affected() == 0 {
        return Err(Error::NotFound("player"));
    }
    sqlx::query(
        "DELETE FROM player_sessions
         WHERE project_id = $1 AND player_id = $2 AND id IS DISTINCT FROM $3",
    )
    .bind(project)
    .bind(player)
    .bind(keep)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

pub async fn get(db: &PgPool, project: &ProjectId, id: Uuid) -> Result<Player> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM players WHERE project_id = $1 AND id = $2"
    )))
    .bind(project)
    .bind(id)
    .fetch_optional(db)
    .await?
    .ok_or(Error::NotFound("player"))
}

#[derive(Debug, Serialize)]
pub struct Page {
    pub players: Vec<Player>,
    /// Pass as `before` to get the next page. Absent on the last one.
    pub next: Option<Uuid>,
}

/// Newest first; ids are time-ordered, so they double as the cursor.
pub async fn list(
    db: &PgPool,
    project: &ProjectId,
    search: Option<&str>,
    before: Option<Uuid>,
    limit: i64,
) -> Result<Page> {
    let limit = limit.clamp(1, 100);
    let pattern = search.map(str::trim).filter(|s| !s.is_empty()).map(|s| {
        let s = s.to_lowercase().replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
        format!("%{s}%")
    });
    let mut players: Vec<Player> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM players
         WHERE project_id = $1 AND ($2::uuid IS NULL OR id < $2)
           AND ($3::text IS NULL OR lower(email) LIKE $3 OR lower(username) LIKE $3 OR id::text LIKE $3)
         ORDER BY id DESC LIMIT $4"
    )))
    .bind(project)
    .bind(before)
    .bind(pattern)
    .bind(limit + 1)
    .fetch_all(db)
    .await?;
    let more = players.len() as i64 > limit;
    players.truncate(limit as usize);
    let next = if more { players.last().map(|p| p.id) } else { None };
    Ok(Page { players, next })
}

/// Disabling also signs the player out everywhere.
pub async fn set_disabled(
    db: &PgPool,
    project: &ProjectId,
    id: Uuid,
    disabled: bool,
) -> Result<Player> {
    let done = sqlx::query("UPDATE players SET disabled = $3 WHERE project_id = $1 AND id = $2")
        .bind(project)
        .bind(id)
        .bind(disabled)
        .execute(db)
        .await?;
    if done.rows_affected() == 0 {
        return Err(Error::NotFound("player"));
    }
    if disabled {
        logout(db, project, id, None).await?;
    }
    get(db, project, id).await
}

pub async fn delete(db: &PgPool, project: &ProjectId, id: Uuid) -> Result<()> {
    let done = sqlx::query("DELETE FROM players WHERE project_id = $1 AND id = $2")
        .bind(project)
        .bind(id)
        .execute(db)
        .await?;
    if done.rows_affected() == 0 { Err(Error::NotFound("player")) } else { Ok(()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emails_and_usernames_are_checked() {
        assert_eq!(clean_email(" Ana@Example.COM ").unwrap(), "ana@example.com");
        for bad in ["", "ana", "ana@", "@x.com", "a@b", "a b@x.com", "a@b@c.com", "a@x..com"] {
            assert!(clean_email(bad).is_err(), "{bad}");
        }
        assert_eq!(clean_username("Mizore_7").unwrap(), "Mizore_7");
        for bad in ["ab", "has space", "me@x.com", "ñandu"] {
            assert!(clean_username(bad).is_err(), "{bad}");
        }
    }
}
