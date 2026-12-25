//! The API games and game backends call, on its own port.
use crate::{
    AppState,
    http::{ApiError, ApiResult, Body, ClientIp, Params, Search, bearer},
};
use axum::{
    Extension, Json, Router,
    extract::{FromRequestParts, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header, request::Parts},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use rustmesh_core::{
    Error, ProjectId, audit,
    limiter::Limit,
    players::{self, Player, Session},
    projects::{self, Access},
};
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
        .route_layer(middleware::from_fn_with_state(state.clone(), require_key));
    let project = Router::new()
        .route("/auth/register", post(register))
        .route("/auth/login", post(login))
        .route("/auth/refresh", post(refresh))
        .route("/auth/logout", post(logout))
        .route("/auth/password", post(change_password))
        .route("/me", get(me))
        .nest("/server", server)
        .route_layer(middleware::from_fn_with_state(state.clone(), project_scope));
    Router::new()
        .route("/health", get(health))
        .nest("/v1/{project}", project)
        .fallback(async || ApiError(Error::NotFound("route")))
        .with_state(state)
}

async fn health(State(s): State<AppState>) -> Response {
    let (db, cache) =
        tokio::join!(sqlx::query("SELECT 1").execute(&s.db), async { s.limiter.ping().await });
    let ok = db.is_ok() && cache.is_ok();
    let status = if ok { StatusCode::OK } else { StatusCode::SERVICE_UNAVAILABLE };
    let body = json!({ "ok": ok, "database": db.is_ok(), "cache": cache.is_ok(),
                       "version": env!("CARGO_PKG_VERSION") });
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
    let found = async {
        let id = ProjectId::parse(raw)?;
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

struct Auth {
    player: Player,
    session: Uuid,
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
    s.limiter.hit(&format!("register:{project}:{ip}"), REGISTER_PER_IP).await?;
    let player =
        players::create(&s.db, &project, &b.email, &b.password, b.username.as_deref()).await?;
    let session = players::open_session(&s.db, &s.signer, &project, player.id).await?;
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
    ClientIp(ip): ClientIp,
    Body(b): Body<Login>,
) -> ApiResult<Json<Session>> {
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
    Ok(Json(session))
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
    Ok(StatusCode::NO_CONTENT)
}

async fn me(auth: Auth) -> Json<Player> {
    Json(auth.player)
}

// Server-to-server, with the project's private key ---------------------------------

async fn require_key(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
    headers: HeaderMap,
    req: Request,
    next: Next,
) -> ApiResult<Response> {
    // Browsers always send one of these. Refusing them exposes the mistake of shipping
    // the private key inside a web game while it is still being developed.
    if headers.contains_key(header::ORIGIN) || headers.contains_key("sec-fetch-mode") {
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
    pub before: Option<Uuid>,
    pub limit: Option<i64>,
}

async fn server_list(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
    Search(q): Search<ListQuery>,
) -> ApiResult<Json<players::Page>> {
    let limit = q.limit.unwrap_or(50);
    Ok(Json(players::list(&s.db, &project, q.search.as_deref(), q.before, limit).await?))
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
    let target = player.to_string();
    audit::record(&s.db, KEY_ACTOR, "player.delete", Some(&project), Some(&target), &ip).await?;
    Ok(Json(json!({ "deleted": player })))
}
