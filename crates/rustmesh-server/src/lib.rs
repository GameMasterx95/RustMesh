pub mod api;
pub mod cluster;
pub mod cluster_console;
pub mod config;
pub mod console;
pub mod google;
pub mod http;
pub mod metrics;
pub mod replica;
pub mod rooms;
pub mod scripts;

use axum::Router;
use cluster::{Cluster, FromMain};
use config::Config;
use metrics::Metrics;
use redis::aio::ConnectionManager;
use rustmesh_cluster::Net;
use rustmesh_core::{Error, MIGRATOR, Result, admins, limiter::Limiter, tokens::Signer};
use rustmesh_realtime::Rooms;
use rustmesh_runtime::Scripts;
use sqlx::{PgPool, postgres::PgPoolOptions};
use std::net::SocketAddr;
use std::{sync::Arc, time::Duration};
use tokio::{net::TcpListener, sync::watch};
use tower_http::{compression::CompressionLayer, trace::TraceLayer};

#[derive(Clone)]
pub struct AppState {
    pub db: PgPool,
    pub limiter: Limiter,
    pub signer: Arc<Signer>,
    pub google: Arc<google::Google>,
    pub rooms: Arc<Rooms>,
    pub scripts: Arc<Scripts>,
    pub cluster: Arc<Cluster>,
    pub metrics: Arc<Metrics>,
    pub trust_proxy: bool,
    pub public_url: Option<String>,
}

/// Why the server stopped.
pub enum Exit {
    Stopped,
    /// It changed its role in the cluster.
    Restart,
}

impl AppState {
    /// Connects, migrates the database and creates the first administrator.
    pub async fn start(c: &Config) -> Result<Self> {
        std::fs::create_dir_all(&c.data_dir)
            .map_err(|e| Error::Internal(format!("{}: {e}", c.data_dir.display())))?;
        let (identity, local) = Cluster::identity(&c.data_dir)?;
        let database = local.get().database.clone();
        let db = connect_db(&c.database_url, database.as_deref()).await?;
        let client = redis::Client::open(c.valkey_url.as_str())?;
        let limiter = Limiter::new(
            retry("Valkey", async || ConnectionManager::new(client.clone()).await).await?,
        );
        let key_file = c.data_dir.join("signing.key");
        let signer = Arc::new(Signer::load_or_create(&key_file)?);
        let set = |v: &Option<String>| v.clone().filter(|v| !v.is_empty());
        let google = Arc::new(google::Google::new(c.google_certs_url.clone())?);
        let rooms = Arc::new(Rooms::default());
        rooms::keep_tidy(&rooms);
        let metrics = Metrics::start(c.data_dir.clone(), &rooms);
        admins::seed(&db, set(&c.admin_user).as_deref(), set(&c.admin_password).as_deref()).await?;
        // After a change of role, the old end of the port may take a moment to go.
        let net = retry_quickly(|| Net::bind(c.cluster_addr, identity.clone())).await?;
        let cluster = Cluster::new(cluster::Parts {
            net,
            local,
            database_url: c.database_url.clone(),
            door: (c.replica_addr, c.replica_host.clone()),
            key_file,
            db: db.clone(),
            signer: signer.clone(),
            rooms: rooms.clone(),
            metrics: metrics.clone(),
        });
        let scripts = if cluster.is_node() {
            Scripts::new(Arc::new(FromMain(Arc::downgrade(&cluster))), true)?
        } else {
            Scripts::new(Arc::new(db.clone()), false)?
        };
        cluster.start(scripts.clone()).await?;
        Ok(Self {
            db,
            limiter,
            signer,
            google,
            rooms,
            scripts,
            cluster,
            metrics,
            trust_proxy: c.trust_proxy,
            public_url: set(&c.public_url),
        })
    }

    pub async fn stop(&self) {
        self.rooms.close_all();
        self.cluster.stop().await;
        self.db.close().await;
    }
}

/// Runs the server until `stop` resolves or its role changes.
pub async fn run(c: &Config, stop: impl Future<Output = ()>) -> Result<Exit> {
    let state = AppState::start(c).await?;
    let listen = async |address| {
        // After a change of role, the port may take a moment to be free again.
        for _ in 0..30 {
            if let Ok(listener) = TcpListener::bind(address).await {
                return Ok(listener);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let last = TcpListener::bind(address).await;
        last.map_err(|e| Error::Internal(format!("port {address}: {e}")))
    };
    let (api, console) = (listen(c.api_addr).await?, listen(c.console_addr).await?);
    tracing::info!("game API on {}, console on {}", c.api_addr, c.console_addr);
    let (close, closed) = watch::channel(());
    let serve = |listener, app: Router| {
        let mut closed = closed.clone();
        // Failures are already logged where they happen, with their cause.
        let app = app.layer(TraceLayer::new_for_http().on_failure(()));
        axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())
            .with_graceful_shutdown(async move {
                let _ = closed.changed().await;
            })
            .into_future()
    };
    let api = tokio::spawn(serve(api, api::router(state.clone())));
    let compressed = console::router(state.clone()).layer(CompressionLayer::new());
    let console = tokio::spawn(serve(console, compressed));
    let exit = tokio::select! {
        () = stop => Exit::Stopped,
        () = state.cluster.wants_restart() => Exit::Restart,
    };
    tracing::info!(
        "{}",
        if matches!(exit, Exit::Restart) { "changing role" } else { "shutting down" }
    );
    state.rooms.close_all();
    drop(close);
    // Idle keep-alive connections must not hold the process open.
    let (api_stop, console_stop) = (api.abort_handle(), console.abort_handle());
    let both = async { tokio::join!(api, console) };
    let _ = tokio::time::timeout(Duration::from_secs(5), both).await;
    api_stop.abort();
    console_stop.abort();
    state.stop().await;
    Ok(exit)
}

async fn retry_quickly<T>(mut work: impl FnMut() -> Result<T>) -> Result<T> {
    for _ in 0..30 {
        if let Ok(v) = work() {
            return Ok(v);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    work()
}

/// `database` replaces the one in the address.
pub async fn connect_db(url: &str, database: Option<&str>) -> Result<PgPool> {
    let options = replica::with_database(url, database)?;
    let db = retry("PostgreSQL", async || {
        PgPoolOptions::new()
            .max_connections(20)
            .acquire_timeout(Duration::from_secs(5))
            .connect_with(options.clone())
            .await
    })
    .await?;
    MIGRATOR.run(&db).await.map_err(Error::internal)?;
    Ok(db)
}

/// The databases often start at the same moment as we do.
async fn retry<T, E: std::fmt::Display>(
    name: &str,
    connect: impl AsyncFn() -> std::result::Result<T, E>,
) -> std::result::Result<T, E> {
    let mut attempt = 1;
    loop {
        match connect().await {
            Err(e) if attempt < 15 => {
                tracing::warn!("{name} is not ready ({e}), retrying");
                attempt += 1;
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
            done => return done,
        }
    }
}
