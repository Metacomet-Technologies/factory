use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand};
use factory_db::Scope;
use factory_relay_pull::{
    Puller, Relay, Status, Timing, api, dispatch, jwt::Signer, now_ms, run, store::Store,
};
use serde_json::json;
use std::{
    fs::{File, OpenOptions},
    io::IsTerminal,
    net::SocketAddr,
    os::unix::fs::{FileTypeExt, OpenOptionsExt, PermissionsExt},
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
    /// The dispatch API's Unix socket (mode 0660).
    #[arg(
        long,
        env = "RELAY_PULL_DISPATCH_SOCKET",
        default_value = "/run/factory-relay-pull/dispatch.sock"
    )]
    dispatch_socket: PathBuf,
    /// Group given the socket, by name or gid; the daemon must be a member.
    /// Empty: keep the daemon's own group.
    #[arg(
        long,
        env = "RELAY_PULL_SOCKET_GROUP",
        default_value = "factory-agents"
    )]
    socket_group: String,
    /// Claims per event before it is dead-lettered.
    #[arg(long, env = "RELAY_PULL_DISPATCH_MAX_ATTEMPTS", default_value_t = dispatch::Policy::default().max_attempts)]
    dispatch_max_attempts: i64,
    /// First retry delay after a nack; doubles per attempt.
    #[arg(long, env = "RELAY_PULL_DISPATCH_BASE_MS", default_value_t = dispatch::Policy::default().base_ms)]
    dispatch_base_ms: i64,
    #[arg(long, env = "RELAY_PULL_DISPATCH_CAP_MS", default_value_t = dispatch::Policy::default().cap_ms)]
    dispatch_cap_ms: i64,
    /// Lease when a claim names none.
    #[arg(long, env = "RELAY_PULL_DISPATCH_LEASE_MS", default_value_t = dispatch::Policy::default().lease_ms)]
    dispatch_lease_ms: i64,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Create or migrate the database, then exit.
    Migrate,
    /// Dead letters and re-dispatch.
    Dlq {
        #[command(subcommand)]
        command: Dlq,
    },
    /// Rewind the pull cursor; the daemon refetches from there (no event is
    /// dispatched twice; rows from before migration 002 gain dedup keys).
    Resync {
        #[arg(long)]
        from_id: i64,
    },
    /// Print the cursor, event counts and dispatch queue as JSON.
    Stats,
}

#[derive(Subcommand)]
enum Dlq {
    /// Dead letters, oldest relay id first.
    List {
        #[arg(long)]
        json: bool,
    },
    /// Dead letters back to pending with fresh attempts. One whose media
    /// failed is replayed through the daemon's socket, which fetches it first.
    Replay {
        #[arg(required_unless_present = "all", conflicts_with = "all")]
        ids: Vec<i64>,
        #[arg(long)]
        all: bool,
    },
    /// Done events from --from-id on back to pending, to dispatch them again.
    Requeue {
        #[arg(long)]
        from_id: i64,
        /// Without it, only count them.
        #[arg(long)]
        force: bool,
    },
    /// Delete dead letters older than --older-than (such as 30d, 12h): only
    /// ones replayed at least once, unless --confirm.
    Purge {
        #[arg(long)]
        older_than: String,
        #[arg(long)]
        confirm: bool,
    },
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

/// "30d", "12h", "90m" or "45s" in milliseconds.
fn duration_ms(text: &str) -> Result<i64> {
    let (number, unit) = text.split_at(text.len().saturating_sub(1));
    let scale = match unit {
        "d" => 86_400_000,
        "h" => 3_600_000,
        "m" => 60_000,
        "s" => 1000,
        _ => bail!("duration must end in d, h, m or s: {text}"),
    };
    let number: i64 = number
        .parse()
        .ok()
        .filter(|n| *n > 0)
        .with_context(|| format!("duration must be a positive number: {text}"))?;
    number.checked_mul(scale).context("duration too long")
}

/// A group id by number or by name from /etc/group.
fn group_id(group: &str) -> Result<u32> {
    if let Ok(gid) = group.parse() {
        return Ok(gid);
    }
    let groups = std::fs::read_to_string("/etc/group")?;
    groups
        .lines()
        .find_map(|line| {
            let fields: Vec<&str> = line.split(':').collect();
            (fields.len() >= 3 && fields[0] == group).then(|| fields[2].parse().ok())?
        })
        .with_context(|| format!("group {group} not found in /etc/group"))
}

/// Bind the dispatch socket: replace a stale socket, mode 0660, the group.
fn bind_socket(path: &Path, group: &str) -> Result<tokio::net::UnixListener> {
    if let Ok(metadata) = std::fs::symlink_metadata(path) {
        ensure!(
            metadata.file_type().is_socket(),
            "{} exists and is not a socket",
            path.display()
        );
        std::fs::remove_file(path)?;
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let listener =
        tokio::net::UnixListener::bind(path).with_context(|| format!("bind {}", path.display()))?;
    if !group.is_empty() {
        std::os::unix::fs::chown(path, None, Some(group_id(group)?))
            .with_context(|| format!("give {} to group {group}", path.display()))?;
    }
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o660))?;
    Ok(listener)
}

