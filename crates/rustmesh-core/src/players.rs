use crate::{Error, ProjectId, Result, ids, methods, password, tokens::Signer};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

const SESSION_DAYS: i32 = 30;

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Player {
    pub id: Uuid,
    /// Absent for players who never set an email and password.
    pub email: Option<String>,
    pub username: Option<String>,
    pub display_name: Option<String>,
    pub avatar_url: Option<String>,
    pub language: Option<String>,
    pub disabled: bool,
    pub created_at: DateTime<Utc>,
    pub last_login_at: Option<DateTime<Utc>>,
    /// Ways this player can sign in, oldest first.
    #[sqlx(json)]
    pub methods: Vec<LinkedMethod>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LinkedMethod {
    pub method: String,
    /// For people to recognise the account, e.g. the Google address.
    pub label: Option<String>,
    pub linked_at: DateTime<Utc>,
}

/// What other players may see.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct PublicPlayer {
    pub id: Uuid,
    pub username: Option<String>,
    pub display_name: Option<String>,
    pub avatar_url: Option<String>,
}

/// An account proven outside our own email and password.
#[derive(Debug, Clone)]
pub struct External {
    pub method: &'static str,
    pub subject: String,
    pub label: Option<String>,
}

impl External {
    /// The device id works as a password, so only its digest is stored.
    pub fn guest(device_id: &str) -> Result<Self> {
        if !(16..=128).contains(&device_id.len()) {
            return Err(Error::invalid(
                "invalid_device_id",
                "the device id must be a random text of 16 to 128 characters",
            ));
        }
        let subject = ids::hash_secret(device_id).iter().map(|b| format!("{b:02x}")).collect();
        Ok(Self { method: methods::GUEST, subject, label: None })
    }
}

#[derive(Debug, Serialize)]
pub struct Session {
    pub player: Player,
    pub access_token: String,
    pub refresh_token: String,
    /// Seconds until the access token expires.
    pub expires_in: i64,
    /// True when this call created the account.
    pub created: bool,
}

const COLUMNS: &str = "p.id, p.email, p.username, p.display_name, p.avatar_url, p.language,
    p.disabled, p.created_at, p.last_login_at,
    (SELECT coalesce(jsonb_agg(jsonb_build_object('method', i.method, 'label', i.label,
        'linked_at', i.created_at) ORDER BY i.created_at), '[]')
     FROM player_identities i WHERE i.project_id = p.project_id AND i.player_id = p.id) AS methods";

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
        Some("player_identities_pkey") => Error::Conflict {
            code: "identity_taken",
            message: "that account is already linked to another player",
        },
        Some("player_identities_one_per_method") => Error::Conflict {
            code: "method_linked",
            message: "this player already has that way of signing in",
        },
        _ => e.into(),
    }
}

async fn add_identity(
    tx: &mut Transaction<'_, Postgres>,
    project: &ProjectId,
    player: Uuid,
    ext: &External,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO player_identities (project_id, method, subject, player_id, label)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(project)
    .bind(ext.method)
    .bind(&ext.subject)
    .bind(player)
    .bind(&ext.label)
    .execute(&mut **tx)
    .await
    .map_err(unique_error)?;
    Ok(())
}

fn email_identity(player: Uuid) -> External {
    External { method: methods::EMAIL, subject: player.to_string(), label: None }
}

/// Creates an account with email and password.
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
    let id = Uuid::now_v7();
    let mut tx = db.begin().await?;
    sqlx::query(
        "INSERT INTO players (project_id, id, email, username, password_hash)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(project)
    .bind(id)
    .bind(email)
    .bind(username)
    .bind(hash)
    .execute(&mut *tx)
    .await
    .map_err(unique_error)?;
    add_identity(&mut tx, project, id, &email_identity(id)).await?;
    tx.commit().await?;
    get(db, project, id).await
}

pub async fn identity_exists(db: &PgPool, project: &ProjectId, ext: &External) -> Result<bool> {
    Ok(sqlx::query(
        "SELECT 1 FROM player_identities WHERE project_id = $1 AND method = $2 AND subject = $3",
    )
    .bind(project)
    .bind(ext.method)
    .bind(&ext.subject)
    .fetch_optional(db)
    .await?
    .is_some())
}

