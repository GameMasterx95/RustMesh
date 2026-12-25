use clap::{Args, Parser, Subcommand};
use std::{net::SocketAddr, path::PathBuf};

#[derive(Parser)]
#[command(
    name = "rustmesh",
    version,
    about = "Game backend server: accounts, data, rooms, clusters"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand)]
pub enum Command {
    /// Run the server
    Serve(Box<Config>),
    /// Give the first administrator a new random password and print it
    ResetAdmin {
        #[arg(long, env = "DATABASE_URL", hide_env_values = true)]
        database_url: String,
        #[arg(long, env = "RUSTMESH_DATA_DIR", default_value = "./data")]
        data_dir: PathBuf,
    },
    /// Print this server's link key, to add it to a cluster
    NodeKey {
        #[arg(long, env = "RUSTMESH_DATA_DIR", default_value = "./data")]
        data_dir: PathBuf,
    },
    /// Exit with 0 if the local server is healthy (used by Docker)
    Healthcheck {
        #[arg(long, env = "RUSTMESH_API_ADDR", default_value = "0.0.0.0:7400")]
        api_addr: SocketAddr,
    },
}

#[derive(Args, Clone)]
pub struct Config {
    #[arg(long, env = "DATABASE_URL", hide_env_values = true)]
    pub database_url: String,
    /// Valkey or Redis
    #[arg(long, env = "VALKEY_URL", hide_env_values = true)]
    pub valkey_url: String,
    /// Where games connect
    #[arg(long, env = "RUSTMESH_API_ADDR", default_value = "0.0.0.0:7400")]
    pub api_addr: SocketAddr,
    /// Where administrators connect
    #[arg(long, env = "RUSTMESH_CONSOLE_ADDR", default_value = "0.0.0.0:7401")]
    pub console_addr: SocketAddr,
    /// Where other servers of the cluster connect, over UDP
    #[arg(long, env = "RUSTMESH_CLUSTER_ADDR", default_value = "0.0.0.0:7402")]
    pub cluster_addr: SocketAddr,
    /// On a standby, where this server's PostgreSQL finds the main's. Never open it to others
    #[arg(long, env = "RUSTMESH_REPLICA_ADDR", default_value = "127.0.0.1:7403")]
    pub replica_addr: SocketAddr,
    /// Name of this machine for its PostgreSQL
    #[arg(long, env = "RUSTMESH_REPLICA_HOST", default_value = "127.0.0.1")]
    pub replica_host: String,
    /// Holds the key that signs player sessions. Keep it across restarts
    #[arg(long, env = "RUSTMESH_DATA_DIR", default_value = "./data")]
    pub data_dir: PathBuf,
    /// Address games use, shown in the console, e.g. https://api.example.com
    #[arg(long, env = "RUSTMESH_PUBLIC_URL")]
    pub public_url: Option<String>,
    /// Only used to create the first administrator
    #[arg(long, env = "RUSTMESH_ADMIN_USER")]
    pub admin_user: Option<String>,
    #[arg(long, env = "RUSTMESH_ADMIN_PASSWORD", hide_env_values = true)]
    pub admin_password: Option<String>,
    /// Where Google publishes its signing keys. Only tests change it
    #[arg(long, env = "RUSTMESH_GOOGLE_CERTS_URL", default_value = crate::google::CERTS_URL, hide = true)]
    pub google_certs_url: String,
    /// Read the client address from X-Forwarded-For. Enable only behind your own proxy
    #[arg(long, env = "RUSTMESH_TRUST_PROXY", default_value_t = false, action = clap::ArgAction::Set)]
    pub trust_proxy: bool,
}
