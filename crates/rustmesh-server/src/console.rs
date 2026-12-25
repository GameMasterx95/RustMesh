//! The administration console: its private API and the embedded web app.
use crate::{
    AppState,
    api::{Batch, ListQuery, NewPassword, ObjectsQuery, PatchPlayer, find_objects},
    cluster_console,
    http::{ApiError, ApiResult, Body, ClientIp, Params, Search},
    scripts::{self, Activate, DeployQuery, LogsQuery},
};
use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
};
use rust_embed::RustEmbed;
use rustmesh_cluster::messages::Sessions;
use rustmesh_core::{
    Error, ProjectId,
    admins::{self, Admin},
    audit,
    limiter::Limit,
    methods::{self, Method as LoginMethod},
    players::{self, Player},
    projects::{self, Project},
    storage::{self, Caller, Op, Scope},
};
use rustmesh_runtime::MAX_SCRIPT_BYTES;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

const COOKIE: &str = "rustmesh_console";
const PASSWORD_TRIES: Limit = Limit { max: 10, window_secs: 900 };

pub fn router(state: AppState) -> Router {
    let ready = Router::new()
        .route("/projects", get(list_projects).post(create_project))
        .route("/projects/{project}", get(get_project).patch(patch_project).delete(delete_project))
        .route(
            "/projects/{project}/image",
            get(get_image)
                .put(put_image)
                .delete(delete_image)
                .layer(DefaultBodyLimit::max(projects::MAX_IMAGE_BYTES + 1)),
        )
        .route("/projects/{project}/key", post(rotate_key))
        .route("/projects/{project}/players", get(list_players).post(create_player))
        .route("/projects/{project}/players/{player}", put(patch_player).delete(delete_player))
        .route("/projects/{project}/players/{player}/password", put(set_player_password))
        .route("/projects/{project}/login", get(list_methods))
        .route("/projects/{project}/login/{method}", put(set_method))
        .route("/projects/{project}/storage", get(list_objects).post(write_objects))
        .route("/projects/{project}/collections", get(list_collections))
        .route("/projects/{project}/rooms", get(list_rooms))
        .route("/projects/{project}/rooms/{room}", delete(close_room))
        .route("/projects/{project}/rooms/{room}/players/{player}", delete(kick_player))
        .route(
            "/projects/{project}/scripts",
            get(list_scripts)
                .put(activate_script)
                .post(deploy_script)
                .layer(DefaultBodyLimit::max(MAX_SCRIPT_BYTES + 1)),
        )
        .route("/projects/{project}/scripts/logs", get(script_logs))
        .route("/online", get(online))
        .route("/totals", get(totals))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_main))
        .route("/dashboard", get(dashboard))
        .route("/audit", get(list_audit))
        .merge(cluster_console::router())
        .route_layer(middleware::from_fn(require_changed_password));
    let signed_in = Router::new()
        .route("/me", get(me))
        .route("/account", put(update_account))
        .merge(ready)
        .route_layer(middleware::from_fn_with_state(state.clone(), require_admin));
    let api = Router::new()
        .route("/login", post(login))
        .route("/logout", post(logout))
        .merge(signed_in)
        .fallback(async || ApiError(Error::NotFound("route")))
        .layer(middleware::from_fn(guard_cross_site));
    Router::new()
        .nest("/api", api)
        .fallback(asset)
        .layer(middleware::map_response(security_headers))
        .with_state(state)
}

async fn security_headers(mut res: Response) -> Response {
    let h = res.headers_mut();
    for (name, value) in [
        (
            header::CONTENT_SECURITY_POLICY,
            "default-src 'self'; img-src 'self' blob: data:; style-src 'self' 'unsafe-inline'; \
             frame-ancestors 'none'; base-uri 'none'; form-action 'self'",
        ),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::X_FRAME_OPTIONS, "DENY"),
        (header::REFERRER_POLICY, "same-origin"),
    ] {
        h.insert(name, HeaderValue::from_static(value));
    }
    h.entry(header::CACHE_CONTROL).or_insert(HeaderValue::from_static("no-store"));
    res
}