async fn dlq(args: &Args, store: &Store, command: &Dlq) -> Result<()> {
    let now = now_ms();
    match command {
        Dlq::List { json } => {
            let rows = dispatch::dead_letters(store).await?;
            if *json {
                println!("{}", serde_json::to_string_pretty(&rows)?);
            } else if rows.is_empty() {
                println!("No dead letters.");
            } else {
                for row in rows {
                    println!(
                        "{}\t{}/{}\tattempts={}\treplayed={}\tfailed_at_ms={}\t{}",
                        row.relay_id,
                        row.source,
                        row.event_type,
                        row.attempts,
                        row.replayed_count,
                        row.failed_at_ms.unwrap_or(0),
                        row.last_error.unwrap_or_default()
                    );
                }
            }
        }
        Dlq::Replay { ids, all } => {
            let dead: Vec<i64> = dispatch::dead_letters(store)
                .await?
                .into_iter()
                .map(|r| r.relay_id)
                .collect();
            let targets = if *all { dead.clone() } else { ids.clone() };
            let mut direct = Vec::new();
            let mut failed = false;
            for id in targets {
                if !dead.contains(&id) {
                    eprintln!("{id}: not a dead letter");
                    failed = true;
                } else if store.missing_media(&Scope::default(), id).await?.is_empty() {
                    direct.push(id);
                } else {
                    // Only the daemon holds the relay key to fetch the media.
                    let (status, body) = api::unix_request(
                        &args.dispatch_socket,
                        "POST",
                        &format!("/dlq/{id}/replay"),
                        None,
                    )
                    .await
                    .context("media replay goes through the daemon's socket")?;
                    if status == 200 {
                        println!("{id}: media fetched, pending");
                    } else {
                        eprintln!(
                            "{id}: {}",
                            body["error"].as_str().unwrap_or("replay failed")
                        );
                        failed = true;
                    }
                }
            }
            for id in dispatch::replay(store, direct, now).await? {
                println!("{id}: pending");
            }
            ensure!(!failed, "some dead letters were not replayed");
        }
        Dlq::Requeue { from_id, force } => {
            let count = dispatch::requeue(store, *from_id, *force, now).await?;
            if *force {
                println!("Requeued {count} done events from relay id {from_id}.");
            } else {
                println!(
                    "{count} done events from relay id {from_id} would be dispatched again; pass --force."
                );
            }
        }
        Dlq::Purge {
            older_than,
            confirm,
        } => {
            let (purged, kept) =
                dispatch::purge(store, now - duration_ms(older_than)?, *confirm).await?;
            println!("Purged {purged} dead letters.");
            if kept > 0 {
                println!(
                    "Kept {kept} never replayed; replay them first or pass --confirm to purge them."
                );
            }
        }
    }
    Ok(())
}

/// The CLI commands: open the database beside the running daemon (WAL).
async fn command(args: &Args, command: &Command) -> Result<()> {
    let store = Store::open(args.db_path.clone(), false).await?;
    let result = async {
        match command {
            Command::Migrate => unreachable!("migrate takes the daemon lock"),
            Command::Dlq { command } => dlq(args, &store, command).await,
            Command::Resync { from_id } => {
                let old = dispatch::resync(&store, *from_id, now_ms()).await?;
                println!(
                    "Cursor moved from {old} to {from_id}; the daemon refetches on its next cycle."
                );
                Ok(())
            }
            Command::Stats => {
                let (cursor, counts) = store.counts(&Scope::default()).await?;
                let queue = dispatch::counts(&store, now_ms()).await?;
                println!(
                    "{}",
                    serde_json::to_string_pretty(
                        &json!({"cursor": cursor, "counts": counts, "dispatch": queue})
                    )?
                );
                Ok(())
            }
        }
    }
    .await;
    store.0.close().await?;
    result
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
    let policy = dispatch::Policy {
        max_attempts: args.dispatch_max_attempts,
        base_ms: args.dispatch_base_ms,
        cap_ms: args.dispatch_cap_ms,
        lease_ms: args.dispatch_lease_ms,
    };
    ensure!(
        policy.max_attempts > 0
            && policy.base_ms > 0
            && policy.cap_ms >= policy.base_ms
            && (1000..=3_600_000).contains(&policy.lease_ms),
        "dispatch policy: attempts and base must be positive, cap >= base, lease 1000-3600000 ms"
    );
    if let Some(cli) = args
        .command
        .as_ref()
        .filter(|c| !matches!(c, Command::Migrate))
    {
        return command(&args, cli).await;
    }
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
    let relay = Arc::new(Relay::new(&args.relay_url, signer, timing.clone())?);
    std::fs::create_dir_all(&args.media_dir)
        .with_context(|| format!("create {}", args.media_dir.display()))?;
    let store = Arc::new(Store::open(args.db_path, false).await?);
    let status = Arc::new(Mutex::new(Status::default()));
    let listener = tokio::net::TcpListener::bind(args.listen).await?;
    let socket = bind_socket(&args.dispatch_socket, &args.socket_group)?;
    let socket_router = api::dispatch_router(Arc::new(api::DispatchApi {
        store: store.clone(),
        policy,
        relay: relay.clone(),
        media_root: args.media_dir.clone(),
    }));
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
    let socket_shutdown = shutdown.clone();
    let socket_server = tokio::spawn(async move {
        axum::serve(socket, socket_router)
            .with_graceful_shutdown(async move { socket_shutdown.cancelled().await })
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
    socket_server.await??;
    let _ = std::fs::remove_file(&args.dispatch_socket);
    store.0.close().await?;
    Ok(())
}
