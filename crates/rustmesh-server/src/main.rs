use axum::Router;
use clap::Parser;
use rustmesh_core::admins;
use rustmesh_server::{
    AppState, api,
    config::{Cli, Command, Config},
    connect_db, console,
};
use std::{error::Error, net::SocketAddr, process::ExitCode, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    signal::unix::{SignalKind, signal},
    sync::watch,
};
use tower_http::{compression::CompressionLayer, trace::TraceLayer};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> ExitCode {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,sqlx::postgres::notice=warn"));
    tracing_subscriber::fmt().with_env_filter(filter).init();
    let result = match Cli::parse().command {
        Command::Serve(config) => serve(*config).await,
        Command::ResetAdmin { database_url } => reset_admin(&database_url).await,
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
    let state = AppState::start(&config).await?;
    let api = TcpListener::bind(config.api_addr).await?;
    let console = TcpListener::bind(config.console_addr).await?;
    tracing::info!("game API on {}, console on {}", config.api_addr, config.console_addr);

    let rooms = state.rooms.clone();
    let (stop, stopped) = watch::channel(());
    tokio::spawn(async move {
        let mut term = signal(SignalKind::terminate()).expect("signal handler");
        tokio::select! { _ = term.recv() => {}, _ = tokio::signal::ctrl_c() => {} }
        tracing::info!("shutting down");
        rooms.close_all();
        drop(stop);
    });
    let console_router = console::router(state.clone()).layer(CompressionLayer::new());
    let both = async {
        tokio::try_join!(
            run(api, api::router(state), stopped.clone()),
            run(console, console_router, stopped.clone()),
        )
    };
    let mut force = stopped.clone();
    tokio::select! {
        done = both => { done?; }
        // Idle keep-alive connections must not hold the process open.
        () = async { let _ = force.changed().await; tokio::time::sleep(Duration::from_secs(8)).await } => {}
    }
    Ok(())
}

async fn run(
    listener: TcpListener,
    app: Router,
    mut stopped: watch::Receiver<()>,
) -> std::io::Result<()> {
    let app = app.layer(TraceLayer::new_for_http());
    axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())
        .with_graceful_shutdown(async move {
            let _ = stopped.changed().await;
        })
        .await
}

async fn reset_admin(url: &str) -> Result<(), Box<dyn Error>> {
    let (username, password) = admins::reset(&connect_db(url).await?).await?;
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
