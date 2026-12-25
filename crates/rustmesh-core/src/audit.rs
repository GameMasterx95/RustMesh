use crate::{ProjectId, Result};
use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::PgPool;

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct Entry {
    pub id: i64,
    pub at: DateTime<Utc>,
    pub actor: String,
    pub action: String,
    pub project_id: Option<String>,
    pub target: Option<String>,
    pub ip: Option<String>,
}

pub async fn record(
    db: &PgPool,
    actor: &str,
    action: &str,
    project: Option<&ProjectId>,
    target: Option<&str>,
    ip: &str,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO audit_log (actor, action, project_id, target, ip) VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(actor)
    .bind(action)
    .bind(project)
    .bind(target)
    .bind(ip)
    .execute(db)
    .await?;
    Ok(())
}

/// Newest first. `before` is the id of the last entry already seen.
pub async fn list(
    db: &PgPool,
    project: Option<&ProjectId>,
    before: Option<i64>,
    limit: i64,
) -> Result<Vec<Entry>> {
    Ok(sqlx::query_as(
        "SELECT * FROM audit_log
         WHERE ($1::text IS NULL OR project_id = $1) AND ($2::bigint IS NULL OR id < $2)
         ORDER BY id DESC LIMIT $3",
    )
    .bind(project)
    .bind(before)
    .bind(limit.clamp(1, 100))
    .fetch_all(db)
    .await?)
}
