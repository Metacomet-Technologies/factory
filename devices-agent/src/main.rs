use anyhow::{Context, Result};
use clap::Parser;
use factory_devices_agent::{
    Collector, Queue, Sources, Timing, Token, Uploader, capabilities, local_checks, locally_valid,
    new_session_id, now_ms, queue, run,
};
use std::{io::IsTerminal, path::PathBuf, time::Duration};
use tokio_util::sync::CancellationToken;
use tracing::info;

/// Telemetry agent for factory-console with a durable local queue (docs/devices-ingest.md).
#[derive(Parser)]
#[command(version)]
struct Args {
    /// factory-api base URL, for example https://factory-gpu.bearded-pompano.ts.net
    #[arg(long, required_unless_present = "discover")]
    api: Option<String>,
    /// Filesystem root for /proc, /sys and published status files (fixtures only).
    #[arg(long, default_value = "/")]
    root: PathBuf,
    /// Print this host's capability table from two samples and exit. No token, no upload.
    #[arg(long)]
    discover: bool,
    /// SQLite sample queue. Default: queue.db in systemd's $STATE_DIRECTORY
    /// (StateDirectory=factory-devices-agent, so /var/lib/factory-devices-agent).
    #[arg(long, env = "FACTORY_DEVICES_QUEUE")]
    queue: Option<PathBuf>,
    /// Queue size cap in bytes. Over it, the oldest unsent samples are dropped first.
    #[arg(long, env = "FACTORY_DEVICES_QUEUE_MAX_BYTES", default_value_t = queue::DEFAULT_MAX_BYTES)]
    queue_max_bytes: u64,
}

fn queue_path(flag: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(path) = flag {
        return Ok(path);
    }
    let state = std::env::var_os("STATE_DIRECTORY").context(
        "no queue path: pass --queue or run under systemd with StateDirectory=factory-devices-agent",
    )?;
    // systemd separates several state directories with ':'; the first is ours.
    let first = state
        .to_string_lossy()
        .split(':')
        .next()
        .unwrap_or_default()
        .to_string();
    anyhow::ensure!(!first.is_empty(), "STATE_DIRECTORY is empty");
    Ok(PathBuf::from(first).join("queue.db"))
}

/// The token comes only from systemd `LoadCredential=token:...`.
fn load_token() -> Result<Token> {
    let directory = std::env::var_os("CREDENTIALS_DIRECTORY").context(
        "CREDENTIALS_DIRECTORY is not set; run under systemd with LoadCredential=token:",
    )?;
    let text = std::fs::read_to_string(PathBuf::from(directory).join("token"))
        .context("credential `token` is not readable")?;
    Token::parse(&text).context("credential `token` is not an fdv1_ token")
}

fn discover(root: PathBuf) -> Result<()> {
    let mut collector = Collector::new(Sources::host(root), new_session_id()?);
    collector.sample(now_ms());
    std::thread::sleep(Duration::from_secs(1));
    let mut sample = collector.sample(now_ms());
    println!("source\tavailability\tdetail");
    for (path, availability, detail) in capabilities(&mut sample) {
        println!("{path}\t{availability:?}\t{}", detail.unwrap_or_default());
    }
    match locally_valid(&sample) {
        Ok(()) => println!("contract\tvalid\t"),
        Err((code, field)) => println!("contract\t{code}\t{}", field.unwrap_or_default()),
    }
    Ok(())
}

fn main() -> Result<()> {
    // No build.rs, so no inputs fingerprint (scripts/build-fingerprint.sh covers
    // meter, factory-api and kiosk only).
    shared::exit_if_build_info("unknown");
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(agent());
    // Collection may still be inside a blocking probe (a /sys read that never
    // returns). Dropping the runtime would wait for it, past systemd's 15 s
    // TimeoutStopSec. Wait 1 s at most, then exit and abandon it; process exit
    // ends those threads. run() has already cancelled uploads.
    runtime.shutdown_timeout(Duration::from_secs(1));
    result
}

async fn agent() -> Result<()> {
    tracing_subscriber::fmt()
        .with_ansi(std::io::stderr().is_terminal())
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "factory_devices_agent=info".into()),
        )
        .init();
    let args = Args::parse();
    if args.discover {
        return tokio::task::spawn_blocking(move || discover(args.root)).await?;
    }
    let api = args.api.expect("clap requires --api");
    let uploader = Uploader::new(&api, load_token()?, Timing::default())?;
    let path = queue_path(args.queue)?;
    let cap = args.queue_max_bytes;
    let queue = {
        let path = path.clone();
        tokio::task::spawn_blocking(move || {
            Queue::open(&path, cap).with_context(|| format!("queue {}", path.display()))
        })
        .await??
    };
    info!(queue = %path.display(), max_bytes = cap, "sample queue open");
    let collector = Collector::new(Sources::host(args.root), new_session_id()?);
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
    let summary = run(collector, uploader, queue, local_checks(), shutdown).await;
    info!(
        sampled = summary.sampled,
        accepted = summary.accepted,
        backfilled = summary.backfilled,
        rejected = summary.rejected,
        store_failed = summary.store_failed,
        evicted = summary.evicted,
        pending = summary.pending,
        "agent stopped; unsent samples stay in the queue for the next start"
    );
    anyhow::ensure!(!summary.collector_failed, "collector failed");
    Ok(())
}