/// Signs in with an outside account, creating the player the first time. An account with
/// the same email is never merged: anyone could claim someone else's address that way.
pub async fn sign_in_external(
    db: &PgPool,
    signer: &Signer,
    project: &ProjectId,
    ext: &External,
    may_create: bool,
) -> Result<Session> {
    const DISABLED: Error = Error::forbidden("account_disabled", "this account is disabled");
    // Two first sign-ins at once: the loser finds the winner's player on its second try.
    for attempt in 0..2 {
        let found: Option<(Uuid, bool)> = sqlx::query_as(
            "SELECT p.id, p.disabled FROM player_identities i
             JOIN players p ON p.project_id = i.project_id AND p.id = i.player_id
             WHERE i.project_id = $1 AND i.method = $2 AND i.subject = $3",
        )
        .bind(project)
        .bind(ext.method)
        .bind(&ext.subject)
        .fetch_optional(db)
        .await?;
        if let Some((id, disabled)) = found {
            if disabled {
                return Err(DISABLED);
            }
            return open_session(db, signer, project, id, false).await;
        }
        if !may_create {
            return Err(Error::forbidden("registration_closed", "registration is closed"));
        }
        let id = Uuid::now_v7();
        let mut tx = db.begin().await?;
        sqlx::query("INSERT INTO players (project_id, id) VALUES ($1, $2)")
            .bind(project)
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(unique_error)?;
        match add_identity(&mut tx, project, id, ext).await {
            Err(Error::Conflict { .. }) if attempt == 0 => continue,
            other => other?,
        }
        tx.commit().await?;
        return open_session(db, signer, project, id, true).await;
    }
    Err(Error::internal("identity kept changing during sign-in"))
}

pub async fn link(
    db: &PgPool,
    project: &ProjectId,
    player: Uuid,
    ext: &External,
) -> Result<Player> {
    let mut tx = db.begin().await?;
    add_identity(&mut tx, project, player, ext).await?;
    tx.commit().await?;
    get(db, project, player).await
}

/// Gives a guest or Google player an email and password too.
pub async fn link_email(
    db: &PgPool,
    project: &ProjectId,
    player: Uuid,
    email: &str,
    pass: &str,
) -> Result<Player> {
    let email = clean_email(email)?;
    let hash = password::hash(pass).await?;
    let mut tx = db.begin().await?;
    // First, so that an account that already has one is refused before being changed.
    add_identity(&mut tx, project, player, &email_identity(player)).await.map_err(|e| match e {
        Error::Conflict { .. } => Error::Conflict {
            code: "method_linked",
            message: "this player already has that way of signing in",
        },
        other => other,
    })?;
    sqlx::query(
        "UPDATE players SET email = $3, password_hash = $4 WHERE project_id = $1 AND id = $2",
    )
    .bind(project)
    .bind(player)
    .bind(email)
    .bind(hash)
    .execute(&mut *tx)
    .await
    .map_err(unique_error)?;
    tx.commit().await?;
    get(db, project, player).await
}