/// Other sites (and other ports of this host) cannot add a custom header without a
/// CORS permission we never give, so this stops forged requests.
async fn guard_cross_site(req: Request, next: Next) -> ApiResult<Response> {
    if req.method() != Method::GET && !req.headers().contains_key("x-rustmesh-console") {
        return Err(Error::forbidden("cross_site", "missing X-RustMesh-Console header").into());
    }
    Ok(next.run(req).await)
}

#[derive(Clone)]
struct SessionToken(String);

fn session_cookie(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|c| c.trim().strip_prefix(COOKIE)?.strip_prefix('='))
}

async fn require_admin(
    State(s): State<AppState>,
    mut req: Request,
    next: Next,
) -> ApiResult<Response> {
    let token = session_cookie(req.headers())
        .ok_or(Error::unauthorized("not_signed_in", "sign in to continue"))?
        .to_owned();
    let admin = admins::by_session(&s.db, &token).await?;
    req.extensions_mut().insert(admin);
    req.extensions_mut().insert(SessionToken(token));
    Ok(next.run(req).await)
}

async fn require_changed_password(
    Extension(admin): Extension<Admin>,
    req: Request,
    next: Next,
) -> ApiResult<Response> {
    if admin.must_change_password {
        return Err(Error::forbidden(
            "password_change_required",
            "replace the default password before continuing",
        )
        .into());
    }
    Ok(next.run(req).await)
}

/// Projects live on the main server of the cluster.
async fn require_main(State(s): State<AppState>, req: Request, next: Next) -> ApiResult<Response> {
    s.cluster.check_serving()?;
    Ok(next.run(req).await)
}

fn me_json(s: &AppState, admin: &Admin) -> Value {
    json!({ "admin": admin, "version": env!("CARGO_PKG_VERSION"), "public_url": s.public_url,
            "node": s.cluster.is_node() })
}

fn cookie(s: &AppState, headers: &HeaderMap, value: &str, max_age: i64) -> String {
    let https =
        s.trust_proxy && headers.get("x-forwarded-proto").is_some_and(|v| v.as_bytes() == b"https");
    let secure = if https { "; Secure" } else { "" };
    format!("{COOKIE}={value}; Path=/; HttpOnly; SameSite=Strict; Max-Age={max_age}{secure}")
}

#[derive(Deserialize)]
struct Login {
    username: String,
    password: String,
}

async fn login(
    State(s): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Body(b): Body<Login>,
) -> ApiResult<Response> {
    let limit = format!("console:{ip}");
    s.limiter.hit(&limit, PASSWORD_TRIES).await?;
    let (admin, token) = match admins::login(&s.db, &b.username, &b.password).await {
        Err(e @ Error::Unauthorized { .. }) => {
            audit::record(&s.db, "-", "admin.login_failed", None, None, &ip).await?;
            return Err(e.into());
        }
        other => other?,
    };
    s.limiter.clear(&limit).await?;
    audit::record(&s.db, &admin.username, "admin.login", None, None, &ip).await?;
    let set = cookie(&s, &headers, &token, i64::from(admins::SESSION_DAYS) * 86_400);
    Ok(([(header::SET_COOKIE, set)], Json(me_json(&s, &admin))).into_response())
}

async fn logout(State(s): State<AppState>, headers: HeaderMap) -> ApiResult<Response> {
    if let Some(token) = session_cookie(&headers) {
        admins::logout(&s.db, token).await?;
    }
    let clear = cookie(&s, &headers, "", 0);
    Ok(([(header::SET_COOKIE, clear)], StatusCode::NO_CONTENT).into_response())
}

async fn me(State(s): State<AppState>, Extension(admin): Extension<Admin>) -> Json<Value> {
    Json(me_json(&s, &admin))
}

/// Asks for the password again before sensitive changes, with the same attempt limit.
pub async fn confirm(s: &AppState, admin: &Admin, password: &str) -> ApiResult<()> {
    let limit = format!("console-confirm:{}", admin.id);
    s.limiter.hit(&limit, PASSWORD_TRIES).await?;
    admins::confirm_password(&s.db, admin.id, password).await?;
    s.limiter.clear(&limit).await?;
    Ok(())
}

#[derive(Deserialize)]
struct UpdateAccount {
    current_password: String,
    username: String,
    new_password: Option<String>,
}

