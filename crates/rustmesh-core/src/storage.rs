//! JSON objects that belong to a player or to the project itself.
use crate::{Error, ProjectId, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{PgPool, Postgres, Transaction, types::Json};
use std::collections::HashSet;
use uuid::Uuid;

pub const MAX_VALUE_BYTES: usize = 256 * 1024;
pub const MAX_BATCH: usize = 100;
pub const MAX_OBJECTS_PER_PLAYER: i64 = 1000;
/// Players can never write in these collections, not even to create a key first and
/// have the game's backend trust it later.
pub const SERVER_PREFIX: &str = "server_";

/// Who is asking. `Server` is the private key, the console or a script.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Caller {
    Player(Uuid),
    Server,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// The project's own data.
    Project,
    Player(Uuid),
    /// Every player's data (never the project's).
    Everyone,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Access {
    Owner,
    Public,
    Server,
}

impl Access {
    fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Public => "public",
            Self::Server => "server",
        }
    }
}

#[derive(Debug, Serialize, Deserialize, sqlx::FromRow)]
pub struct Object {
    pub collection: String,
    pub key: String,
    #[sqlx(rename = "owner_id")]
    pub owner: Option<Uuid>,
    #[sqlx(json)]
    pub value: Value,
    pub read: String,
    pub write: String,
    pub version: i64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
pub enum Op {
    Set {
        collection: String,
        key: String,
        value: Value,
        owner: Option<Uuid>,
        read: Option<Access>,
        write: Option<Access>,
        /// Only write if this is still the version; `0` means it must not exist yet.
        if_version: Option<i64>,
    },
    Delete {
        collection: String,
        key: String,
        owner: Option<Uuid>,
        if_version: Option<i64>,
    },
}

impl Op {
    fn place(&self) -> (Option<Uuid>, &str, &str) {
        match self {
            Self::Set { collection, key, owner, .. }
            | Self::Delete { collection, key, owner, .. } => (*owner, collection, key),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Written {
    pub collection: String,
    pub key: String,
    /// `null` once deleted.
    pub version: Option<i64>,
}

fn check_name(name: &str) -> Result<()> {
    let ok = (1..=128).contains(&name.len())
        // "." and ".." cannot be written in an address.
        && !name.trim_matches('.').is_empty()
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-.:".contains(&b));
    if ok {
        Ok(())
    } else {
        Err(Error::invalid(
            "invalid_name",
            "collections and keys have 1 to 128 letters, digits or _ - . :",
        ))
    }
}

fn check_value(value: &Value) -> Result<()> {
    let text = value.to_string();
    if text.len() > MAX_VALUE_BYTES {
        return Err(Error::invalid("value_too_large", "a value can be up to 256 KB"));
    }
    // PostgreSQL cannot store this character inside JSON.
    if text.contains("\\u0000") {
        return Err(Error::invalid("invalid_value", "text cannot contain the null character"));
    }
    Ok(())
}

const READ_ONLY: Error = Error::forbidden("read_only", "only the server can change this object");
const CONFLICT: Error =
    Error::Conflict { code: "version_conflict", message: "the object changed since it was read" };

/// Applies every operation or none. Results come in the order of the request.
pub async fn apply(
    db: &PgPool,
    project: &ProjectId,
    caller: Caller,
    mut ops: Vec<Op>,
) -> Result<Vec<Written>> {
    if ops.is_empty() || ops.len() > MAX_BATCH {
        return Err(Error::invalid("invalid_batch", "send 1 to 100 operations"));
    }
    for op in &mut ops {
        prepare(op, caller)?;
    }
    if ops.iter().map(Op::place).collect::<HashSet<_>>().len() != ops.len() {
        return Err(Error::invalid("invalid_batch", "the same object appears twice"));
    }
    // Always locking rows in the same order keeps concurrent batches from deadlocking.
    let mut order: Vec<usize> = (0..ops.len()).collect();
    order.sort_by(|a, b| ops[*a].place().cmp(&ops[*b].place()));

    let mut tx = db.begin().await?;
    let mut written: Vec<Option<Written>> = vec![None; ops.len()];
    for i in order {
        let (_, collection, key) = ops[i].place();
        let (collection, key) = (collection.to_owned(), key.to_owned());
        let version = apply_one(&mut tx, project, caller, &ops[i]).await?;
        written[i] = Some(Written { collection, key, version });
    }
    if let Caller::Player(id) = caller {
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM objects WHERE project_id = $1 AND owner_id = $2",
        )
        .bind(project)
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
        if count > MAX_OBJECTS_PER_PLAYER && ops.iter().any(|o| matches!(o, Op::Set { .. })) {
            return Err(Error::forbidden("storage_full", "a player can have up to 1000 objects"));
        }
    }
    tx.commit().await?;
    Ok(written.into_iter().flatten().collect())
}

/// Checks one operation and fills in the owner and permissions the caller may use.
fn prepare(op: &mut Op, caller: Caller) -> Result<()> {
    let (_, collection, key) = op.place();
    check_name(collection)?;
    check_name(key)?;
    let reserved = collection.starts_with(SERVER_PREFIX);
    let (Op::Set { owner, .. } | Op::Delete { owner, .. }) = op;
    if let Caller::Player(id) = caller {
        if owner.is_some_and(|o| o != id) {
            return Err(Error::forbidden("not_owner", "players can only change their own data"));
        }
        if reserved {
            return Err(READ_ONLY);
        }
        *owner = Some(id);
    }
    let of_project = owner.is_none();
    let Op::Set { value, read, write, .. } = op else { return Ok(()) };
    check_value(value)?;
    match caller {
        Caller::Player(_) => {
            if write.is_some() || *read == Some(Access::Server) {
                return Err(Error::forbidden(
                    "not_allowed",
                    "only the server can set that permission",
                ));
            }
        }
        Caller::Server => {
            // Unless asked otherwise, what the server writes the player cannot alter, even
            // if the player created the object first.
            let write = *write.get_or_insert(Access::Server);
            let bad = write == Access::Public
                || (of_project && (write == Access::Owner || *read == Some(Access::Owner)))
                || (write == Access::Owner && (reserved || *read == Some(Access::Server)));
            if bad {
                return Err(Error::invalid(
                    "invalid_permission",
                    "that permission makes no sense here",
                ));
            }
        }
    }
    Ok(())
}

async fn apply_one(
    tx: &mut Transaction<'_, Postgres>,
    project: &ProjectId,
    caller: Caller,
    op: &Op,
) -> Result<Option<i64>> {
    let server = caller == Caller::Server;
    let (owner, collection, key) = op.place();
    let (version, expected) = match op {
        Op::Set { value, read, write, if_version, .. } => {
            let read = read.map(Access::as_str);
            let write = write.unwrap_or(Access::Owner).as_str();
            let version: Option<i64> = if let Some(expected @ 1..) = *if_version {
                sqlx::query_scalar(
                    "UPDATE objects SET value = $5, read = coalesce($6, CASE WHEN read = 'server'
                         AND $7 = 'owner' THEN 'owner' ELSE read END), write = $7,
                         version = nextval('object_version'), updated_at = now()
                     WHERE project_id = $1 AND owner_id IS NOT DISTINCT FROM $2
                       AND collection = $3 AND key = $4 AND version = $8 AND ($9 OR write = 'owner')
                     RETURNING version",
                )
                .bind(project)
                .bind(owner)
                .bind(collection)
                .bind(key)
                .bind(Json(value))
                .bind(read)
                .bind(write)
                .bind(expected)
                .bind(server)
                .fetch_optional(&mut **tx)
                .await?
            } else {
                // New project data stays hidden from games until it is made public.
                let default_read = if owner.is_none() { "server" } else { "owner" };
                sqlx::query_scalar(
                    "INSERT INTO objects (project_id, owner_id, collection, key, value, read, write)
                     VALUES ($1, $2, $3, $4, $5, coalesce($6, $8), $7)
                     ON CONFLICT ON CONSTRAINT objects_key DO UPDATE SET value = $5,
                         read = coalesce($6, CASE WHEN objects.read = 'server' AND $7 = 'owner'
                             THEN 'owner' ELSE objects.read END), write = $7,
                         version = nextval('object_version'), updated_at = now()
                     WHERE $9 AND ($10 OR objects.write = 'owner')
                     RETURNING version",
                )
                .bind(project)
                .bind(owner)
                .bind(collection)
                .bind(key)
                .bind(Json(value))
                .bind(read)
                .bind(write)
                .bind(default_read)
                .bind(if_version.is_none())
                .bind(server)
                .fetch_optional(&mut **tx)
                .await
                .map_err(|e| match e.as_database_error() {
                    Some(d) if d.is_foreign_key_violation() => Error::NotFound("player"),
                    _ => e.into(),
                })?
            };
            (version, *if_version)
        }
        Op::Delete { if_version, .. } => {
            let gone: Option<i64> = sqlx::query_scalar(
                "DELETE FROM objects
                 WHERE project_id = $1 AND owner_id IS NOT DISTINCT FROM $2 AND collection = $3
                   AND key = $4 AND ($5::bigint IS NULL OR version = $5) AND ($6 OR write = 'owner')
                 RETURNING version",
            )
            .bind(project)
            .bind(owner)
            .bind(collection)
            .bind(key)
            .bind(if_version)
            .bind(server)
            .fetch_optional(&mut **tx)
            .await?;
            if gone.is_some() {
                return Ok(None);
            }
            (None, *if_version)
        }
    };
    if version.is_some() {
        return Ok(version);
    }
    // Nothing matched: find out why.
    let locked: Option<bool> = sqlx::query_scalar(
        "SELECT write = 'server' FROM objects
         WHERE project_id = $1 AND owner_id IS NOT DISTINCT FROM $2 AND collection = $3 AND key = $4",
    )
    .bind(project)
    .bind(owner)
    .bind(collection)
    .bind(key)
    .fetch_optional(&mut **tx)
    .await?;
    match locked {
        Some(true) if !server => Err(READ_ONLY),
        // Deleting what is already gone is fine unless a version was expected.
        None if matches!(op, Op::Delete { .. }) && expected.is_none() => Ok(None),
        _ => Err(CONFLICT),
    }
}

/// Rows the caller may see. `$1` project, `$2` the asking player or NULL for the server.
const VISIBLE: &str = "SELECT collection, key, owner_id, value, read, write, version, created_at,
    updated_at FROM objects WHERE project_id = $1
    AND ($2::uuid IS NULL OR read = 'public' OR (read = 'owner' AND owner_id = $2))";

fn viewer(caller: Caller) -> Option<Uuid> {
    match caller {
        Caller::Player(id) => Some(id),
        Caller::Server => None,
    }
}

pub async fn get(
    db: &PgPool,
    project: &ProjectId,
    caller: Caller,
    owner: Option<Uuid>,
    collection: &str,
    key: &str,
) -> Result<Object> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{VISIBLE} AND owner_id IS NOT DISTINCT FROM $3 AND collection = $4 AND key = $5"
    )))
    .bind(project)
    .bind(viewer(caller))
    .bind(owner)
    .bind(collection)
    .bind(key)
    .fetch_optional(db)
    .await?
    .ok_or(Error::NotFound("object"))
}