/// Removes a way of signing in, never the last one, and closes the other sessions.
pub async fn unlink(
    db: &PgPool,
    project: &ProjectId,
    player: Uuid,
    session: Uuid,
    method: &str,
) -> Result<Player> {
    let mut tx = db.begin().await?;
    // The lock stops two calls from removing the last two methods at once.
    sqlx::query("SELECT 1 FROM players WHERE project_id = $1 AND id = $2 FOR UPDATE")
        .bind(project)
        .bind(player)
        .execute(&mut *tx)
        .await?;
    let linked: Vec<String> = sqlx::query_scalar(
        "SELECT method FROM player_identities WHERE project_id = $1 AND player_id = $2",
    )
    .bind(project)
    .bind(player)
    .fetch_all(&mut *tx)
    .await?;
    if !linked.iter().any(|m| m == method) {
        return Err(Error::NotFound("login method"));
    }
    if linked.len() == 1 {
        return Err(Error::Conflict {
            code: "last_method",
            message: "a player needs at least one way to sign in",
        });
    }
    sqlx::query(
        "DELETE FROM player_identities WHERE project_id = $1 AND player_id = $2 AND method = $3",
    )
    .bind(project)
    .bind(player)
    .bind(method)
    .execute(&mut *tx)
    .await?;
    if method == methods::EMAIL {
        sqlx::query(
            "UPDATE players SET email = NULL, password_hash = NULL WHERE project_id = $1 AND id = $2",
        )
        .bind(project)
        .bind(player)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query(
        "DELETE FROM player_sessions WHERE project_id = $1 AND player_id = $2 AND id <> $3",
    )
    .bind(project)
    .bind(player)
    .bind(session)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    get(db, project, player).await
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
    let row: Option<(Uuid, Option<String>, bool)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT id, password_hash, disabled FROM players
         WHERE project_id = $1 AND lower({column}) = $2"
    )))
    .bind(project)
    .bind(login)
    .fetch_optional(db)
    .await?;
    let (id, hash, disabled) = match row {
        Some((id, hash, disabled)) => (id, hash, disabled),
        None => (Uuid::nil(), None, false),
    };
    if !password::verify(pass, hash).await? {
        return Err(Error::unauthorized("invalid_credentials", "wrong login or password"));
    }
    // Said only to someone who knows the password.
    if disabled {
        return Err(Error::forbidden("account_disabled", "this account is disabled"));
    }
    open_session(db, signer, project, id, false).await
}

pub async fn open_session(
    db: &PgPool,
    signer: &Signer,
    project: &ProjectId,
    player: Uuid,
    created: bool,
) -> Result<Session> {
    let mut tx = db.begin().await?;
    let player: Player = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "UPDATE players p SET last_login_at = now()
         WHERE p.project_id = $1 AND p.id = $2 AND NOT p.disabled RETURNING {COLUMNS}"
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
    make_session(signer, project, player, sid, refresh_token, created)
}

fn make_session(
    signer: &Signer,
    project: &ProjectId,
    player: Player,
    sid: Uuid,
    refresh_token: String,
    created: bool,
) -> Result<Session> {
    Ok(Session {
        access_token: signer.issue(project, player.id, sid)?,
        refresh_token,
        expires_in: crate::tokens::ACCESS_TTL_SECS,
        player,
        created,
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
    let player: Player = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS}
         FROM player_sessions s JOIN players p ON p.project_id = s.project_id AND p.id = s.player_id
         WHERE s.project_id = $1 AND s.id = $2 AND s.expires_at > now() AND NOT p.disabled"
    )))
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
    make_session(signer, project, player, sid, refresh_token, false)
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
    let player = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS}
         FROM player_sessions s JOIN players p ON p.project_id = s.project_id AND p.id = s.player_id
         WHERE s.project_id = $1 AND s.id = $2 AND s.player_id = $3
           AND s.expires_at > now() AND NOT p.disabled"
    )))
    .bind(project)
    .bind(claims.sid)
    .bind(claims.sub)
    .fetch_optional(db)
    .await?
    .ok_or(Error::unauthorized("invalid_token", "the session is invalid or expired"))?;
    Ok((player, claims.sid))
}

pub async fn session_open(db: &PgPool, project: &ProjectId, session: Uuid) -> Result<bool> {
    Ok(sqlx::query("SELECT 1 FROM player_sessions WHERE project_id = $1 AND id = $2")
        .bind(project)
        .bind(session)
        .fetch_optional(db)
        .await?
        .is_some())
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
    let stored: Option<Option<String>> =
        sqlx::query_scalar("SELECT password_hash FROM players WHERE project_id = $1 AND id = $2")
            .bind(project)
            .bind(player)
            .fetch_optional(db)
            .await?;
    if !password::verify(current, stored.flatten()).await? {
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
        sqlx::query("UPDATE players SET password_hash = $3 WHERE project_id = $1 AND id = $2 AND email IS NOT NULL")
            .bind(project)
            .bind(player)
            .bind(hash)
            .execute(&mut *tx)
            .await?;
    if done.rows_affected() == 0 {
        get(db, project, player).await?;
        return Err(Error::Conflict {
            code: "no_password",
            message: "this player does not sign in with email and password",
        });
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
        "SELECT {COLUMNS} FROM players p WHERE p.project_id = $1 AND p.id = $2"
    )))
    .bind(project)
    .bind(id)
    .fetch_optional(db)
    .await?
    .ok_or(Error::NotFound("player"))
}

