//! Which ways of signing in each project accepts.
use crate::{Error, ProjectId, Result};
use serde::Serialize;
use sqlx::PgPool;

pub const EMAIL: &str = "email";
pub const GUEST: &str = "guest";
pub const GOOGLE: &str = "google";
pub const ALL: [&str; 3] = [EMAIL, GOOGLE, GUEST];

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Method {
    pub method: String,
    pub enabled: bool,
    pub client_ids: Vec<String>,
}

pub fn known(method: &str) -> Result<&'static str> {
    ALL.into_iter().find(|m| *m == method).ok_or(Error::NotFound("login method"))
}

pub async fn list(db: &PgPool, project: &ProjectId) -> Result<Vec<Method>> {
    Ok(sqlx::query_as(
        "SELECT m.method, coalesce(l.enabled, m.method = 'email') AS enabled,
                coalesce(l.client_ids, '{}') AS client_ids
         FROM unnest($2::text[]) WITH ORDINALITY AS m (method, position)
         LEFT JOIN login_methods l ON l.project_id = $1 AND l.method = m.method
         ORDER BY m.position",
    )
    .bind(project)
    .bind(ALL.map(str::to_owned).to_vec())
    .fetch_all(db)
    .await?)
}

/// Fails unless the project accepts this method.
pub async fn require(db: &PgPool, project: &ProjectId, method: &str) -> Result<Method> {
    list(db, project)
        .await?
        .into_iter()
        .find(|m| m.method == method && m.enabled)
        .ok_or(Error::forbidden("method_disabled", "this way of signing in is turned off"))
}

pub async fn set(
    db: &PgPool,
    project: &ProjectId,
    method: &str,
    enabled: bool,
    client_ids: &[String],
) -> Result<Vec<Method>> {
    let method = known(method)?;
    let ids: Vec<&str> = client_ids.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
    if method == GOOGLE {
        // Without this check a pasted client secret would be stored and shown.
        if ids.len() > 20 || ids.iter().any(|id| !id.ends_with(".apps.googleusercontent.com")) {
            return Err(Error::invalid(
                "invalid_client_id",
                "Google client IDs end in .apps.googleusercontent.com",
            ));
        }
        if enabled && ids.is_empty() {
            return Err(Error::invalid("client_id_required", "add at least one Google client ID"));
        }
    } else if !ids.is_empty() {
        return Err(Error::invalid("invalid_client_id", "this method takes no client IDs"));
    }
    sqlx::query(
        "INSERT INTO login_methods (project_id, method, enabled, client_ids)
         VALUES ($1, $2, $3, $4)
         ON CONFLICT (project_id, method) DO UPDATE SET enabled = $3, client_ids = $4",
    )
    .bind(project)
    .bind(method)
    .bind(enabled)
    .bind(ids)
    .execute(db)
    .await
    .map_err(|e| match e.as_database_error() {
        Some(d) if d.is_foreign_key_violation() => Error::NotFound("project"),
        _ => e.into(),
    })?;
    list(db, project).await
}