async fn update_account(
    State(s): State<AppState>,
    Extension(admin): Extension<Admin>,
    Extension(SessionToken(token)): Extension<SessionToken>,
    ClientIp(ip): ClientIp,
    Body(b): Body<UpdateAccount>,
) -> ApiResult<Json<Value>> {
    confirm(&s, &admin, &b.current_password).await?;
    let new = b.new_password.as_deref().filter(|p| !p.is_empty());
    let updated = admins::update(&s.db, &admin, &token, &b.username, new).await?;
    audit::record(&s.db, &updated.username, "admin.update", None, None, &ip).await?;
    Ok(Json(me_json(&s, &updated)))
}

// Projects -----------------------------------------------------------------------

async fn list_projects(State(s): State<AppState>) -> ApiResult<Json<Vec<Project>>> {
    Ok(Json(projects::list(&s.db).await?))
}

#[derive(Deserialize)]
struct CreateProject {
    name: String,
}

async fn create_project(
    State(s): State<AppState>,
    Extension(admin): Extension<Admin>,
    ClientIp(ip): ClientIp,
    Body(b): Body<CreateProject>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let (project, key) = projects::create(&s.db, &b.name).await?;
    let id = ProjectId::parse(&project.id)?;
    audit::record(&s.db, &admin.username, "project.create", Some(&id), Some(&project.name), &ip)
        .await?;
    Ok((StatusCode::CREATED, Json(json!({ "project": project, "private_key": key }))))
}

async fn get_project(
    State(s): State<AppState>,
    Params(id): Params<String>,
) -> ApiResult<Json<Project>> {
    Ok(Json(projects::get(&s.db, &ProjectId::parse(&id)?).await?))
}

#[derive(Deserialize)]
struct PatchProject {
    name: Option<String>,
    registration_open: Option<bool>,
    allowed_origins: Option<Vec<String>>,
}

async fn patch_project(
    State(s): State<AppState>,
    Extension(admin): Extension<Admin>,
    Params(id): Params<String>,
    ClientIp(ip): ClientIp,
    Body(b): Body<PatchProject>,
) -> ApiResult<Json<Project>> {
    let id = ProjectId::parse(&id)?;
    let project = projects::update(
        &s.db,
        &id,
        b.name.as_deref(),
        b.registration_open,
        b.allowed_origins.as_deref(),
    )
    .await?;
    audit::record(&s.db, &admin.username, "project.update", Some(&id), None, &ip).await?;
    Ok(Json(project))
}

#[derive(Deserialize)]
struct DeleteProject {
    /// The project's name, typed by the administrator.
    name: String,
}

