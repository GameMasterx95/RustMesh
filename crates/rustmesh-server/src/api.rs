//! The API games and game backends call, on its own port.
use crate::{
    AppState,
    http::{ApiError, ApiResult, Body, ClientIp, Params, Search, bearer},
    rooms, scripts,
};
use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, FromRequestParts, Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header, request::Parts},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
};
use rustmesh_cluster::messages::Sessions;
use rustmesh_core::{
    Error, ProjectId, audit,
    limiter::Limit,
    methods,
    players::{self, External, Player, Profile, PublicPlayer, Session},
    projects::{self, Access},
    storage::{self, Caller, Filter, Object, Op, Scope, Written},
};
use rustmesh_runtime::MAX_SCRIPT_BYTES;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

const REGISTER_PER_IP: Limit = Limit { max: 30, window_secs: 600 };
const LOGIN_PER_IP: Limit = Limit { max: 100, window_secs: 300 };
/// Tight for one attacker, while the per-account limit stays loose enough that
/// strangers cannot easily lock a player out.
const LOGIN_PER_IP_AND_ACCOUNT: Limit = Limit { max: 10, window_secs: 900 };
const LOGIN_PER_ACCOUNT: Limit = Limit { max: 100, window_secs: 900 };
const PASSWORD_CHANGE: Limit = Limit { max: 10, window_secs: 900 };

pub fn router(state: AppState) -> Router {
    let server = Router::new()
        .route("/players", get(server_list).post(server_create))
        .route("/players/{player}", get(server_get).patch(server_patch).delete(server_delete))
        .route("/players/{player}/password", put(server_password))
        .route("/storage", get(server_objects))
        .route("/storage/batch", post(server_batch))
        .route("/rooms", get(rooms::server_list))
        .route("/rooms/{room}", delete(rooms::server_close))
        .route("/rpc/{name}", post(scripts::server_call))
        .route(
            "/scripts",
            get(scripts::list)
                .post(scripts::deploy)
                .layer(DefaultBodyLimit::max(MAX_SCRIPT_BYTES + 1)),
        )
        .route("/scripts/active", put(scripts::activate))
        .route("/scripts/logs", get(scripts::logs))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_key));
    let project = Router::new()
        .route("/auth/register", post(register))
        .route("/auth/login", post(login))
        .route("/auth/methods", get(login_methods))
        .route("/auth/methods/{method}", delete(unlink))
        .route("/auth/guest", post(guest))
        .route("/auth/google", post(google))
        .route("/auth/link/email", post(link_email))
        .route("/auth/link/guest", post(link_guest))
        .route("/auth/link/google", post(link_google))
        .route("/auth/refresh", post(refresh))
        .route("/auth/logout", post(logout))
        .route("/auth/password", post(change_password))
        .route("/me", get(me).patch(patch_me))
        .route("/players/{player}", get(public_player))
        .route("/storage", get(list_objects))
        .route("/storage/batch", post(batch))
        .route("/storage/{collection}/{key}", get(get_object).put(put_object).delete(delete_object))
        .route("/data", get(list_data))
        .route("/rooms", get(rooms::list).post(rooms::create))
        .route("/rooms/join", post(rooms::join))
        .route("/servers", get(rooms::servers))
        .route("/matchmaking", post(rooms::find_match).delete(rooms::cancel_match))
        .route("/matchmaking/{ticket}", get(rooms::wait_match))
        .route("/rooms/socket", get(rooms::socket))
        .route("/rpc/{name}", post(scripts::call))
        .route("/data/{collection}/{key}", get(get_data))
        .nest("/server", server)
        .route_layer(middleware::from_fn_with_state(state.clone(), project_scope));
    Router::new()
        .route("/health", get(health))
        .route("/ping", get(ping))
        .route("/openapi.yaml", get(async || include_str!("../openapi.yaml")))
        .nest("/v1/{project}", project)
        .fallback(async || ApiError(Error::NotFound("route")))
        .with_state(state)
}