pub async fn get_public(db: &PgPool, project: &ProjectId, id: Uuid) -> Result<PublicPlayer> {
    sqlx::query_as(
        "SELECT id, username, display_name, avatar_url FROM players
         WHERE project_id = $1 AND id = $2",
    )
    .bind(project)
    .bind(id)
    .fetch_optional(db)
    .await?
    .ok_or(Error::NotFound("player"))
}

/// Fields left out stay as they are; an empty text clears the field.
#[derive(Debug, Default, Deserialize)]
pub struct Profile {
    pub username: Option<String>,
    pub display_name: Option<String>,
    pub avatar_url: Option<String>,
    pub language: Option<String>,
}

pub async fn update_profile(
    db: &PgPool,
    project: &ProjectId,
    id: Uuid,
    profile: &Profile,
) -> Result<Player> {
    let bad = |message: &str| Err(Error::invalid("invalid_profile", message));
    let trim = |v: &Option<String>| v.as_deref().map(|v| v.trim().to_owned());
    let username = match trim(&profile.username) {
        Some(u) if !u.is_empty() => Some(clean_username(&u)?),
        other => other,
    };
    let display_name = trim(&profile.display_name);
    if display_name.as_ref().is_some_and(|n| n.chars().count() > 50 || n.contains(char::is_control))
    {
        return bad("the display name has up to 50 characters");
    }
    let avatar = trim(&profile.avatar_url);
    if avatar.as_ref().is_some_and(|a| {
        !a.is_empty()
            && (a.len() > 500 || !a.starts_with("https://") || a.contains(char::is_whitespace))
    }) {
        return bad("the avatar must be an https:// address of up to 500 characters");
    }
    let language = trim(&profile.language);
    if language
        .as_ref()
        .is_some_and(|l| l.len() > 35 || !l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
    {
        return bad("the language must be a tag such as en or es-MX");
    }
    let set = |n: u8, column: &str| {
        format!("{column} = CASE WHEN ${n}::text IS NULL THEN {column} ELSE nullif(${n}, '') END")
    };
    let sql = format!(
        "UPDATE players SET {}, {}, {}, {} WHERE project_id = $1 AND id = $2",
        set(3, "username"),
        set(4, "display_name"),
        set(5, "avatar_url"),
        set(6, "language")
    );
    sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(project)
        .bind(id)
        .bind(username)
        .bind(display_name)
        .bind(avatar)
        .bind(language)
        .execute(db)
        .await
        .map_err(unique_error)?;
    get(db, project, id).await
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
    method: Option<&str>,
    before: Option<Uuid>,
    limit: i64,
) -> Result<Page> {
    let limit = limit.clamp(1, 100);
    let pattern = search.map(str::trim).filter(|s| !s.is_empty()).map(|s| {
        let s = s.to_lowercase().replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
        format!("%{s}%")
    });
    let mut players: Vec<Player> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM players p
         WHERE p.project_id = $1 AND ($2::uuid IS NULL OR p.id < $2)
           AND ($3::text IS NULL OR lower(p.email) LIKE $3 OR lower(p.username) LIKE $3
                OR lower(p.display_name) LIKE $3 OR p.id::text LIKE $3
                OR EXISTS (SELECT 1 FROM player_identities i WHERE i.project_id = p.project_id
                           AND i.player_id = p.id AND lower(i.label) LIKE $3))
           AND ($5::text IS NULL OR EXISTS (SELECT 1 FROM player_identities i
                WHERE i.project_id = p.project_id AND i.player_id = p.id AND i.method = $5))
         ORDER BY p.id DESC LIMIT $4"
    )))
    .bind(project)
    .bind(before)
    .bind(pattern)
    .bind(limit + 1)
    .bind(method)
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
