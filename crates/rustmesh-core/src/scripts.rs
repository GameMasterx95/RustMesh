//! Versions of each project's server script.
use crate::{Error, ProjectId, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

/// Older versions are deleted, except the one in use.
const KEEP: i32 = 20;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomKind {
    pub kind: String,
    pub tick_rate: u16,
}

/// What a script says it offers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub functions: Vec<String>,
    pub hooks: Vec<String>,
    pub rooms: Vec<RoomKind>,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Version {
    pub version: i32,
    #[sqlx(json)]
    pub manifest: Manifest,
    pub bytes: i32,
    pub note: Option<String>,
    pub created_by: String,
    pub created_at: DateTime<Utc>,
    pub active: bool,
}

const SELECT: &str = "SELECT v.version, v.manifest, length(v.wasm) AS bytes, v.note, v.created_by,
    v.created_at, p.script_version IS NOT DISTINCT FROM v.version AS active
    FROM script_versions v JOIN projects p ON p.id = v.project_id WHERE v.project_id = $1";

/// Newest first.
pub async fn list(db: &PgPool, project: &ProjectId) -> Result<Vec<Version>> {
    let sql = format!("{SELECT} ORDER BY v.version DESC");
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(project).fetch_all(db).await?)
}

/// Stores a version that was already checked, and puts it to use.
pub async fn add(
    db: &PgPool,
    project: &ProjectId,
    wasm: &[u8],
    manifest: &Manifest,
    note: Option<&str>,
    by: &str,
) -> Result<Version> {
    let note = note.map(str::trim).filter(|n| !n.is_empty());
    if note.is_some_and(|n| n.chars().count() > 200) {
        return Err(Error::invalid("invalid_note", "notes have up to 200 characters"));
    }
    let mut tx = db.begin().await?;
    // Two deploys at once get different numbers.
    sqlx::query("SELECT 1 FROM projects WHERE id = $1 FOR UPDATE")
        .bind(project)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::NotFound("project"))?;
    let version: i32 = sqlx::query_scalar(
        "INSERT INTO script_versions (project_id, version, wasm, manifest, note, created_by)
         SELECT $1, coalesce(max(version), 0) + 1, $2, $3, $4, $5
         FROM script_versions WHERE project_id = $1 RETURNING version",
    )
    .bind(project)
    .bind(wasm)
    .bind(sqlx::types::Json(manifest))
    .bind(note)
    .bind(by)
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query("UPDATE projects SET script_version = $2 WHERE id = $1")
        .bind(project)
        .bind(version)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM script_versions WHERE project_id = $1 AND version <= $2 - $3")
        .bind(project)
        .bind(version)
        .bind(KEEP)
        .execute(&mut *tx)
        .await?;
    let sql = format!("{SELECT} AND v.version = $2");
    let added = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(project)
        .bind(version)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(added)
}

/// Puts another version to use, or none.
pub async fn activate(db: &PgPool, project: &ProjectId, version: Option<i32>) -> Result<()> {
    let done = sqlx::query(
        "UPDATE projects SET script_version = $2 WHERE id = $1 AND ($2::integer IS NULL
         OR EXISTS (SELECT 1 FROM script_versions WHERE project_id = $1 AND version = $2))",
    )
    .bind(project)
    .bind(version)
    .execute(db)
    .await?;
    if done.rows_affected() == 0 { Err(Error::NotFound("script version")) } else { Ok(()) }
}

pub async fn load(db: &PgPool, project: &ProjectId, version: i32) -> Result<(Vec<u8>, Manifest)> {
    let (wasm, manifest): (Vec<u8>, sqlx::types::Json<Manifest>) = sqlx::query_as(
        "SELECT wasm, manifest FROM script_versions WHERE project_id = $1 AND version = $2",
    )
    .bind(project)
    .bind(version)
    .fetch_optional(db)
    .await?
    .ok_or(Error::NotFound("script version"))?;
    Ok((wasm, manifest.0))
}
