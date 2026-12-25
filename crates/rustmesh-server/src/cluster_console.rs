//! The console's Cluster page.
use crate::{
    AppState,
    cluster::{ServerRow, Settings},
    console::confirm,
    http::{ApiResult, Body, ClientIp, Params},
};
use axum::{
    Extension, Json, Router,
    extract::State,
    http::StatusCode,
    routing::{get, patch, post, put},
};
use rustmesh_core::{Error, Result, admins::Admin, audit};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/cluster", get(describe))
        .route("/cluster/servers", post(add))
        .route("/cluster/servers/{server}", patch(update).delete(remove))
        .route("/cluster/settings", put(save_settings))
        .route("/cluster/standby", put(set_standby))
        .route("/cluster/automatic", put(set_automatic))
        .route("/cluster/leave", post(leave))
        .route("/cluster/promote", post(promote))
}

async fn describe(State(s): State<AppState>) -> ApiResult<Json<Value>> {
    Ok(Json(s.cluster.describe().await?))
}

#[derive(Deserialize)]
struct ServerForm {
    name: String,
    #[serde(default)]
    region: String,
    address: String,
    public_url: String,
    capacity: i32,
}

fn clean(text: &str, most: usize, what: &str) -> Result<String> {
    let text = text.trim();
    if text.chars().count() > most || text.contains(char::is_control) {
        return Err(Error::invalid("invalid_server", format!("the {what} is too long")));
    }
    Ok(text.to_owned())
}

impl ServerForm {
    fn check(self, id: Uuid, draining: bool) -> Result<ServerRow> {
        let bad = |m: &str| Err(Error::invalid("invalid_server", m));
        let name = clean(&self.name, 40, "name")?;
        if name.is_empty() {
            return bad("the server needs a name");
        }
        let mut address = clean(&self.address, 200, "address")?;
        if address.is_empty() || address.contains(['/', ' ']) {
            return bad("the address is a name or IP, without http://");
        }
        // A bare IPv6 address also has colons.
        let has_port = address.rsplit_once(':').is_some_and(|(host, port)| {
            port.parse::<u16>().is_ok() && (!host.contains(':') || host.ends_with(']'))
        });
        if !has_port {
            address.push_str(":7402");
        }
        let public_url = clean(&self.public_url, 200, "address for games")?;
        let public_url = public_url.trim_end_matches('/').to_owned();
        let host = public_url.strip_prefix("https://").or(public_url.strip_prefix("http://"));
        if host.is_none_or(|h| h.is_empty() || h.contains(['/', ' '])) {
            return bad("the address for games looks like https://eu.example.com");
        }
        if !(1..=1_000_000).contains(&self.capacity) {
            return bad("the capacity goes from 1 to 1000000 players");
        }
        Ok(ServerRow {
            id,
            name,
            region: clean(&self.region, 40, "region")?,
            address,
            public_url,
            fingerprint: Vec::new(),
            capacity: self.capacity,
            draining,
        })
    }
}

#[derive(Deserialize)]
struct Add {
    #[serde(flatten)]
    server: ServerForm,
    key: String,
}

async fn add(
    State(s): State<AppState>,
    Extension(admin): Extension<Admin>,
    ClientIp(ip): ClientIp,
    Body(b): Body<Add>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    s.cluster.check_serving()?;
    let row = b.server.check(Uuid::now_v7(), false)?;
    let name = row.name.clone();
    let id = s.cluster.add_server(row, &b.key).await?;
    audit::record(&s.db, &admin.username, "server.add", None, Some(&name), &ip).await?;
    Ok((StatusCode::CREATED, Json(json!({ "id": id }))))
}

#[derive(Deserialize)]
struct Update {
    #[serde(flatten)]
    server: ServerForm,
    draining: bool,
}

async fn update(
    State(s): State<AppState>,
    Extension(admin): Extension<Admin>,
    Params(id): Params<Uuid>,
    ClientIp(ip): ClientIp,
    Body(b): Body<Update>,
) -> ApiResult<StatusCode> {
    s.cluster.check_serving()?;
    let row = b.server.check(id, b.draining)?;
    s.cluster.update_server(&row).await?;
    audit::record(&s.db, &admin.username, "server.update", None, Some(&row.name), &ip).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn remove(
    State(s): State<AppState>,
    Extension(admin): Extension<Admin>,
    Params(id): Params<Uuid>,
    ClientIp(ip): ClientIp,
) -> ApiResult<StatusCode> {
    s.cluster.check_serving()?;
    let name = s.cluster.server_row(id)?.name;
    s.cluster.remove_server(id).await?;
    audit::record(&s.db, &admin.username, "server.remove", None, Some(&name), &ip).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct SettingsForm {
    name: String,
    region: String,
    hosts: bool,
    capacity: i32,
    ping_weight: f64,
}

async fn save_settings(
    State(s): State<AppState>,
    Extension(admin): Extension<Admin>,
    ClientIp(ip): ClientIp,
    Body(b): Body<SettingsForm>,
) -> ApiResult<StatusCode> {
    s.cluster.check_serving()?;
    let name = clean(&b.name, 40, "name")?;
    if name.is_empty() || !(1..=1_000_000).contains(&b.capacity) {
        return Err(Error::invalid("invalid_server", "a name and 1 to 1000000 players").into());
    }
    if !(0.0..=1.0).contains(&b.ping_weight) {
        return Err(Error::invalid("invalid_request", "ping_weight goes from 0 to 1").into());
    }
    let next = Settings {
        name,
        region: clean(&b.region, 40, "region")?,
        hosts: b.hosts,
        capacity: b.capacity,
        ping_weight: b.ping_weight,
        ..s.cluster.settings()
    };
    s.cluster.save_settings(&next).await?;
    audit::record(&s.db, &admin.username, "server.settings", None, None, &ip).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct StandbyForm {
    server: Option<Uuid>,
}

async fn set_standby(
    State(s): State<AppState>,
    Extension(admin): Extension<Admin>,
    ClientIp(ip): ClientIp,
    Body(b): Body<StandbyForm>,
) -> ApiResult<StatusCode> {
    s.cluster.check_serving()?;
    s.cluster.set_standby(b.server).await?;
    let name = b.server.map(|id| s.cluster.server_row(id)).transpose()?.map(|r| r.name);
    audit::record(&s.db, &admin.username, "server.standby", None, name.as_deref(), &ip).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct AutomaticForm {
    on: bool,
}

async fn set_automatic(
    State(s): State<AppState>,
    Extension(admin): Extension<Admin>,
    ClientIp(ip): ClientIp,
    Body(b): Body<AutomaticForm>,
) -> ApiResult<StatusCode> {
    s.cluster.check_serving()?;
    s.cluster.set_automatic(b.on).await?;
    let text = if b.on { "automatic" } else { "manual" };
    audit::record(&s.db, &admin.username, "server.standby", None, Some(text), &ip).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct Password {
    password: String,
}

async fn leave(
    State(s): State<AppState>,
    Extension(admin): Extension<Admin>,
    Body(b): Body<Password>,
) -> ApiResult<StatusCode> {
    confirm(&s, &admin, &b.password).await?;
    s.cluster.leave().await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn promote(
    State(s): State<AppState>,
    Extension(admin): Extension<Admin>,
    Body(b): Body<Password>,
) -> ApiResult<StatusCode> {
    confirm(&s, &admin, &b.password).await?;
    s.cluster.promote().await?;
    Ok(StatusCode::NO_CONTENT)
}
