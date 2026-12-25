pub mod api;
pub mod config;
pub mod console;
pub mod google;
pub mod http;
pub mod metrics;
pub mod rooms;
pub mod scripts;

use config::Config;
use metrics::Metrics;
use redis::aio::ConnectionManager;
use rustmesh_core::{Error, MIGRATOR, Result, admins, limiter::Limiter, tokens::Signer};
use rustmesh_realtime::Rooms;
use rustmesh_runtime::Scripts;
use sqlx::{PgPool, postgres::PgPoolOptions};
use std::{sync::Arc, time::Duration};

#[derive(Clone)]
pub struct AppState {
    pub db: PgPool,
    pub limiter: Limiter,
    pub signer: Arc<Signer>,
    pub google: Arc<google::Google>,
    pub rooms: Arc<Rooms>,
    pub scripts: Arc<Scripts>,
    pub metrics: Arc<Metrics>,
    pub trust_proxy: bool,
    pub public_url: Option<String>,
}

impl AppState {
    /// Connects, migrates the database and creates the first administrator.
    pub async fn start(c: &Config) -> Result<Self> {
        let db = connect_db(&c.database_url).await?;
        let client = redis::Client::open(c.valkey_url.as_str())?;
        let limiter = Limiter::new(
            retry("Valkey", async || ConnectionManager::new(client.clone()).await).await?,
        );
        std::fs::create_dir_all(&c.data_dir)
            .map_err(|e| Error::Internal(format!("{}: {e}", c.data_dir.display())))?;
        let signer = Arc::new(Signer::load_or_create(&c.data_dir.join("signing.key"))?);
        let set = |v: &Option<String>| v.clone().filter(|v| !v.is_empty());
        let google = Arc::new(google::Google::new(c.google_certs_url.clone())?);
        let rooms = Arc::new(Rooms::default());
        rooms::keep_tidy(&rooms);
        let metrics = Metrics::start(c.data_dir.clone(), &rooms);
        admins::seed(&db, set(&c.admin_user).as_deref(), set(&c.admin_password).as_deref()).await?;
        let scripts = Scripts::new(db.clone())?;
        Ok(Self {
            db,
            limiter,
            signer,
            google,
            rooms,
            scripts,
            metrics,
            trust_proxy: c.trust_proxy,
            public_url: set(&c.public_url),
        })
    }
}

pub async fn connect_db(url: &str) -> Result<PgPool> {
    let db = retry("PostgreSQL", async || {
        PgPoolOptions::new()
            .max_connections(20)
            .acquire_timeout(Duration::from_secs(5))
            .connect(url)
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
