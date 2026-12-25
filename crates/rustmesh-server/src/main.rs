use clap::Parser;
use rustmesh_cluster::local::LocalFile;
use rustmesh_core::admins;
use rustmesh_server::{
    Exit,
    cluster::Cluster,
    config::{Cli, Command, Config},
    connect_db, run,
};
use std::{error::Error, path::Path, process::ExitCode, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    signal::unix::{SignalKind, signal},
    sync::watch,
};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> ExitCode {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,sqlx::postgres::notice=warn"));
    tracing_subscriber::fmt().with_env_filter(filter).init();
    let result = match Cli::parse().command {
        Command::Serve(config) => serve(*config).await,
        Command::ResetAdmin { database_url, data_dir } => {
            reset_admin(&database_url, &data_dir).await
        }
        Command::NodeKey { data_dir } => {
            Cluster::read_key(&data_dir).map(|key| println!("{key}")).map_err(Into::into)
        }
        Command::Healthcheck { api_addr } => healthcheck(api_addr.port()).await,
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("rustmesh: {e}");
            ExitCode::FAILURE
        }
    }
}

async fn serve(config: Config) -> Result<(), Box<dyn Error>> {
    let (stop, stopped) = watch::channel(false);
    tokio::spawn(async move {
        let mut term = signal(SignalKind::terminate()).expect("signal handler");
        tokio::select! { _ = term.recv() => {}, _ = tokio::signal::ctrl_c() => {} }
        stop.send_replace(true);
    });
    loop {
        let mut stopped = stopped.clone();
        let stop = async move {
            let _ = stopped.wait_for(|s| *s).await;
        };
        if let Exit::Stopped = run(&config, stop).await? {
            return Ok(());
        }
    }
}

async fn reset_admin(url: &str, data_dir: &Path) -> Result<(), Box<dyn Error>> {
    let local = LocalFile::read(&data_dir.join("cluster.json")).ok();
    let db = connect_db(url, local.and_then(|l| l.database).as_deref()).await?;
    let (username, password) = admins::reset(&db).await?;
    println!("Username: {username}\nPassword: {password}\nYou will be asked to change it.");
    Ok(())
}

async fn healthcheck(port: u16) -> Result<(), Box<dyn Error>> {
    let check = async {
        let mut s = TcpStream::connect(("127.0.0.1", port)).await?;
        s.write_all(b"GET /health HTTP/1.1\r\nhost: localhost\r\nconnection: close\r\n\r\n")
            .await?;
        let mut head = [0; 12];
        s.read_exact(&mut head).await?;
        Ok::<_, std::io::Error>(head)
    };
    let head = tokio::time::timeout(Duration::from_secs(4), check).await??;
    if &head == b"HTTP/1.1 200" { Ok(()) } else { Err("unhealthy".into()) }
}
