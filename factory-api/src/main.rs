use clap::{Parser, Subcommand};
use factory_api::{
    AppState, alerts, devices, fleet, network, network_diagnosis, network_speed, router,
};
use std::{
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    time::Duration,
};

#[derive(Parser)]
struct Args {
    #[command(subcommand)]
    command: Option<Command>,
    #[arg(long, env = "FACTORY_API_LISTEN", default_value = "127.0.0.1:8080")]
    listen: SocketAddr,
    #[arg(long, env = "FACTORY_API_UPS_ADDR", default_value = "127.0.0.1:3493")]
    ups_addr: String,
    #[arg(long, env = "FACTORY_API_UPS_NAME", default_value = "cyberpower")]
    ups_name: String,
    #[arg(
        long,
        env = "FACTORY_API_METER_URL",
        default_value = "http://127.0.0.1:11434"
    )]
    meter_url: String,
    #[arg(
        long,
        env = "FACTORY_API_DB_PATH",
        default_value = "/var/lib/factory-api/requests.db"
    )]
    db_path: PathBuf,
    #[arg(
        long,
        env = "FACTORY_API_PRICING_DB_PATH",
        default_value = "/var/lib/factory-api/pricing.db"
    )]
    pricing_db_path: PathBuf,
    #[arg(long, env = "FACTORY_API_OPENROUTER_FEED_URL", default_value = pricing::OPENROUTER_URL, value_parser = pricing::feed_url)]
    openrouter_feed_url: String,
    #[arg(long, env = "FACTORY_API_LITELLM_FEED_URL", default_value = pricing::LITELLM_URL, value_parser = pricing::feed_url)]
    litellm_feed_url: String,
    #[arg(long, env = "FACTORY_API_DISABLE_PRICING_COLLECTOR", value_parser = clap::builder::BoolishValueParser::new(), action = clap::ArgAction::SetTrue)]
    disable_pricing_collector: bool,
    #[arg(long, env = "FACTORY_API_SERVICES_CONFIG")]
    services_config: Option<PathBuf>,
    #[arg(
        long,
        env = "FACTORY_API_STATIC_DIR",
        default_value = "/var/lib/factory-api/kiosk"
    )]
    static_dir: PathBuf,
    #[arg(
        long,
        env = "FACTORY_API_ALERTS_STATE",
        default_value = "/var/lib/factory-api/alerts.json"
    )]
    alerts_state: PathBuf,
    #[arg(long, env = "FACTORY_ALERTS_CHANNEL", default_value = alerts::DEFAULT_CHANNEL)]
    alerts_channel: String,
    #[arg(long, env = "FACTORY_ALERTS_SLACK_URL", default_value = alerts::DEFAULT_SLACK_URL, value_parser = alerts::slack_url)]
    alerts_slack_url: String,
    #[arg(long, env = "FACTORY_API_BACKUP_STATUS", default_value = alerts::DEFAULT_BACKUP_STATUS)]
    backup_status: PathBuf,
    #[arg(long, env = "FACTORY_API_DEPLOY_STATUS", default_value = alerts::DEFAULT_DEPLOY_STATUS)]
    deploy_status: PathBuf,
    /// factory-deploy's log of healthy component deploys, read for chart markers.
    #[arg(long, env = "FACTORY_API_DEPLOY_LOG", default_value = factory_api::deploys::DEFAULT_LOG)]
    deploy_log: PathBuf,
    /// Ollama itself, behind meter's proxy; the host collector times its /api/tags.
    #[arg(long, env = "FACTORY_API_OLLAMA_URL", default_value = factory_api::host::DEFAULT_OLLAMA_URL)]
    ollama_url: String,
    #[arg(long, env = "FACTORY_DEVICES_ROOT", default_value = "/")]
    devices_root: PathBuf,
    #[arg(long, env = "FACTORY_API_REBOOT_STATUS", default_value = devices::DEFAULT_REBOOT_STATUS)]
    reboot_status: PathBuf,
    /// Remote device credential hashes, reread when the file changes (docs/devices-ingest.md).
    #[arg(long, env = "FACTORY_API_DEVICE_TOKENS", default_value = factory_api::device_auth::DEFAULT_PATH)]
    device_tokens: PathBuf,
    #[arg(long, env = "FACTORY_API_NETWORK_WAN_TARGETS", value_delimiter = ',', default_value = network::DEFAULT_WAN_TARGETS)]
    network_wan_targets: Vec<IpAddr>,
    #[arg(long, env = "FACTORY_API_NETWORK_DNS_NAME", default_value = network::DEFAULT_DNS_NAME)]
    network_dns_name: String,
    #[arg(long, env = "FACTORY_API_NETWORK_TAILNET_TARGET", default_value = network::DEFAULT_TAILNET_TARGET)]
    network_tailnet_target: String,
    #[arg(long, env = "FACTORY_API_NETWORK_ROUTE_TABLE", default_value = network::DEFAULT_ROUTE_TABLE)]
    network_route_table: PathBuf,
    /// Comma-separated layer:loss/rtt/jitter overrides, e.g. wan:20/100/30 (see docs/network.md).
    #[arg(long, env = "FACTORY_API_NETWORK_THRESHOLDS", value_parser = network_diagnosis::Thresholds::parse)]
    network_thresholds: Option<network_diagnosis::Thresholds>,
    /// network:throughput_low opens when 3 consecutive ok tests fall below this in either direction.
    #[arg(long, env = "FACTORY_API_NETWORK_THROUGHPUT_LOW_MBPS", default_value_t = alerts::DEFAULT_THROUGHPUT_LOW_MBPS, value_parser = clap::value_parser!(u32).range(1..=100_000))]
    network_throughput_low_mbps: u32,
    #[arg(long, env = "FACTORY_API_NETWORK_SPEED_URL", default_value = network_speed::DEFAULT_URL, value_parser = network_speed::base_url)]
    network_speed_url: String,
    #[arg(long, env = "FACTORY_API_NETWORK_SPEED_INTERVAL_S", default_value_t = network_speed::DEFAULT_INTERVAL_S, value_parser = clap::value_parser!(u64).range(network_speed::MIN_INTERVAL_S..))]
    network_speed_interval_s: u64,
}