#[derive(Debug, Default)]
pub struct Filter<'a> {
    pub collection: Option<&'a str>,
    pub key: Option<&'a str>,
    /// Keep objects whose value contains all of this JSON.
    pub contains: Option<&'a Value>,
    pub before: Option<i64>,
    pub limit: i64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Page {
    pub objects: Vec<Object>,
    /// Pass as `before` to get the next page.
    pub next: Option<i64>,
}

/// A list as scripts ask for it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ListFilter {
    /// A player's id, `*` for every player, or nothing for the project.
    pub owner: Option<String>,
    pub collection: Option<String>,
    pub contains: Option<Value>,
    pub before: Option<i64>,
    pub limit: Option<i64>,
}

pub async fn list_for_server(db: &PgPool, project: &ProjectId, f: &ListFilter) -> Result<Page> {
    let wrong = |_| Error::invalid("invalid_request", "owner must be a player id or *");
    let scope = match f.owner.as_deref() {
        None => Scope::Project,
        Some("*") => Scope::Everyone,
        Some(id) => Scope::Player(id.parse().map_err(wrong)?),
    };
    let filter = Filter {
        collection: f.collection.as_deref(),
        key: None,
        contains: f.contains.as_ref(),
        before: f.before,
        limit: f.limit.unwrap_or(50),
    };
    list(db, project, Caller::Server, scope, filter).await
}