/// For games to measure how far this server is. Any website may.
async fn ping() -> Response {
    let headers = [
        (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
        (header::CACHE_CONTROL, "no-store"),
        (HeaderName::from_static("timing-allow-origin"), "*"),
    ];
    (StatusCode::NO_CONTENT, headers).into_response()
}

async fn health(State(s): State<AppState>) -> Response {
    let (db, cache) =
        tokio::join!(sqlx::query("SELECT 1").execute(&s.db), async { s.limiter.ping().await });
    let ok = db.is_ok() && cache.is_ok();
    let status = if ok { StatusCode::OK } else { StatusCode::SERVICE_UNAVAILABLE };
    let body = json!({ "ok": ok, "database": db.is_ok(), "cache": cache.is_ok(),
                       "version": env!("CARGO_PKG_VERSION"),
                       "serving": s.cluster.is_serving() });
    (status, Json(body)).into_response()
}

/// Resolves the project in the path and applies its list of allowed websites.
async fn project_scope(
    State(s): State<AppState>,
    Params(params): Params<Vec<(String, String)>>,
    mut req: Request,
    next: Next,
) -> Response {
    let origin = req.headers().get(header::ORIGIN).cloned();
    let raw = params.iter().find(|(k, _)| k == "project").map_or("", |(_, v)| v.as_str());
    if s.cluster.is_node() && req.uri().path().ends_with("/rooms/socket") {
        // The main checked everything before signing the ticket that comes next.
        return match ProjectId::parse(raw) {
            Ok(id) => {
                req.extensions_mut().insert(id);
                next.run(req).await
            }
            Err(e) => ApiError(e).into_response(),
        };
    }
    let found = async {
        let id = ProjectId::parse(raw)?;
        s.cluster.check_serving()?;
        let access = projects::access(&s.db, &id).await?;
        Ok::<_, Error>((id, access))
    }
    .await;
    let (id, access) = match found {
        Ok(v) => v,
        Err(e) => return with_cors(ApiError(e).into_response(), origin.as_ref()),
    };
    if let Some(o) = &origin
        && !access.allowed_origins.is_empty()
        && !access.allowed_origins.iter().any(|a| a.as_bytes() == o.as_bytes())
    {
        const E: Error =
            Error::forbidden("origin_not_allowed", "this website is not allowed in the project");
        return ApiError(E).into_response();
    }
    if req.method() == Method::OPTIONS {
        return with_cors(StatusCode::NO_CONTENT.into_response(), origin.as_ref());
    }
    req.extensions_mut().insert(id);
    req.extensions_mut().insert(access);
    with_cors(next.run(req).await, origin.as_ref())
}

fn with_cors(mut res: Response, origin: Option<&HeaderValue>) -> Response {
    let h = res.headers_mut();
    h.insert(header::VARY, HeaderValue::from_static("origin"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Some(origin) = origin {
        // No Allow-Credentials: sessions travel in the Authorization header, never in cookies.
        h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin.clone());
        h.insert(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static("GET, POST, PUT, PATCH, DELETE"),
        );
        h.insert(
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            HeaderValue::from_static("authorization, content-type"),
        );
        h.insert(header::ACCESS_CONTROL_EXPOSE_HEADERS, HeaderValue::from_static("retry-after"));
        h.insert(header::ACCESS_CONTROL_MAX_AGE, HeaderValue::from_static("600"));
    }
    res
}

pub struct Auth {
    pub player: Player,
    pub session: Uuid,
}

impl FromRequestParts<AppState> for Auth {
    type Rejection = ApiError;
    async fn from_request_parts(parts: &mut Parts, s: &AppState) -> Result<Self, ApiError> {
        let project = parts
            .extensions
            .get::<ProjectId>()
            .ok_or_else(|| Error::Internal("route outside project scope".into()))?;
        let token = bearer(&parts.headers)
            .ok_or(Error::unauthorized("not_signed_in", "a player session is required"))?;
        let (player, session) = players::authenticate(&s.db, &s.signer, project, token).await?;
        Ok(Self { player, session })
    }
}

#[derive(Deserialize)]
struct Register {
    email: String,
    password: String,
    username: Option<String>,
}

async fn register(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
    Extension(access): Extension<Access>,
    ClientIp(ip): ClientIp,
    Body(b): Body<Register>,
) -> ApiResult<(StatusCode, Json<Session>)> {
    if !access.registration_open {
        return Err(Error::forbidden("registration_closed", "registration is closed").into());
    }
    methods::require(&s.db, &project, methods::EMAIL).await?;
    s.limiter.hit(&format!("register:{project}:{ip}"), REGISTER_PER_IP).await?;
    let hooks = scripts::Hooks::of(&s, &project, &access).await?;
    let username = hooks.before_register(methods::EMAIL, Some(&b.email), b.username).await?;
    let player =
        players::create(&s.db, &project, &b.email, &b.password, username.as_deref()).await?;
    let session = players::open_session(&s.db, &s.signer, &project, player.id, true).await?;
    hooks.after_login(&session.player, methods::EMAIL, true).await;
    Ok((StatusCode::CREATED, Json(session)))
}

#[derive(Deserialize)]
struct Login {
    /// Email or username.
    login: String,
    password: String,
}

async fn login(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
    Extension(access): Extension<Access>,
    ClientIp(ip): ClientIp,
    Body(b): Body<Login>,
) -> ApiResult<Json<Session>> {
    methods::require(&s.db, &project, methods::EMAIL).await?;
    // Hashed so that cache keys stay short and hold no personal data.
    let account =
        Uuid::from_slice(&rustmesh_core::ids::hash_secret(&b.login.trim().to_lowercase())[..16])
            .map_err(Error::internal)?;
    let pair = format!("login:{project}:{ip}:{account}");
    s.limiter.hit(&format!("login:{project}:{ip}"), LOGIN_PER_IP).await?;
    s.limiter.hit(&pair, LOGIN_PER_IP_AND_ACCOUNT).await?;
    s.limiter.hit(&format!("login-account:{project}:{account}"), LOGIN_PER_ACCOUNT).await?;
    let session = players::login(&s.db, &s.signer, &project, &b.login, &b.password).await?;
    s.limiter.clear(&pair).await?;
    let hooks = scripts::Hooks::of(&s, &project, &access).await?;
    hooks.after_login(&session.player, methods::EMAIL, false).await;
    Ok(Json(session))
}

/// What a game needs to draw its sign-in screen.
async fn login_methods(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
    Extension(access): Extension<Access>,
) -> ApiResult<Json<Value>> {
    let mut list = methods::list(&s.db, &project).await?;
    list.retain(|m| m.enabled);
    let list: Vec<_> =
        list.iter().map(|m| json!({ "method": m.method, "client_ids": m.client_ids })).collect();
    Ok(Json(json!({ "registration_open": access.registration_open, "methods": list })))
}

#[derive(Deserialize)]
struct Guest {
    device_id: String,
}

#[derive(Deserialize)]
struct GoogleToken {
    id_token: String,
}

async fn enter(
    s: &AppState,
    project: &ProjectId,
    access: &Access,
    ip: &str,
    ext: External,
) -> ApiResult<(StatusCode, Json<Session>)> {
    let hooks = scripts::Hooks::of(s, project, access).await?;
    let method = ext.method;
    let mut may_create = false;
    if access.registration_open {
        // Only spends the registration budget if an account may really be created.
        let known = players::identity_exists(&s.db, project, &ext).await?;
        if !known {
            s.limiter.hit(&format!("register:{project}:{ip}"), REGISTER_PER_IP).await?;
            hooks.before_register(method, ext.label.as_deref(), None).await?;
        }
        may_create = true;
    }
    let session = players::sign_in_external(&s.db, &s.signer, project, &ext, may_create).await?;
    hooks.after_login(&session.player, method, session.created).await;
    let status = if session.created { StatusCode::CREATED } else { StatusCode::OK };
    Ok((status, Json(session)))
}

async fn guest(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
    Extension(access): Extension<Access>,
    ClientIp(ip): ClientIp,
    Body(b): Body<Guest>,
) -> ApiResult<(StatusCode, Json<Session>)> {
    methods::require(&s.db, &project, methods::GUEST).await?;
    s.limiter.hit(&format!("login:{project}:{ip}"), LOGIN_PER_IP).await?;
    enter(&s, &project, &access, &ip, External::guest(&b.device_id)?).await
}

async fn google(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
    Extension(access): Extension<Access>,
    ClientIp(ip): ClientIp,
    Body(b): Body<GoogleToken>,
) -> ApiResult<(StatusCode, Json<Session>)> {
    let method = methods::require(&s.db, &project, methods::GOOGLE).await?;
    s.limiter.hit(&format!("login:{project}:{ip}"), LOGIN_PER_IP).await?;
    let ext = s.google.verify(&b.id_token, &method.client_ids).await?;
    enter(&s, &project, &access, &ip, ext).await
}

#[derive(Deserialize)]
struct EmailAndPassword {
    email: String,
    password: String,
}

async fn link_email(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
    auth: Auth,
    Body(b): Body<EmailAndPassword>,
) -> ApiResult<Json<Player>> {
    methods::require(&s.db, &project, methods::EMAIL).await?;
    s.limiter.hit(&format!("password:{project}:{}", auth.player.id), PASSWORD_CHANGE).await?;
    Ok(Json(players::link_email(&s.db, &project, auth.player.id, &b.email, &b.password).await?))
}

async fn link_guest(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
    auth: Auth,
    Body(b): Body<Guest>,
) -> ApiResult<Json<Player>> {
    methods::require(&s.db, &project, methods::GUEST).await?;
    let ext = External::guest(&b.device_id)?;
    Ok(Json(players::link(&s.db, &project, auth.player.id, &ext).await?))
}

async fn link_google(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
    auth: Auth,
    Body(b): Body<GoogleToken>,
) -> ApiResult<Json<Player>> {
    let method = methods::require(&s.db, &project, methods::GOOGLE).await?;
    let ext = s.google.verify(&b.id_token, &method.client_ids).await?;
    Ok(Json(players::link(&s.db, &project, auth.player.id, &ext).await?))
}

async fn unlink(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
    auth: Auth,
    Params((_, method)): Params<(String, String)>,
) -> ApiResult<Json<Player>> {
    let player = auth.player.id;
    let updated = players::unlink(&s.db, &project, player, auth.session, &method).await?;
    s.cluster.sign_out(&project, player, Sessions::Except(auth.session));
    Ok(Json(updated))
}

#[derive(Deserialize)]
struct Refresh {
    refresh_token: String,
}

async fn refresh(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
    Body(b): Body<Refresh>,
) -> ApiResult<Json<Session>> {
    Ok(Json(players::refresh(&s.db, &s.signer, &project, &b.refresh_token).await?))
}

#[derive(Deserialize)]
struct Logout {
    /// Close the sessions on every device, not just this one.
    #[serde(default)]
    everywhere: bool,
}

async fn logout(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
    auth: Auth,
    Body(b): Body<Logout>,
) -> ApiResult<StatusCode> {
    let session = (!b.everywhere).then_some(auth.session);
    players::logout(&s.db, &project, auth.player.id, session).await?;
    let ended = session.map_or(Sessions::All, Sessions::Only);
    s.cluster.sign_out(&project, auth.player.id, ended);
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct ChangePassword {
    current_password: String,
    new_password: String,
}

async fn change_password(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
    auth: Auth,
    Body(b): Body<ChangePassword>,
) -> ApiResult<StatusCode> {
    s.limiter.hit(&format!("password:{project}:{}", auth.player.id), PASSWORD_CHANGE).await?;
    players::change_password(
        &s.db,
        &project,
        auth.player.id,
        auth.session,
        &b.current_password,
        &b.new_password,
    )
    .await?;
    s.cluster.sign_out(&project, auth.player.id, Sessions::Except(auth.session));
    Ok(StatusCode::NO_CONTENT)
}

async fn me(auth: Auth) -> Json<Player> {
    Json(auth.player)
}

async fn patch_me(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
    auth: Auth,
    Body(b): Body<Profile>,
) -> ApiResult<Json<Player>> {
    Ok(Json(players::update_profile(&s.db, &project, auth.player.id, &b).await?))
}

async fn public_player(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
    _auth: Auth,
    Params((_, player)): Params<(String, Uuid)>,
) -> ApiResult<Json<PublicPlayer>> {
    Ok(Json(players::get_public(&s.db, &project, player).await?))
}

// Stored objects -------------------------------------------------------------------

#[derive(Deserialize)]
pub struct ObjectsQuery {
    /// A player id, or `*` for every player.
    pub owner: Option<String>,
    pub collection: Option<String>,
    pub key: Option<String>,
    /// JSON that the value must contain, e.g. `{"level":7}`.
    #[serde(rename = "where")]
    pub contains: Option<String>,
    pub before: Option<i64>,
    pub limit: Option<i64>,
}

pub async fn find_objects(
    s: &AppState,
    project: &ProjectId,
    caller: Caller,
    default: Scope,
    q: ObjectsQuery,
) -> ApiResult<Json<storage::Page>> {
    let bad = |m: &str| Error::invalid("invalid_request", m);
    let scope = match q.owner.as_deref() {
        None => default,
        Some("*") => Scope::Everyone,
        Some(id) => Scope::Player(id.parse().map_err(|_| bad("owner must be a player id or *"))?),
    };
    let contains: Option<Value> = q
        .contains
        .as_deref()
        .map(|w| serde_json::from_str(w).map_err(|_| bad("where must be valid JSON")))
        .transpose()?;
    let filter = Filter {
        collection: q.collection.as_deref(),
        key: q.key.as_deref(),
        contains: contains.as_ref(),
        before: q.before,
        limit: q.limit.unwrap_or(50),
    };
    Ok(Json(storage::list(&s.db, project, caller, scope, filter).await?))
}

async fn list_objects(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
    auth: Auth,
    Search(q): Search<ObjectsQuery>,
) -> ApiResult<Json<storage::Page>> {
    let id = auth.player.id;
    find_objects(&s, &project, Caller::Player(id), Scope::Player(id), q).await
}

#[derive(Deserialize)]
struct OwnerQuery {
    owner: Option<Uuid>,
}

async fn get_object(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
    auth: Auth,
    Params((_, collection, key)): Params<(String, String, String)>,
    Search(q): Search<OwnerQuery>,
) -> ApiResult<Json<Object>> {
    let id = auth.player.id;
    let owner = Some(q.owner.unwrap_or(id));
    let caller = Caller::Player(id);
    Ok(Json(storage::get(&s.db, &project, caller, owner, &collection, &key).await?))
}

/// A player's changes, once the project's script has had its say.
async fn save(
    s: &AppState,
    project: &ProjectId,
    access: &Access,
    player: &Player,
    ops: Vec<Op>,
) -> ApiResult<Vec<Written>> {
    let hooks = scripts::Hooks::of(s, project, access).await?;
    let ops = hooks.before_save(player, ops).await?;
    Ok(storage::apply(&s.db, project, Caller::Player(player.id), ops).await?)
}

#[derive(Deserialize)]
struct PutObject {
    value: Value,
    read: Option<storage::Access>,
    if_version: Option<i64>,
}

async fn put_object(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
    Extension(access): Extension<Access>,
    auth: Auth,
    Params((_, collection, key)): Params<(String, String, String)>,
    Body(b): Body<PutObject>,
) -> ApiResult<Json<Written>> {
    let op = Op::Set {
        collection,
        key,
        value: b.value,
        owner: None,
        read: b.read,
        write: None,
        if_version: b.if_version,
    };
    Ok(Json(save(&s, &project, &access, &auth.player, vec![op]).await?.remove(0)))
}

#[derive(Deserialize)]
struct VersionQuery {
    if_version: Option<i64>,
}

async fn delete_object(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
    Extension(access): Extension<Access>,
    auth: Auth,
    Params((_, collection, key)): Params<(String, String, String)>,
    Search(q): Search<VersionQuery>,
) -> ApiResult<StatusCode> {
    let op = Op::Delete { collection, key, owner: None, if_version: q.if_version };
    save(&s, &project, &access, &auth.player, vec![op]).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct Batch {
    pub operations: Vec<Op>,
}

async fn batch(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
    Extension(access): Extension<Access>,
    auth: Auth,
    Body(b): Body<Batch>,
) -> ApiResult<Json<Value>> {
    let results = save(&s, &project, &access, &auth.player, b.operations).await?;
    Ok(Json(json!({ "results": results })))
}

async fn list_data(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
    auth: Auth,
    Search(q): Search<ObjectsQuery>,
) -> ApiResult<Json<storage::Page>> {
    let q = ObjectsQuery { owner: None, ..q };
    find_objects(&s, &project, Caller::Player(auth.player.id), Scope::Project, q).await
}

async fn get_data(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
    auth: Auth,
    Params((_, collection, key)): Params<(String, String, String)>,
) -> ApiResult<Json<Object>> {
    let caller = Caller::Player(auth.player.id);
    Ok(Json(storage::get(&s.db, &project, caller, None, &collection, &key).await?))
}

// Server-to-server, with the project's private key ---------------------------------

async fn require_key(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
    headers: HeaderMap,
    req: Request,
    next: Next,
) -> ApiResult<Response> {
    // Browsers send at least one of these when they call another site. (Node's fetch sends
    // Sec-Fetch-Mode, so that one proves nothing.) Refusing them exposes the mistake of shipping
    // the private key inside a web game while it is still being developed.
    if headers.contains_key(header::ORIGIN) || headers.contains_key("sec-fetch-site") {
        return Err(Error::forbidden(
            "private_key_in_browser",
            "the private key must never be used from a browser or a game client",
        )
        .into());
    }
    let key = bearer(&headers)
        .ok_or(Error::unauthorized("invalid_key", "the project's private key is required"))?;
    projects::check_key(&s.db, &project, key).await?;
    Ok(next.run(req).await)
}

const KEY_ACTOR: &str = "private key";

#[derive(Deserialize)]
pub struct ListQuery {
    pub search: Option<String>,
    pub method: Option<String>,
    pub before: Option<Uuid>,
    pub limit: Option<i64>,
}

async fn server_list(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
    Search(q): Search<ListQuery>,
) -> ApiResult<Json<players::Page>> {
    let limit = q.limit.unwrap_or(50);
    Ok(Json(
        players::list(&s.db, &project, q.search.as_deref(), q.method.as_deref(), q.before, limit)
            .await?,
    ))
}

async fn server_create(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
    ClientIp(ip): ClientIp,
    Body(b): Body<Register>,
) -> ApiResult<(StatusCode, Json<Player>)> {
    let p = players::create(&s.db, &project, &b.email, &b.password, b.username.as_deref()).await?;
    let target = p.id.to_string();
    audit::record(&s.db, KEY_ACTOR, "player.create", Some(&project), Some(&target), &ip).await?;
    Ok((StatusCode::CREATED, Json(p)))
}

async fn server_get(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
    Params((_, player)): Params<(String, Uuid)>,
) -> ApiResult<Json<Player>> {
    Ok(Json(players::get(&s.db, &project, player).await?))
}

#[derive(Deserialize)]
pub struct PatchPlayer {
    pub disabled: bool,
}

async fn server_patch(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
    Params((_, player)): Params<(String, Uuid)>,
    ClientIp(ip): ClientIp,
    Body(b): Body<PatchPlayer>,
) -> ApiResult<Json<Player>> {
    let p = players::set_disabled(&s.db, &project, player, b.disabled).await?;
    if b.disabled {
        s.cluster.sign_out(&project, player, Sessions::All);
    }
    let action = if b.disabled { "player.disable" } else { "player.enable" };
    audit::record(&s.db, KEY_ACTOR, action, Some(&project), Some(&player.to_string()), &ip).await?;
    Ok(Json(p))
}

#[derive(Deserialize)]
pub struct NewPassword {
    pub password: String,
}

async fn server_password(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
    Params((_, player)): Params<(String, Uuid)>,
    ClientIp(ip): ClientIp,
    Body(b): Body<NewPassword>,
) -> ApiResult<StatusCode> {
    players::set_password(&s.db, &project, player, &b.password, None).await?;
    s.cluster.sign_out(&project, player, Sessions::All);
    let target = player.to_string();
    audit::record(&s.db, KEY_ACTOR, "player.password", Some(&project), Some(&target), &ip).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn server_delete(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
    Params((_, player)): Params<(String, Uuid)>,
    ClientIp(ip): ClientIp,
) -> ApiResult<Json<Value>> {
    players::delete(&s.db, &project, player).await?;
    s.cluster.sign_out(&project, player, Sessions::All);
    let target = player.to_string();
    audit::record(&s.db, KEY_ACTOR, "player.delete", Some(&project), Some(&target), &ip).await?;
    Ok(Json(json!({ "deleted": player })))
}

/// Without `owner` it lists the project's own data.
async fn server_objects(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
    Search(q): Search<ObjectsQuery>,
) -> ApiResult<Json<storage::Page>> {
    find_objects(&s, &project, Caller::Server, Scope::Project, q).await
}

async fn server_batch(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
    Body(b): Body<Batch>,
) -> ApiResult<Json<Value>> {
    let results = storage::apply(&s.db, &project, Caller::Server, b.operations).await?;
    Ok(Json(json!({ "results": results })))
}
