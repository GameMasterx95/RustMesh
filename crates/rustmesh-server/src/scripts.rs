//! The project's server script: calling it, its hooks, and managing its versions.
use crate::{
    AppState,
    api::Auth,
    http::{ApiResult, Body, ClientIp, Params, Search},
};
use axum::{
    Extension, Json,
    body::Bytes,
    extract::{State, rejection::BytesRejection},
    http::StatusCode,
};
use rustmesh_core::{
    Error, ProjectId, Result, audit,
    limiter::Limit,
    players::Player,
    projects::Access,
    scripts as versions,
    storage::{self, Op},
};
use rustmesh_runtime::{Loaded, Scripts};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

const CALLS: Limit = Limit { max: 600, window_secs: 60 };

// Calls ------------------------------------------------------------------------------

pub async fn call(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
    Extension(access): Extension<Access>,
    auth: Auth,
    Params((_, name)): Params<(String, String)>,
    body: Bytes,
) -> ApiResult<Json<Value>> {
    s.limiter.hit(&format!("rpc:{project}:{}", auth.player.id), CALLS).await?;
    run(&s, &project, &access, &name, Some(&auth.player), &parse(&body)?).await
}

pub async fn server_call(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
    Extension(access): Extension<Access>,
    Params((_, name)): Params<(String, String)>,
    body: Bytes,
) -> ApiResult<Json<Value>> {
    run(&s, &project, &access, &name, None, &parse(&body)?).await
}

/// Functions that take nothing can be called with an empty body.
fn parse(body: &[u8]) -> Result<Value> {
    if body.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_slice(body).map_err(|e| Error::invalid("invalid_request", e.to_string()))
}

async fn run(
    s: &AppState,
    project: &ProjectId,
    access: &Access,
    name: &str,
    player: Option<&Player>,
    body: &Value,
) -> ApiResult<Json<Value>> {
    let script = s.scripts.get(project, access.script_version).await?;
    let script = script.ok_or(Error::NotFound("function"))?;
    Ok(Json(s.scripts.call(&script, name, player, body).await?))
}

// Hooks ------------------------------------------------------------------------------

/// The hooks of a project, if it runs a script.
pub struct Hooks {
    scripts: Arc<Scripts>,
    script: Option<Arc<Loaded>>,
}

impl Hooks {
    pub async fn of(s: &AppState, project: &ProjectId, access: &Access) -> Result<Self> {
        let script = s.scripts.get(project, access.script_version).await?;
        Ok(Self { scripts: s.scripts.clone(), script })
    }

    fn having(&self, hook: &str) -> Option<&Arc<Loaded>> {
        self.script.as_ref().filter(|s| s.manifest.hooks.iter().any(|h| h == hook))
    }

    /// Returns the username to use. An error refuses the account.
    pub async fn before_register(
        &self,
        method: &str,
        email: Option<&str>,
        username: Option<String>,
    ) -> Result<Option<String>> {
        let Some(script) = self.having("before_register") else { return Ok(username) };
        let event = json!({ "method": method, "email": email, "username": username });
        let after = self.scripts.hook(script, "before_register", None, event).await?;
        Ok(after["username"].as_str().map(str::to_owned))
    }

    /// The player is already in, so a failure only goes to the script's log.
    pub async fn after_login(&self, player: &Player, method: &str, created: bool) {
        let Some(script) = self.having("after_login") else { return };
        let event = json!({ "created": created, "method": method });
        if let Err(e @ Error::Refused { .. }) =
            self.scripts.hook(script, "after_login", Some(player), event).await
        {
            self.scripts.warn(script, "after_login", &format!("ignored: {e}"));
        }
    }

    pub async fn before_save(&self, player: &Player, mut ops: Vec<Op>) -> Result<Vec<Op>> {
        let Some(script) = self.having("before_save") else { return Ok(ops) };
        if ops.len() > storage::MAX_BATCH {
            return Ok(ops); // Refused later, with the right error.
        }
        let changes: Vec<Value> = ops
            .iter()
            .map(|op| match op {
                Op::Set { collection, key, value, .. } => {
                    json!({ "collection": collection, "key": key, "value": value })
                }
                Op::Delete { collection, key, .. } => {
                    json!({ "collection": collection, "key": key, "value": null })
                }
            })
            .collect();
        let mut after = self
            .scripts
            .hook(script, "before_save", Some(player), json!({ "changes": changes }))
            .await?;
        // Scripts may change values, but not what is being written.
        let list = after["changes"].as_array_mut().filter(|l| l.len() == ops.len());
        let Some(list) = list else {
            self.scripts.warn(script, "before_save", "changes were added or removed: refused");
            return Err(Error::ScriptFailed);
        };
        for (op, change) in ops.iter_mut().zip(list) {
            if let Op::Set { value, .. } = op {
                *value = change["value"].take();
            }
        }
        Ok(ops)
    }
}

// Versions ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub struct DeployQuery {
    note: Option<String>,
}

#[derive(Deserialize)]
pub struct Activate {
    /// `null` turns the script off.
    version: Option<i32>,
}

#[derive(Deserialize)]
pub struct LogsQuery {
    #[serde(default)]
    after: u64,
}

pub async fn list_of(s: &AppState, project: &ProjectId) -> ApiResult<Json<Value>> {
    Ok(Json(json!({ "versions": versions::list(&s.db, project).await? })))
}

pub async fn deploy_to(
    s: &AppState,
    project: &ProjectId,
    wasm: Result<Bytes, BytesRejection>,
    q: DeployQuery,
    by: &str,
    ip: &str,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let wasm = wasm.map_err(|_| Error::invalid("invalid_script", "scripts can be up to 16 MB"))?;
    let version = s.scripts.deploy(&s.db, project, wasm.to_vec(), q.note.as_deref(), by).await?;
    let target = format!("version {}", version.version);
    audit::record(&s.db, by, "script.deploy", Some(project), Some(&target), ip).await?;
    Ok((StatusCode::CREATED, Json(json!(version))))
}

pub async fn activate_in(
    s: &AppState,
    project: &ProjectId,
    b: Activate,
    by: &str,
    ip: &str,
) -> ApiResult<StatusCode> {
    s.scripts.activate(&s.db, project, b.version).await?;
    let target = b.version.map_or("off".into(), |v| format!("version {v}"));
    audit::record(&s.db, by, "script.activate", Some(project), Some(&target), ip).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub fn logs_of(s: &AppState, project: &ProjectId, q: LogsQuery) -> Json<Value> {
    Json(json!({ "entries": s.scripts.logs(project, q.after) }))
}

const KEY_ACTOR: &str = "private key";

pub async fn list(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
) -> ApiResult<Json<Value>> {
    list_of(&s, &project).await
}

pub async fn deploy(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
    Search(q): Search<DeployQuery>,
    ClientIp(ip): ClientIp,
    wasm: Result<Bytes, BytesRejection>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    deploy_to(&s, &project, wasm, q, KEY_ACTOR, &ip).await
}

pub async fn activate(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
    ClientIp(ip): ClientIp,
    Body(b): Body<Activate>,
) -> ApiResult<StatusCode> {
    activate_in(&s, &project, b, KEY_ACTOR, &ip).await
}

pub async fn logs(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
    Search(q): Search<LogsQuery>,
) -> Json<Value> {
    logs_of(&s, &project, q)
}