/// Most recently changed first.
pub async fn list(
    db: &PgPool,
    project: &ProjectId,
    caller: Caller,
    scope: Scope,
    f: Filter<'_>,
) -> Result<Page> {
    if let Some(v) = f.contains {
        check_value(v)?;
    }
    let limit = f.limit.clamp(1, 100);
    let (owner, scope) = match scope {
        Scope::Project => (None, "owner_id IS NULL AND $3::uuid IS NULL"),
        Scope::Player(id) => (Some(id), "owner_id = $3"),
        Scope::Everyone => (None, "owner_id IS NOT NULL AND $3::uuid IS NULL"),
    };
    let mut objects: Vec<Object> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{VISIBLE} AND {scope} AND ($4::text IS NULL OR collection = $4)
         AND ($5::text IS NULL OR key = $5) AND ($6::jsonb IS NULL OR value @> $6)
         AND ($7::bigint IS NULL OR version < $7) ORDER BY version DESC LIMIT $8"
    )))
    .bind(project)
    .bind(viewer(caller))
    .bind(owner)
    .bind(f.collection)
    .bind(f.key)
    .bind(f.contains.map(Json))
    .bind(f.before)
    .bind(limit + 1)
    .fetch_all(db)
    .await?;
    let more = objects.len() as i64 > limit;
    objects.truncate(limit as usize);
    let next = if more { objects.last().map(|o| o.version) } else { None };
    Ok(Page { objects, next })
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct Collection {
    pub name: String,
    pub count: i64,
}

/// Collections of one player, or of the project when `owner` is `None`.
pub async fn collections(
    db: &PgPool,
    project: &ProjectId,
    owner: Option<Uuid>,
) -> Result<Vec<Collection>> {
    Ok(sqlx::query_as(
        "SELECT collection AS name, count(*) AS count FROM objects
         WHERE project_id = $1 AND owner_id IS NOT DISTINCT FROM $2
         GROUP BY collection ORDER BY collection",
    )
    .bind(project)
    .bind(owner)
    .fetch_all(db)
    .await?)
}