#[derive(Subcommand)]
enum Command {
    /// Offline migration after stopping the service and verifying a fresh backup.
    Migrate {
        #[arg(
            long,
            required_unless_present = "requests_db",
            conflicts_with = "requests_db"
        )]
        pricing_db: Option<PathBuf>,
        #[arg(long)]
        requests_db: Option<PathBuf>,
    },
    /// Post one Slack test alert plus a threaded reply, then exit.
    AlertTest,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    shared::exit_if_build_info(env!("FACTORY_INPUTS_FINGERPRINT"));
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "factory_api=info".into()),
        )
        .init();
    let args = Args::parse();
    let alerts_config = alerts::Config {
        state_path: Some(args.alerts_state.clone()),
        channel: args.alerts_channel.clone(),
        slack_url: args.alerts_slack_url.clone(),
        token: alerts::Token::from_credentials(
            std::env::var_os("CREDENTIALS_DIRECTORY")
                .map(PathBuf::from)
                .as_deref(),
        ),
        network_throughput_low_bps: i64::from(args.network_throughput_low_mbps) * 1_000_000,
    };
    if let Some(Command::AlertTest) = args.command {
        let ts = alerts::send_test(&alerts_config).await?;
        println!("posted Slack test alert ts={ts} with a threaded reply");
        return Ok(());
    }
    if let Some(Command::Migrate {
        requests_db: Some(path),
        ..
    }) = args.command
    {
        let mut db = rusqlite::Connection::open(&path)?;
        factory_db::settings::apply(&db, false, 65_536)?;
        factory_api::data::initialize(&mut db)?;
        let (requests, families): (i64, i64) = db.query_row(
            "SELECT (SELECT COUNT(*) FROM requests),(SELECT COUNT(*) FROM cost_backfill)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        println!(
            "requests user_version=6; replay resumes from sync_state; {requests} cached requests across {families} cost families"
        );
        // Batched, resumable rollup backfill; each batch commits with its checkpoint.
        let report = factory_api::rollups::backfill(&mut db)?;
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    if let Some(Command::Migrate {
        pricing_db: Some(pricing_db),
        ..
    }) = args.command
    {
        let report = pricing::migrate(&pricing_db)?;
        let db = rusqlite::Connection::open_with_flags(
            &pricing_db,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        let tables = db
            .prepare("SELECT name FROM sqlite_schema WHERE type='table' ORDER BY name")?
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        println!(
            "pricing user_version={}; tables: {}",
            report.to,
            tables.join(", ")
        );
        return Ok(());
    }
    let network = network::NetworkConfig::new(
        args.network_route_table,
        args.network_wan_targets,
        args.network_dns_name,
        args.network_tailnet_target,
    )?;
    let text = args
        .services_config
        .map(std::fs::read_to_string)
        .transpose()?;
    let mut config = fleet::Config::parse(text.as_deref().unwrap_or(fleet::DEFAULT_CONFIG))?;
    if text.is_none() {
        // Keep the embedded self-check correct when using a temporary listen port.
        for node in &mut config.nodes {
            if node.name == "factory-gpu" {
                for service in &mut node.services {
                    match service.name.as_str() {
                        "factory-api" => {
                            service.target =
                                format!("http://127.0.0.1:{}/v1/health", args.listen.port());
                        }
                        "kiosk-static" => {
                            service.target =
                                format!("http://127.0.0.1:{}/version.json", args.listen.port());
                        }
                        _ => {}
                    }
                }
            }
        }
    }
    tracing::info!(
        openrouter = %pricing::feed_url_for_log(&args.openrouter_feed_url),
        litellm = %pricing::feed_url_for_log(&args.litellm_feed_url),
        collector_disabled = args.disable_pricing_collector,
        "pricing feeds"
    );
    let mut state =
        AppState::new(args.meter_url, args.db_path, args.pricing_db_path, config).await?;
    state.static_dir = args.static_dir;
    state.ups_addr = args.ups_addr;
    state.ups_name = args.ups_name;
    state.pricing_sources = [args.openrouter_feed_url, args.litellm_feed_url];
    state.disable_pricing_collector = args.disable_pricing_collector;
    state.backup_status = args.backup_status;
    state.deploy_status = args.deploy_status;
    state.deploy_log = args.deploy_log;
    state.devices_root = args.devices_root;
    state.ollama_url = args.ollama_url.trim_end_matches('/').into();
    state.reboot_status = args.reboot_status;
    state.remote = std::sync::Arc::new(factory_api::devices_ingest::Registry::new(
        factory_api::device_auth::Tokens::new(args.device_tokens),
    ));
    if state.devices_root != std::path::Path::new("/") {
        if state.backup_status == std::path::Path::new(alerts::DEFAULT_BACKUP_STATUS) {
            state.backup_status = state
                .devices_root
                .join("var/lib/factory-backup-status/status.json");
        }
        if state.deploy_status == std::path::Path::new(alerts::DEFAULT_DEPLOY_STATUS) {
            state.deploy_status = state
                .devices_root
                .join(alerts::DEFAULT_DEPLOY_STATUS.trim_start_matches('/'));
        }
        if state.deploy_log == std::path::Path::new(factory_api::deploys::DEFAULT_LOG) {
            state.deploy_log = state
                .devices_root
                .join(factory_api::deploys::DEFAULT_LOG.trim_start_matches('/'));
        }
        if state.reboot_status == std::path::Path::new(devices::DEFAULT_REBOOT_STATUS) {
            state.reboot_status = state
                .devices_root
                .join(devices::DEFAULT_REBOOT_STATUS.trim_start_matches('/'));
        }
    }
    tracing::info!(
        url = %args.network_speed_url,
        interval_s = args.network_speed_interval_s,
        "network speed tests"
    );
    state.speed_test = Some(network_speed::SpeedConfig {
        base: args.network_speed_url,
        latency_target: network.wan[0],
        interval: Duration::from_secs(args.network_speed_interval_s),
        plan: network_speed::PLAN,
    });
    state.network = network.targets().into();
    state.network_thresholds = args.network_thresholds.unwrap_or_default();
    if alerts_config.token.is_some() {
        tracing::info!(channel = %alerts_config.channel, "alerts: Slack token loaded; posting enabled");
    } else {
        tracing::info!("alerts: Slack token absent; alerts are evaluated and logged, never posted");
    }
    state.alerts = std::sync::Arc::new(alerts::Alerting::new(alerts_config));
    state.check_clock().await;
    // Before any collector adds a sample, so the charts resume where they stopped.
    state.load_series().await;
    let listener = tokio::net::TcpListener::bind(args.listen).await?;
    let tasks = state.start_collectors();
    tracing::info!(listen=%args.listen, "factory-api listening");
    let shutdown = state.shutdown.clone();
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let server = axum::serve(
        listener,
        router(state.clone()).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown.clone().cancelled_owned());
    let server = std::future::IntoFuture::into_future(server);
    tokio::pin!(server);
    let finished = tokio::select! {
        result = &mut server => { result?; true }
        _ = tokio::signal::ctrl_c() => false,
        _ = terminate.recv() => false,
    };
    shutdown.cancel();
    let deadline = tokio::time::Instant::now() + Duration::from_millis(4900);
    for task in tasks {
        task.abort();
        let _ = task.await;
    }
    if !finished
        && tokio::time::timeout(Duration::from_secs(4), &mut server)
            .await
            .is_err()
    {
        tracing::warn!("HTTP drain deadline reached");
    }
    tokio::time::timeout_at(deadline, state.db.close()).await??;
    tracing::info!("database pool closed; shutdown complete");
    Ok(())
}
