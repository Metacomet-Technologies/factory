use anyhow::{Context, Result};
use clap::Parser;
use factory_devices_agent::{
    Collector, Queue, Sources, Timing, Token, Uploader, capabilities, local_checks, locally_valid,
    new_session_id, now_ms, queue, run,
};
use std::{io::IsTerminal, path::PathBuf, time::Duration};
use tokio_util::sync::CancellationToken;
use tracing::info;

/// Telemetry agent for factory-console and factory-mac with a durable local queue
/// (docs/devices-ingest.md).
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
    /// Token file, for launchd (macOS) which has no credentials directory. It must be a
    /// regular file owned by this process's user with no group or other access (0600).
    /// Default: the systemd credential `token`.
    #[arg(long, env = "FACTORY_DEVICES_TOKEN_FILE")]
    token_file: Option<PathBuf>,
    /// macOS: the user whose Xcode DerivedData, simulators, GitHub runner and crash
    /// reports are read, and whose caches the offline cleanup may clear.
    #[arg(long)]
    ci_user: Option<String>,
}

fn queue_path(flag: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(path) = flag {
        return Ok(path);
    }
    let state = std::env::var_os("STATE_DIRECTORY").context(
        "no queue path: pass --queue, or run under systemd with StateDirectory=factory-devices-agent",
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

/// The token comes from `--token-file` (launchd) or systemd `LoadCredential=token:...`.
fn load_token(file: Option<PathBuf>) -> Result<Token> {
    if let Some(path) = file {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let meta = std::fs::symlink_metadata(&path)
            .with_context(|| format!("token file {} is not readable", path.display()))?;
        anyhow::ensure!(
            meta.is_file(),
            "token file {} is not a regular file",
            path.display()
        );
        anyhow::ensure!(
            meta.uid() == unsafe { libc::geteuid() } && meta.permissions().mode() & 0o077 == 0,
            "token file {} must be owned by this user with mode 0600",
            path.display()
        );
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("token file {} is not readable", path.display()))?;
        return Token::parse(&text).context("the token file does not hold an fdv1_ token");
    }
    let directory = std::env::var_os("CREDENTIALS_DIRECTORY").context(
        "CREDENTIALS_DIRECTORY is not set; run under systemd with LoadCredential=token:",
    )?;
    let text = std::fs::read_to_string(PathBuf::from(directory).join("token"))
        .context("credential `token` is not readable")?;
    Token::parse(&text).context("credential `token` is not an fdv1_ token")
}

fn sources(root: PathBuf, ci_user: Option<String>) -> Result<Sources> {
    #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
    let mut sources = Sources::host(root);
    #[cfg(target_os = "macos")]
    {
        sources.mac = Some(factory_devices_agent::macos::Mac::host(ci_user));
    }
    #[cfg(not(target_os = "macos"))]
    anyhow::ensure!(ci_user.is_none(), "--ci-user is for macOS only");
    Ok(sources)
}

fn discover(root: PathBuf, ci_user: Option<String>) -> Result<()> {
    let sources = sources(root, ci_user)?;
    // macOS slow readings (powermetrics, diskutil, softwareupdate, DerivedData size)
    // start in the background: wait for their first pass.
    if let Some(slow) = sources.mac.as_ref().map(|mac| mac.slow.clone()) {
        let started = std::time::Instant::now();
        while !slow.lock().expect("slow lock").ready()
            && started.elapsed() < Duration::from_secs(180)
        {
            std::thread::sleep(Duration::from_millis(500));
        }
    }
    let mut collector = Collector::new(sources, new_session_id()?);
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
        return tokio::task::spawn_blocking(move || discover(args.root, args.ci_user)).await?;
    }
    let api = args.api.expect("clap requires --api");
    let uploader = Uploader::new(&api, load_token(args.token_file)?, Timing::default())?;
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
    #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
    let mut checks = local_checks();
    #[cfg(target_os = "macos")]
    checks.push(Box::new(factory_devices_agent::macos::CacheCleanup::host(
        args.ci_user.clone(),
    )));
    let collector = Collector::new(sources(args.root, args.ci_user)?, new_session_id()?);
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
    let summary = run(collector, uploader, queue, checks, shutdown).await;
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