async fn delete_project(
    State(s): State<AppState>,
    Extension(admin): Extension<Admin>,
    Params(id): Params<String>,
    ClientIp(ip): ClientIp,
    Body(b): Body<DeleteProject>,
) -> ApiResult<StatusCode> {
    let id = ProjectId::parse(&id)?;
    let project = projects::get(&s.db, &id).await?;
    if b.name.trim() != project.name {
        return Err(Error::invalid("name_mismatch", "the name does not match the project").into());
    }
    projects::delete(&s.db, &id).await?;
    s.cluster.close_project(&id);
    let name = Some(project.name.as_str());
    audit::record(&s.db, &admin.username, "project.delete", Some(&id), name, &ip).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn get_image(State(s): State<AppState>, Params(id): Params<String>) -> ApiResult<Response> {
    let (kind, bytes) = projects::image(&s.db, &ProjectId::parse(&id)?).await?;
    // The console adds ?v=<updated_at>, so a cached copy is never stale.
    let headers =
        [(header::CONTENT_TYPE, kind), (header::CACHE_CONTROL, "private, max-age=86400".into())];
    Ok((headers, bytes).into_response())
}

async fn put_image(
    State(s): State<AppState>,
    Extension(admin): Extension<Admin>,
    Params(id): Params<String>,
    ClientIp(ip): ClientIp,
    bytes: Result<Bytes, axum::extract::rejection::BytesRejection>,
) -> ApiResult<StatusCode> {
    let bytes = bytes.map_err(|_| Error::invalid("image_too_large", "images can be up to 2 MB"))?;
    let id = ProjectId::parse(&id)?;
    projects::set_image(&s.db, &id, Some(&bytes)).await?;
    audit::record(&s.db, &admin.username, "project.update", Some(&id), None, &ip).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_image(
    State(s): State<AppState>,
    Extension(admin): Extension<Admin>,
    Params(id): Params<String>,
    ClientIp(ip): ClientIp,
) -> ApiResult<StatusCode> {
    let id = ProjectId::parse(&id)?;
    projects::set_image(&s.db, &id, None).await?;
    audit::record(&s.db, &admin.username, "project.update", Some(&id), None, &ip).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct RotateKey {
    password: String,
    /// Let the old key work 24 more hours.
    keep_old: bool,
}

async fn rotate_key(
    State(s): State<AppState>,
    Extension(admin): Extension<Admin>,
    Params(id): Params<String>,
    ClientIp(ip): ClientIp,
    Body(b): Body<RotateKey>,
) -> ApiResult<Json<Value>> {
    let id = ProjectId::parse(&id)?;
    confirm(&s, &admin, &b.password).await?;
    let key = projects::rotate_key(&s.db, &id, b.keep_old).await?;
    audit::record(&s.db, &admin.username, "project.rotate_key", Some(&id), None, &ip).await?;
    Ok(Json(json!({ "private_key": key })))
}

// Players ------------------------------------------------------------------------

async fn list_players(
    State(s): State<AppState>,
    Params(id): Params<String>,
    Search(q): Search<ListQuery>,
) -> ApiResult<Json<players::Page>> {
    let id = ProjectId::parse(&id)?;
    let limit = q.limit.unwrap_or(25);
    Ok(Json(
        players::list(&s.db, &id, q.search.as_deref(), q.method.as_deref(), q.before, limit)
            .await?,
    ))
}

#[derive(Deserialize)]
struct CreatePlayer {
    email: String,
    password: String,
    username: Option<String>,
}

async fn create_player(
    State(s): State<AppState>,
    Extension(admin): Extension<Admin>,
    Params(id): Params<String>,
    ClientIp(ip): ClientIp,
    Body(b): Body<CreatePlayer>,
) -> ApiResult<(StatusCode, Json<Player>)> {
    let id = ProjectId::parse(&id)?;
    let p = players::create(&s.db, &id, &b.email, &b.password, b.username.as_deref()).await?;
    let target = p.id.to_string();
    audit::record(&s.db, &admin.username, "player.create", Some(&id), Some(&target), &ip).await?;
    Ok((StatusCode::CREATED, Json(p)))
}

async fn patch_player(
    State(s): State<AppState>,
    Extension(admin): Extension<Admin>,
    Params((id, player)): Params<(String, Uuid)>,
    ClientIp(ip): ClientIp,
    Body(b): Body<PatchPlayer>,
) -> ApiResult<Json<Player>> {
    let id = ProjectId::parse(&id)?;
    let p = players::set_disabled(&s.db, &id, player, b.disabled).await?;
    if b.disabled {
        s.cluster.sign_out(&id, player, Sessions::All);
    }
    let action = if b.disabled { "player.disable" } else { "player.enable" };
    let target = player.to_string();
    audit::record(&s.db, &admin.username, action, Some(&id), Some(&target), &ip).await?;
    Ok(Json(p))
}

async fn set_player_password(
    State(s): State<AppState>,
    Extension(admin): Extension<Admin>,
    Params((id, player)): Params<(String, Uuid)>,
    ClientIp(ip): ClientIp,
    Body(b): Body<NewPassword>,
) -> ApiResult<StatusCode> {
    let id = ProjectId::parse(&id)?;
    players::set_password(&s.db, &id, player, &b.password, None).await?;
    s.cluster.sign_out(&id, player, Sessions::All);
    let target = player.to_string();
    audit::record(&s.db, &admin.username, "player.password", Some(&id), Some(&target), &ip).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_player(
    State(s): State<AppState>,
    Extension(admin): Extension<Admin>,
    Params((id, player)): Params<(String, Uuid)>,
    ClientIp(ip): ClientIp,
) -> ApiResult<StatusCode> {
    let id = ProjectId::parse(&id)?;
    players::delete(&s.db, &id, player).await?;
    s.cluster.sign_out(&id, player, Sessions::All);
    let target = player.to_string();
    audit::record(&s.db, &admin.username, "player.delete", Some(&id), Some(&target), &ip).await?;
    Ok(StatusCode::NO_CONTENT)
}

// Login methods and data -----------------------------------------------------------

async fn list_methods(
    State(s): State<AppState>,
    Params(id): Params<String>,
) -> ApiResult<Json<Vec<LoginMethod>>> {
    Ok(Json(methods::list(&s.db, &ProjectId::parse(&id)?).await?))
}

#[derive(Deserialize)]
struct SetMethod {
    enabled: bool,
    #[serde(default)]
    client_ids: Vec<String>,
}

async fn set_method(
    State(s): State<AppState>,
    Extension(admin): Extension<Admin>,
    Params((id, method)): Params<(String, String)>,
    ClientIp(ip): ClientIp,
    Body(b): Body<SetMethod>,
) -> ApiResult<Json<Vec<LoginMethod>>> {
    let id = ProjectId::parse(&id)?;
    let list = methods::set(&s.db, &id, &method, b.enabled, &b.client_ids).await?;
    let target = format!("{method}: {}", if b.enabled { "on" } else { "off" });
    audit::record(&s.db, &admin.username, "project.login", Some(&id), Some(&target), &ip).await?;
    Ok(Json(list))
}

async fn list_objects(
    State(s): State<AppState>,
    Params(id): Params<String>,
    Search(q): Search<ObjectsQuery>,
) -> ApiResult<Json<storage::Page>> {
    find_objects(&s, &ProjectId::parse(&id)?, Caller::Server, Scope::Project, q).await
}

async fn write_objects(
    State(s): State<AppState>,
    Extension(admin): Extension<Admin>,
    Params(id): Params<String>,
    ClientIp(ip): ClientIp,
    Body(b): Body<Batch>,
) -> ApiResult<Json<Value>> {
    let id = ProjectId::parse(&id)?;
    let deletes = b.operations.iter().any(|o| matches!(o, Op::Delete { .. }));
    let action = if deletes { "data.delete" } else { "data.save" };
    let results = storage::apply(&s.db, &id, Caller::Server, b.operations).await?;
    let target = match results.as_slice() {
        [one] => format!("{}/{}", one.collection, one.key),
        many => format!("{} objects", many.len()),
    };
    audit::record(&s.db, &admin.username, action, Some(&id), Some(&target), &ip).await?;
    Ok(Json(json!({ "results": results })))
}

#[derive(Deserialize)]
struct CollectionsQuery {
    owner: Option<Uuid>,
}

async fn list_collections(
    State(s): State<AppState>,
    Params(id): Params<String>,
    Search(q): Search<CollectionsQuery>,
) -> ApiResult<Json<Vec<storage::Collection>>> {
    Ok(Json(storage::collections(&s.db, &ProjectId::parse(&id)?, q.owner).await?))
}

// Rooms and server status --------------------------------------------------------

async fn list_rooms(
    State(s): State<AppState>,
    Params(id): Params<String>,
) -> ApiResult<Json<Value>> {
    let id = ProjectId::parse(&id)?;
    let online = s.cluster.online().get(id.as_str()).copied().unwrap_or_default();
    Ok(Json(json!({ "online": online.players, "rooms": s.cluster.room_details(&id) })))
}

async fn close_room(
    State(s): State<AppState>,
    Extension(admin): Extension<Admin>,
    Params((id, room)): Params<(String, Uuid)>,
    ClientIp(ip): ClientIp,
) -> ApiResult<StatusCode> {
    let id = ProjectId::parse(&id)?;
    s.cluster.close_room(&id, room).await?;
    let target = room.to_string();
    audit::record(&s.db, &admin.username, "room.close", Some(&id), Some(&target), &ip).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn kick_player(
    State(s): State<AppState>,
    Extension(admin): Extension<Admin>,
    Params((id, room, player)): Params<(String, Uuid, Uuid)>,
    ClientIp(ip): ClientIp,
) -> ApiResult<StatusCode> {
    let id = ProjectId::parse(&id)?;
    s.cluster.kick(&id, room, player).await?;
    let target = player.to_string();
    audit::record(&s.db, &admin.username, "room.kick", Some(&id), Some(&target), &ip).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_scripts(
    State(s): State<AppState>,
    Params(id): Params<String>,
) -> ApiResult<Json<Value>> {
    scripts::list_of(&s, &ProjectId::parse(&id)?).await
}

async fn deploy_script(
    State(s): State<AppState>,
    Extension(admin): Extension<Admin>,
    Params(id): Params<String>,
    Search(q): Search<DeployQuery>,
    ClientIp(ip): ClientIp,
    wasm: Result<Bytes, axum::extract::rejection::BytesRejection>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    scripts::deploy_to(&s, &ProjectId::parse(&id)?, wasm, q, &admin.username, &ip).await
}

async fn activate_script(
    State(s): State<AppState>,
    Extension(admin): Extension<Admin>,
    Params(id): Params<String>,
    ClientIp(ip): ClientIp,
    Body(b): Body<Activate>,
) -> ApiResult<StatusCode> {
    scripts::activate_in(&s, &ProjectId::parse(&id)?, b, &admin.username, &ip).await
}

async fn script_logs(
    State(s): State<AppState>,
    Params(id): Params<String>,
    Search(q): Search<LogsQuery>,
) -> ApiResult<Json<Value>> {
    Ok(scripts::logs_of(&s, &ProjectId::parse(&id)?, q))
}

/// Players connected and rooms in use, by project id.
async fn online(State(s): State<AppState>) -> Json<Value> {
    Json(json!(s.cluster.online()))
}

async fn dashboard(State(s): State<AppState>) -> Json<Value> {
    let time = async |ok: bool, since: std::time::Instant| json!({ "ok": ok, "ms": since.elapsed().as_secs_f64() * 1000.0 });
    let now = std::time::Instant::now;
    let (database, cache) = tokio::join!(
        async {
            let t = now();
            time(sqlx::query("SELECT 1").execute(&s.db).await.is_ok(), t).await
        },
        async {
            let t = now();
            time(s.limiter.ping().await.is_ok(), t).await
        },
    );
    Json(json!({
        "machine": s.metrics.machine(), "samples": s.metrics.samples(),
        "database": database, "cache": cache,
    }))
}

/// Counts that need the database, asked for less often than the live figures.
async fn totals(State(s): State<AppState>) -> ApiResult<Json<Value>> {
    let (projects, players, new, active, objects, bytes): (i64, i64, i64, i64, i64, i64) =
        sqlx::query_as(
            "SELECT (SELECT count(*) FROM projects), count(*),
                count(*) FILTER (WHERE created_at > now() - interval '24 hours'),
                count(*) FILTER (WHERE last_login_at > now() - interval '24 hours'),
                (SELECT count(*) FROM objects), pg_database_size(current_database())
             FROM players",
        )
        .fetch_one(&s.db)
        .await?;
    Ok(Json(json!({
        "projects": projects, "players": players, "new_players": new,
        "active_players": active, "objects": objects, "database_bytes": bytes,
    })))
}

#[derive(Deserialize)]
struct AuditQuery {
    project: Option<String>,
    before: Option<i64>,
}

async fn list_audit(
    State(s): State<AppState>,
    Search(q): Search<AuditQuery>,
) -> ApiResult<Json<Vec<audit::Entry>>> {
    let project = q.project.as_deref().map(ProjectId::parse).transpose()?;
    Ok(Json(audit::list(&s.db, project.as_ref(), q.before, 50).await?))
}

// Web app ------------------------------------------------------------------------

#[derive(RustEmbed)]
#[folder = "../../console/dist"]
#[allow_missing = true]
struct Assets;

async fn asset(uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    if let Some(file) = Assets::get(path).filter(|_| !path.is_empty()) {
        // Vite puts a content hash in these names.
        let cache = if path.starts_with("assets/") {
            "public, max-age=31536000, immutable"
        } else {
            "no-cache"
        };
        let mime = mime_guess::from_path(path).first_or_octet_stream().to_string();
        return ([(header::CONTENT_TYPE, mime), (header::CACHE_CONTROL, cache.into())], file.data)
            .into_response();
    }
    if path.starts_with("assets/") {
        return StatusCode::NOT_FOUND.into_response();
    }
    match Assets::get("index.html") {
        Some(page) => (
            [
                (header::CONTENT_TYPE, "text/html; charset=utf-8"),
                (header::CACHE_CONTROL, "no-cache"),
            ],
            page.data,
        )
            .into_response(),
        None => (StatusCode::NOT_FOUND, "console not built: run `pnpm build` in console/")
            .into_response(),
    }
}
