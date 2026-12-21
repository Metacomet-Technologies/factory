use anyhow::{Context, Result};
use clap::Parser;
use factory_relay_dispatch::{Config, Dispatcher};
use std::{io::IsTerminal, path::PathBuf};
use tokio_util::sync::CancellationToken;

#[derive(Parser)]
#[command(version)]
struct Args {
    #[arg(
        long,
        env = "FACTORY_RELAY_DISPATCH_CONFIG",
        default_value = "/etc/factory-relay-dispatch/routes.toml"
    )]
    config: PathBuf,
    #[arg(long, env = "FACTORY_RELAY_DISPATCH_SOCKET")]
    socket: Option<PathBuf>,
}

#[tokio::main]
async fn main() -> Result<()> {
    shared::exit_if_build_info("");
    tracing_subscriber::fmt()
        .with_ansi(std::io::stderr().is_terminal())
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "factory_relay_dispatch=info".into()),
        )
        .init();
    let args = Args::parse();
    let mut config = Config::load(&args.config)?;
    if let Some(socket) = args.socket {
        config.dispatch.socket = socket;
    }
    config.validate()?;
    let listener = tokio::net::TcpListener::bind(config.dispatch.healthz_addr).await?;
    // Missing credentials make routes unconfigured, not a startup failure.
    let credentials = std::env::var_os("CREDENTIALS_DIRECTORY")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/nonexistent/factory-relay-dispatch"));
    let dispatcher = Dispatcher::new(config, &credentials)?;
    let shutdown = CancellationToken::new();
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .context("install SIGTERM handler")?;
    let signal = shutdown.clone();
    tokio::spawn(async move {
        tokio::select! {
            _ = terminate.recv() => {},
            _ = tokio::signal::ctrl_c() => {},
        }
        signal.cancel();
    });
    let server_shutdown = shutdown.clone();
    let router = dispatcher.health_router();
    let mut server = tokio::spawn(async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(async move { server_shutdown.cancelled().await })
            .await
    });
    tokio::select! {
        biased;
        _ = shutdown.cancelled() => {},
        _ = dispatcher.run(shutdown.clone()) => {},
        result = &mut server => { result??; anyhow::bail!("health server stopped"); }
    }
    shutdown.cancel();
    server.await??;
    Ok(())
}
