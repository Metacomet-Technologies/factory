use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use factory_relay_pull::{Puller, Relay, Status, Timing, api, jwt::Signer, run, store::Store};
use std::{
    fs::{File, OpenOptions},
    io::IsTerminal,
    net::SocketAddr,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio_util::sync::CancellationToken;

/// Pull relay events and media into local SQLite (docs/relay-pull.md).
#[derive(Parser)]
#[command(version)]
struct Args {
    #[arg(long, default_value = "https://relay.devongarbalosa.com")]
    relay_url: String,
    /// Loopback only: the local read-only API.
    #[arg(long, default_value = "127.0.0.1:8091")]
    listen: SocketAddr,
    #[arg(long, default_value = "/var/lib/factory-relay-pull/relay-pull.db")]
    db_path: PathBuf,
    #[arg(long, default_value = "/var/lib/factory-relay-pull/media")]
    media_dir: PathBuf,
    /// Ed25519 PKCS#8 PEM for local runs and tests. Default: the systemd
    /// credential $CREDENTIALS_DIRECTORY/relay-pull-ed25519.
    #[arg(long, env = "RELAY_PULL_KEY_FILE")]
    key_file: Option<PathBuf>,
    #[arg(long, default_value_t = 10)]
    interval_secs: u64,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Create or migrate the database, then exit.
    Migrate,
}

/// One daemon or migration per database at a time.
fn lock(db_path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(db_path.with_extension("daemon.lock"))?;
    file.try_lock()
        .context("another factory-relay-pull is using this database")?;
    Ok(file)
}

fn key_path(args: &Args) -> Result<PathBuf> {
    if let Some(path) = &args.key_file {
        return Ok(path.clone());
    }
    let directory = std::env::var_os("CREDENTIALS_DIRECTORY").context(
        "CREDENTIALS_DIRECTORY is not set; run under systemd with LoadCredential=relay-pull-ed25519: or pass --key-file",
    )?;
    Ok(PathBuf::from(directory).join("relay-pull-ed25519"))
}

#[tokio::main]
async fn main() -> Result<()> {
    // No build.rs, so no inputs fingerprint: the release identity alone.
    shared::exit_if_build_info("");
    tracing_subscriber::fmt()
        .with_ansi(std::io::stderr().is_terminal())
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "factory_relay_pull=info".into()),
        )
        .init();
    let args = Args::parse();
    ensure!(
        args.listen.ip().is_loopback(),
        "--listen must be a loopback address"
    );
    ensure!(args.interval_secs > 0, "--interval-secs must be positive");
    let _lock = lock(&args.db_path)?;
    if matches!(args.command, Some(Command::Migrate)) {
        let store = Store::open(args.db_path, true).await?;
        store.0.close().await?;
        return Ok(());
    }
    let timing = Timing {
        interval: Duration::from_secs(args.interval_secs),
        ..Timing::default()
    };
    let signer = Signer::load(&key_path(&args)?)?;
    let relay = Relay::new(&args.relay_url, signer, timing.clone())?;
    std::fs::create_dir_all(&args.media_dir)
        .with_context(|| format!("create {}", args.media_dir.display()))?;
    let store = Arc::new(Store::open(args.db_path, false).await?);
    let status = Arc::new(Mutex::new(Status::default()));
    let listener = tokio::net::TcpListener::bind(args.listen).await?;
    let router = api::router(Arc::new(api::Api {
        store: store.clone(),
        status: status.clone(),
        media_root: args.media_dir.clone(),
    }));
    let shutdown = CancellationToken::new();
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let signal = shutdown.clone();
    tokio::spawn(async move {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = tokio::signal::ctrl_c() => {}
        }
        signal.cancel();
    });
    let server_shutdown = shutdown.clone();
    let server = tokio::spawn(async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(async move { server_shutdown.cancelled().await })
            .await
    });
    let puller = Puller {
        relay,
        store: store.clone(),
        media_root: args.media_dir,
        status,
    };
    run(puller, timing, shutdown.clone()).await;
    shutdown.cancel();
    server.await??;
    store.0.close().await?;
    Ok(())
}
