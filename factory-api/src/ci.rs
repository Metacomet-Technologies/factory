//! GitHub Actions CI for the kiosk's /ci page (docs/ci.md).
//!
//! factory-api never holds GitHub credentials. The root timer `factory-ci.timer` on
//! factory-gpu runs `deploy/devices/ci-snapshot.py` once a minute: it reads GitHub with
//! the factory-runners app and publishes `var/lib/factory-devices/ci.json`. A background
//! task reads that file, keeps the latest snapshot in memory and records jobs and queue
//! samples in `ci.db`, so history and computed usage survive restarts. Requests only
//! read memory and `ci.db`. Everything here is display only except `ci:stuck_queue`.
use crate::host::{RunnerState, RunnerStatus};
use anyhow::Result;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, io, path::Path};
use utoipa::ToSchema;

/// Relative to `FACTORY_DEVICES_ROOT`.
pub const SNAPSHOT: &str = "var/lib/factory-devices/ci.json";
/// The collector's timer interval.
pub const INTERVAL_MS: i64 = 60_000;
/// Three missed collector runs.
pub const STALE_MS: i64 = 3 * INTERVAL_MS;
/// A queued job waits this long before the snapshot calls it stuck.
pub const STUCK_MS: i64 = 15 * 60_000;
const READ_CAP: usize = 8 * 1_048_576;
const DAY_MS: i64 = 86_400_000;
const JOB_RETENTION_MS: i64 = 400 * DAY_MS;
const SAMPLE_RETENTION_MS: i64 = 30 * DAY_MS;
const RETENTION_BATCH: i64 = 2_000;

pub const SCHEMA_SQL: &str = include_str!("ci_schema.sql");

/// Whether a part of the CI snapshot could be read, and why not.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CiAvailability {
    Available,
    /// Some repositories are readable, others are not (see `missing_permission`).
    Partial,
    /// GitHub refused the read: `missing_permission` names what the app needs.
    Blocked,
    Error,
    /// GitHub's rate limit: the collector backs off and republishes its last reading.
    RateLimited,
    /// Skipped this poll to stay within the request budget; the last reading stands.
    Deferred,
    /// The GitHub App credentials are not installed on factory-gpu.
    NotConfigured,
    Unsupported,
    /// No snapshot yet: the collector timer is not installed or has not run.
    NotPublished,
    PermissionDenied,
    /// The newest snapshot is older than three collector intervals.
    Stale,
    #[default]
    #[serde(other)]
    Unknown,
}

/// A section's availability and, when GitHub refuses it, the permission it needs.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct CiSection {
    pub availability: CiAvailability,
    /// The GitHub App permission or installation access that would unblock it.
    pub missing_permission: Option<String>,
    /// GitHub's answer, verbatim (status, message and accepted permissions).
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct CiAuth {
    pub availability: CiAvailability,
    pub detail: Option<String>,
    /// The installation token's permissions, as GitHub granted them this poll.
    pub permissions: BTreeMap<String, String>,
    /// `all` or `selected`.
    pub repository_selection: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct CiInstallation {
    pub availability: CiAvailability,
    pub repository_selection: Option<String>,
    /// Repositories the installation can read.
    pub repos: Vec<String>,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct CiRate {
    pub limit: Option<i64>,
    pub remaining: Option<i64>,
    pub used: Option<i64>,
    pub reset_ms: Option<i64>,
    /// Requests GitHub counted in the collector's last hour (304s are free).
    pub requests_last_hour: Option<i64>,
    pub requests_this_poll: Option<i64>,
    pub not_modified_this_poll: Option<i64>,
    pub budget_per_hour: Option<i64>,
    pub backoff_until_ms: Option<i64>,
    pub backoff_reason: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct CiCurrentJob {
    pub repo: Option<String>,
    pub workflow: Option<String>,
    pub job: Option<String>,
    pub run_id: Option<i64>,
    pub url: Option<String>,
    pub started_ms: Option<i64>,
}

/// A self-hosted runner: organization-wide, or a repository's own.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct CiRunner {
    pub id: Option<i64>,
    pub name: String,
    pub os: Option<String>,
    /// `online` or `offline`.
    pub status: Option<String>,
    pub busy: bool,
    pub labels: Vec<String>,
    pub group_id: Option<i64>,
    pub group: Option<String>,
    /// `org` or `repo`.
    pub scope: Option<String>,
    /// For a repository runner, its repository.
    pub repo: Option<String>,
    pub ephemeral: bool,
    /// The factory host it belongs to: `factory-linux` (also every ephemeral
    /// `factory-linux-<timestamp>-<hex>`), `factory-mac` or `black-mac`.
    pub local_runner: Option<String>,
    pub version: Option<String>,
    /// For a busy runner, the in-progress job it runs, matched by runner name.
    pub current_job: Option<CiCurrentJob>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct CiRunnerGroup {
    pub id: Option<i64>,
    pub name: Option<String>,
    /// `all`, `selected` or `private`.
    pub visibility: Option<String>,
    pub default: bool,
    pub allows_public_repositories: bool,
    pub restricted_to_workflows: bool,
    pub selected_workflows: Vec<String>,
    /// The repositories of a `selected` group; null when it is `all` or unreadable.
    pub repos: Option<Vec<String>>,
    pub repos_detail: Option<String>,
    pub runner_names: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct CiRunners {
    #[serde(flatten)]
    pub section: CiSection,
    pub items: Vec<CiRunner>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct CiRunnerGroups {
    #[serde(flatten)]
    pub section: CiSection,
    pub items: Vec<CiRunnerGroup>,
}

/// A queued or running job and who could take it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct CiQueuedJob {
    pub id: i64,
    pub run_id: i64,
    pub repo: String,
    pub workflow: Option<String>,
    pub name: Option<String>,
    /// `queued`, `in_progress`, `waiting`, `pending` or `requested`.
    pub status: String,
    /// The requested `runs-on` labels.
    pub labels: Vec<String>,
    pub runner_name: Option<String>,
    pub runner_group: Option<String>,
    /// `self_hosted`, `github_hosted`, `blacksmith` or `unknown`.
    pub runner_kind: String,
    pub created_ms: Option<i64>,
    pub started_ms: Option<i64>,
    /// Queued: time waited so far, as of `observed_at_ms`. Running: time it waited.
    pub wait_ms: i64,
    /// Self-hosted runners whose labels and group access match.
    pub candidates: Vec<String>,
    pub candidate_groups: Vec<String>,
    pub idle_candidates: Vec<String>,
    /// Queued over 15 min while a matching self-hosted runner is online and idle.
    pub stuck: bool,
    /// Queued over 15 min with no matching self-hosted runner online.
    pub no_runner: bool,
    pub url: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct CiQueue {
    #[serde(flatten)]
    pub section: CiSection,
    pub items: Vec<CiQueuedJob>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct CiRun {
    pub id: i64,
    pub repo: String,
    pub workflow: Option<String>,
    pub path: Option<String>,
    pub title: Option<String>,
    pub event: Option<String>,
    pub status: Option<String>,
    pub conclusion: Option<String>,
    pub branch: Option<String>,
    pub sha: Option<String>,
    pub url: Option<String>,
    pub attempt: Option<i64>,
    pub created_ms: Option<i64>,
    pub started_ms: Option<i64>,
    pub updated_ms: Option<i64>,
    /// Completed runs: from run start to the latest job completion of the latest attempt;
    /// null while running or when its jobs are not known.
    pub duration_ms: Option<i64>,
    /// `self_hosted`, `github_hosted`, `blacksmith`, `mixed`, or null before jobs are known.
    pub runner_kind: Option<String>,
    pub jobs_detail: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct CiJob {
    pub id: i64,
    pub run_id: i64,
    pub repo: String,
    pub workflow: Option<String>,
    pub name: Option<String>,
    pub status: String,
    pub conclusion: Option<String>,
    pub labels: Vec<String>,
    pub runner_name: Option<String>,
    pub runner_group: Option<String>,
    pub runner_kind: String,
    pub local_runner: Option<String>,
    pub created_ms: Option<i64>,
    pub started_ms: Option<i64>,
    pub completed_ms: Option<i64>,
    pub url: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct CiVariables {
    #[serde(flatten)]
    pub section: CiSection,
    pub linux_runner: Option<String>,
    pub mac_runner: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct CiRepoPermissions {
    #[serde(flatten)]
    pub section: CiSection,
    pub enabled: Option<bool>,
    /// `all`, `local_only` or `selected`.
    pub allowed_actions: Option<String>,
    pub sha_pinning_required: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct CiRepoStats {
    /// Runs shown (at most 10).
    pub runs: i64,
    /// Successes over decided (success, failure, timed out, startup failure) completed runs.
    pub success_rate: Option<f64>,
    pub avg_duration_ms: Option<i64>,
}

/// Where one family of jobs (Linux or Mac) goes.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct CiRoute {
    /// The LINUX_RUNNER or MAC_RUNNER repository variable, verbatim.
    pub variable: Option<String>,
    /// `factory-linux`, `factory-mac`, `black-mac`, `github_hosted` or `other`.
    pub variable_target: Option<String>,
    /// Targets recent completed jobs ran on.
    pub observed: Vec<String>,
    pub latest: Option<String>,
    /// The variable's target, else the latest observed one.
    pub target: Option<String>,
    /// The variable names one target but recent jobs ran on another.
    pub mismatch: bool,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct CiRouting {
    pub linux: CiRoute,
    pub mac: CiRoute,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct CiRepo {
    pub name: String,
    pub private: bool,
    /// The factory-runners app is installed on it.
    pub installed: bool,
    /// Runner groups whose repository access includes it.
    pub groups: Vec<String>,
    pub runs: CiSection,
    pub variables: CiVariables,
    pub actions_permissions: CiRepoPermissions,
    /// Repository-level self-hosted runners (listed in `runners`).
    pub runners: CiSection,
    pub stats: CiRepoStats,
    pub routing: CiRouting,
    /// Filled by factory-api from the snapshot's jobs.
    pub placement: CiPlacement,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct CiBillingItem {
    pub sku: String,
    pub unit: Option<String>,
    pub quantity: f64,
    pub gross_usd: f64,
    /// Included minutes and other discounts.
    pub discount_usd: f64,
    pub net_usd: f64,
}

/// GitHub's billing usage report for Actions this month.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct CiBilling {
    #[serde(flatten)]
    pub section: CiSection,
    /// `YYYY-MM`.
    pub period: Option<String>,
    pub items: Vec<CiBillingItem>,
}

/// One factory-gpu runner unit: systemd from the collector, status from host monitoring.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct CiUnit {
    pub unit: String,
    pub availability: CiAvailability,
    pub active_state: Option<String>,
    pub sub_state: Option<String>,
    /// When the unit last became active.
    pub since_ms: Option<i64>,
    /// systemd's NRestarts since the unit was last started by hand.
    pub n_restarts: Option<i64>,
    /// Automatic restarts in the last 15 min (host monitoring).
    pub restarts_15m: Option<u64>,
    /// Busy, idle, failing, standby or stopped (host monitoring).
    pub status: Option<RunnerStatus>,
    pub detail: Option<String>,
    /// A factory-gpu slot's job container limits: RUNNER_CPUS and RUNNER_MEMORY (`6g`).
    pub cpus: Option<String>,
    pub memory: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct CiPodmanDisk {
    pub total: Option<i64>,
    pub active: Option<i64>,
    pub bytes: Option<i64>,
    pub reclaimable_bytes: Option<i64>,
}

/// Rootless podman of the gha-runner user (the factory-linux job containers).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct CiPodman {
    pub availability: CiAvailability,
    pub detail: Option<String>,
    pub observed_at_ms: Option<i64>,
    /// `podman ps -a`.
    pub containers_total: Option<i64>,
    /// Containers labelled `factory-linux-runner=job`.
    pub job_containers: Option<i64>,
    pub running: Option<i64>,
    /// `podman system df` by type (`images`, `containers`, `volumes`), every 5 min.
    pub df: Option<BTreeMap<String, CiPodmanDisk>>,
    pub df_observed_at_ms: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct CiLocal {
    pub units: Vec<CiUnit>,
    pub podman: CiPodman,
    /// factory-mac's runner from its devices agent; null when the Mac is not enrolled.
    pub mac_runner: Option<crate::macos::GithubRunner>,
}

/// The factory-ci-fallback Worker's public `/status` (docs/ci-fallback.md), read by the
/// collector every poll; `state` and `check_failing` are judged by factory-api.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct CiFallback {
    /// Whether the collector could read `/status` this poll.
    pub availability: CiAvailability,
    pub detail: Option<String>,
    /// When the collector read `/status`.
    pub observed_at_ms: Option<i64>,
    /// The status URL the collector read, for links.
    pub url: Option<String>,
    /// `standby` (runners healthy, nothing moved), `active` (managed repositories run
    /// Linux jobs on GitHub-hosted runners), `dry_run` or `unknown` (unreadable or stale).
    pub state: String,
    /// The Worker's last check errored or is over 15 min old.
    pub check_failing: bool,
    pub dry_run: Option<bool>,
    /// `self-hosted` or `hosted`.
    pub mode: Option<String>,
    pub fallback_active: Option<bool>,
    pub last_check_at_ms: Option<i64>,
    /// factory-linux runners online and registered at the last check.
    pub last_check_online: Option<i64>,
    pub last_check_total: Option<i64>,
    pub last_check_error: Option<String>,
    pub last_flip_at_ms: Option<i64>,
    pub last_flip_to: Option<String>,
    /// Repositories whose LINUX_RUNNER the Worker manages.
    pub managed: Option<i64>,
    /// Managed repositories it switched to GitHub-hosted runners.
    pub switched_to_hosted: Option<i64>,
}

/// One place a job can run: a factory-gpu Linux slot, a Mac mini, or the black-mac overflow.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct CiSlot {
    /// `1`…`4` for factory-gpu, the runner name for a Mac.
    pub slot: String,
    /// `factory-linux`, `factory-mac` or `black-mac`.
    pub host: String,
    /// `busy`, `idle`, `offline`, or `standby` (black-mac not registered, its normal state).
    pub state: String,
    /// The registration GitHub lists for it now (an ephemeral name changes every job).
    pub runner_name: Option<String>,
    /// factory-gpu's systemd unit for the slot.
    pub unit: Option<String>,
    pub unit_active_state: Option<String>,
    pub current_job: Option<CiCurrentJob>,
    /// Why an offline slot is offline, in words.
    pub detail: Option<String>,
}

/// The runners as machines and slots: GitHub's list collapsed by slot, with stale offline
/// registrations of old ephemeral names left out of every count.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct CiFleet {
    /// False when the runner list could not be read this poll: every count is unknown.
    pub known: bool,
    /// factory-gpu's slots, one per `factory-linux-runner@N` unit.
    pub linux: Vec<CiSlot>,
    /// factory-mac's Mac minis.
    pub mac: Vec<CiSlot>,
    /// black-mac, registered only while every Mac mini is busy or offline.
    pub overflow: Vec<CiSlot>,
    pub linux_online: i64,
    pub linux_busy: i64,
    pub mac_online: i64,
    pub mac_busy: i64,
    /// Offline registrations of old ephemeral Linux names GitHub has not pruned yet.
    pub stale_registrations: i64,
    /// Since when fewer than every Linux slot has been online (alert after 15 min).
    pub linux_short_since_ms: Option<i64>,
    /// Since when no Mac mini has been online (alert after 15 min).
    pub mac_none_since_ms: Option<i64>,
}

/// A runner a job used, placed on a factory machine when it is one.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct CiRunnerRef {
    pub name: Option<String>,
    /// `factory-linux`, `factory-mac`, `black-mac`, or null for GitHub-hosted and others.
    pub host: Option<String>,
    pub slot: Option<String>,
    /// `self_hosted`, `github_hosted`, `blacksmith` or `unknown`.
    pub kind: String,
}

/// Where a job of the repository's latest run of a workflow ran.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct CiPlacementPart {
    pub workflow: Option<String>,
    pub job: Option<String>,
    /// `linux` (factory-gpu), `mac` (a Mac mini or black-mac), `github` or `other`.
    pub target: String,
}

/// Where a repository's jobs run now, from the latest run of each of its workflows.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct CiPlacement {
    /// `our_linux`, `our_mac`, `ours` (both), `github`, `mixed` or `unknown`.
    pub runs_on: String,
    pub parts: Vec<CiPlacementPart>,
    /// The fallback is active and this repository's LINUX_RUNNER is ubuntu-latest: it moved.
    pub fallback_switched: bool,
    pub last_run_id: Option<i64>,
    pub last_run_workflow: Option<String>,
    pub last_run_url: Option<String>,
    pub last_run_status: Option<String>,
    pub last_run_conclusion: Option<String>,
    pub last_run_created_ms: Option<i64>,
    pub last_run_runners: Vec<CiRunnerRef>,
}

/// What the collector publishes (`ci.json`, schema 1).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    pub schema: i64,
    pub org: Option<String>,
    pub observed_at_ms: i64,
    pub github_observed_at_ms: Option<i64>,
    pub duration_ms: Option<i64>,
    pub auth: CiAuth,
    pub rate: CiRate,
    pub installation: CiInstallation,
    pub runners: CiRunners,
    pub groups: CiRunnerGroups,
    pub queue: CiQueue,
    pub runs: Vec<CiRun>,
    pub jobs: Vec<CiJob>,
    pub repos: Vec<CiRepo>,
    pub billing: CiBilling,
    pub local: CiLocal,
    pub fallback: CiFallback,
    pub errors: Vec<String>,
}

/// Self-hosted, GitHub-hosted and Blacksmith job time, from job start to completion.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CiMinutes {
    pub jobs: i64,
    pub self_hosted_ms: i64,
    pub github_hosted_ms: i64,
    pub blacksmith_ms: i64,
    pub unknown_ms: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CiRepoMinutes {
    pub repo: String,
    #[serde(flatten)]
    pub minutes: CiMinutes,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CiUsageWindow {
    pub start_ms: i64,
    pub end_ms: i64,
    pub total: CiMinutes,
    pub repos: Vec<CiRepoMinutes>,
}

/// Job minutes computed from the jobs factory-api has recorded, not GitHub billing.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CiUsage {
    /// The earliest job start recorded: totals cover only jobs seen since then, and
    /// only repositories the app can read.
    pub history_since_ms: Option<i64>,
    /// The current calendar month (UTC).
    pub month: CiUsageWindow,
    pub last_30d: CiUsageWindow,
}

/// `GET /v1/ci`: every CI section in one read.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CiView {
    /// The snapshot itself: available, not_published, stale, permission_denied or error.
    pub availability: CiAvailability,
    pub detail: Option<String>,
    pub interval_ms: i64,
    pub org: Option<String>,
    /// When the collector last ran.
    pub observed_at_ms: Option<i64>,
    /// When GitHub was last read (older than `observed_at_ms` while backing off).
    pub github_observed_at_ms: Option<i64>,
    pub auth: CiAuth,
    pub rate: CiRate,
    pub installation: CiInstallation,
    pub runners: CiRunners,
    pub groups: CiRunnerGroups,
    pub queue: CiQueue,
    /// The last 10 runs per repository, newest first.
    pub runs: Vec<CiRun>,
    pub repos: Vec<CiRepo>,
    pub billing: CiBilling,
    /// Null when `ci.db` cannot be read.
    pub usage: Option<CiUsage>,
    pub usage_detail: Option<String>,
    pub local: CiLocal,
    /// The runners as factory machines and slots. Always sent; optional for older servers.
    #[schema(required = false)]
    pub fleet: CiFleet,
    /// The GitHub-hosted safety net for factory-linux. Always sent; optional for older servers.
    #[schema(required = false)]
    pub fallback: CiFallback,
    /// Collector errors this poll, verbatim.
    pub errors: Vec<String>,
}

/// One snapshot's queue counts.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CiSample {
    pub ts_ms: i64,
    pub runners_online: i64,
    pub runners_busy: i64,
    pub queued: i64,
    pub in_progress: i64,
    pub stuck: i64,
    pub no_runner: i64,
}

/// A job that ran on a factory host, for overlaying on its resource charts.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CiJobWindow {
    pub id: i64,
    pub repo: String,
    pub workflow: Option<String>,
    pub name: Option<String>,
    pub runner_name: Option<String>,
    /// `factory-linux`, `factory-mac` or `black-mac`.
    pub local_runner: String,
    pub conclusion: Option<String>,
    pub started_ms: i64,
    /// Null while it runs.
    pub completed_ms: Option<i64>,
}

/// `GET /v1/ci/history`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CiHistory {
    pub range: String,
    pub since_ms: i64,
    /// Oldest queue sample still stored (kept 30 days): how far back `samples` reach.
    pub oldest_sample_ms: Option<i64>,
    /// Queue and runner counts, at most 360 points (bucket maximums past 6 h).
    pub samples: Vec<CiSample>,
    pub job_windows: Vec<CiJobWindow>,
}

/// The newest file read: a snapshot, or why there is none.
#[derive(Debug, Clone)]
pub enum Read {
    Snapshot(Box<Snapshot>),
    Failed(CiAvailability, String),
}

pub fn read_snapshot(root: &Path) -> Read {
    match std::fs::read(root.join(SNAPSHOT)) {
        Ok(bytes) if bytes.len() > READ_CAP => {
            Read::Failed(CiAvailability::Error, "CI snapshot is too large".into())
        }
        Ok(bytes) => match serde_json::from_slice::<Snapshot>(&bytes) {
            Ok(snapshot) if snapshot.schema == 1 && snapshot.observed_at_ms > 0 => {
                Read::Snapshot(Box::new(snapshot))
            }
            Ok(_) => Read::Failed(
                CiAvailability::Error,
                "CI snapshot has an unknown schema".into(),
            ),
            Err(error) => Read::Failed(
                CiAvailability::Error,
                format!("CI snapshot is not valid: {error}"),
            ),
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => Read::Failed(
            CiAvailability::NotPublished,
            "CI snapshot not published; the devices component installs factory-ci.timer".into(),
        ),
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => Read::Failed(
            CiAvailability::PermissionDenied,
            "CI snapshot is not readable by factory-api".into(),
        ),
        Err(_) => Read::Failed(CiAvailability::Error, "CI snapshot read failed".into()),
    }
}

/// Fewer Linux slots online, or no Mac mini online, for this long opens an alert.
pub const SHORT_MS: i64 = 15 * 60_000;
/// The fallback Worker checks every 5 min; a check older than this is failing.
pub const FALLBACK_CHECK_STALE_MS: i64 = 15 * 60_000;

/// The factory machine a runner name belongs to, and its slot: factory-gpu's Linux slots
/// (`factory-linux-s<N>-<timestamp>-<hex>`; the older `factory-linux` and
/// `factory-linux-<timestamp>-<hex>` names have no slot), factory-mac's Mac minis
/// (`mac-mini*`, `factory-mac*`) and the black-mac overflow runner. The collector's
/// `local_runner` follows the same names.
pub fn runner_host(name: &str) -> Option<(&'static str, Option<String>)> {
    if let Some(rest) = name.strip_prefix("factory-linux") {
        if rest.is_empty() {
            return Some(("factory-linux", None));
        }
        let rest = rest.strip_prefix('-')?;
        if let Some(numbered) = rest.strip_prefix('s') {
            let (slot, tail) = numbered.split_once('-')?;
            if !slot.is_empty() && slot.bytes().all(|b| b.is_ascii_digit()) && ephemeral_tail(tail)
            {
                return Some(("factory-linux", Some(slot.trim_start_matches('0').into())));
            }
            return None;
        }
        return ephemeral_tail(rest).then_some(("factory-linux", None));
    }
    if name.starts_with("black-mac") {
        return Some(("black-mac", Some("black-mac".into())));
    }
    if name.starts_with("mac-mini") || name.starts_with("factory-mac") {
        return Some(("factory-mac", Some(name.into())));
    }
    None
}

/// `<timestamp>-<hex>`: at least six digits, then at least four lowercase hex digits.
fn ephemeral_tail(tail: &str) -> bool {
    tail.split_once('-').is_some_and(|(stamp, hex)| {
        stamp.len() >= 6
            && stamp.bytes().all(|b| b.is_ascii_digit())
            && hex.len() >= 4
            && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
}

fn slot_state(runner: &CiRunner) -> &'static str {
    match (runner.status.as_deref() == Some("online"), runner.busy) {
        (true, true) => "busy",
        (true, false) => "idle",
        _ => "offline",
    }
}

/// GitHub's runner list as machines: one entry per factory-gpu slot (its
/// `factory-linux-runner@N` unit, or a slot number a registration names), the best
/// registration of each (busy, then idle); Mac minis by name; black-mac always listed, as
/// standby while unregistered or offline. Offline Linux registrations are stale: a slot's
/// state comes from its online registration, so they never count as offline runners.
pub fn fleet(snapshot: &Snapshot) -> CiFleet {
    let mut fleet = CiFleet {
        known: matches!(
            snapshot.runners.section.availability,
            CiAvailability::Available | CiAvailability::Partial
        ),
        ..Default::default()
    };
    let unit_slot = |unit: &str| {
        unit.strip_prefix("factory-linux-runner@")?
            .strip_suffix(".service")
            .filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            .map(|n| n.trim_start_matches('0').to_string())
    };
    let mut slots: BTreeMap<(usize, String), CiSlot> = BTreeMap::new();
    let key = |slot: &str| (slot.len(), slot.to_string());
    for unit in &snapshot.local.units {
        if let Some(slot) = unit_slot(&unit.unit) {
            slots.insert(
                key(&slot),
                CiSlot {
                    slot,
                    host: "factory-linux".into(),
                    state: "offline".into(),
                    unit: Some(unit.unit.clone()),
                    unit_active_state: unit.active_state.clone(),
                    ..Default::default()
                },
            );
        }
    }
    let rank = |state: &str| match state {
        "busy" => 2,
        "idle" => 1,
        _ => 0,
    };
    let mut overflow: Option<CiSlot> = None;
    for runner in &snapshot.runners.items {
        let Some((host, slot)) = runner_host(&runner.name) else {
            continue;
        };
        let state = slot_state(runner);
        let entry = CiSlot {
            slot: slot.clone().unwrap_or_else(|| runner.name.clone()),
            host: host.into(),
            state: state.into(),
            runner_name: Some(runner.name.clone()),
            current_job: runner.current_job.clone(),
            ..Default::default()
        };
        match host {
            "factory-linux" => {
                if state == "offline" {
                    fleet.stale_registrations += 1;
                    continue;
                }
                let held = slots.entry(key(&entry.slot)).or_insert_with(|| CiSlot {
                    slot: entry.slot.clone(),
                    host: host.into(),
                    state: "offline".into(),
                    ..Default::default()
                });
                if rank(state) > rank(&held.state) {
                    held.state = entry.state;
                    held.runner_name = entry.runner_name;
                    held.current_job = entry.current_job;
                }
            }
            "black-mac" => {
                if overflow
                    .as_ref()
                    .is_none_or(|held| rank(state) > rank(&held.state))
                {
                    overflow = Some(entry);
                }
            }
            _ => fleet.mac.push(entry),
        }
    }
    for slot in slots.values_mut() {
        if slot.state == "offline" {
            slot.detail = Some(match slot.unit_active_state.as_deref() {
                Some("active") => "service running, not registered with GitHub".into(),
                Some(state) => format!("service {state}"),
                None => "not registered with GitHub".into(),
            });
        }
    }
    fleet.linux = slots.into_values().collect();
    fleet.mac.sort_by(|a, b| a.slot.cmp(&b.slot));
    let mut overflow = overflow.unwrap_or_else(|| CiSlot {
        slot: "black-mac".into(),
        host: "black-mac".into(),
        ..Default::default()
    });
    if overflow.state == "offline" || overflow.state.is_empty() {
        overflow.state = "standby".into();
    }
    fleet.overflow = vec![overflow];
    let online = |slots: &[CiSlot]| slots.iter().filter(|s| s.state != "offline").count() as i64;
    let busy = |slots: &[CiSlot]| slots.iter().filter(|s| s.state == "busy").count() as i64;
    fleet.linux_online = online(&fleet.linux);
    fleet.linux_busy = busy(&fleet.linux);
    fleet.mac_online = online(&fleet.mac);
    fleet.mac_busy = busy(&fleet.mac);
    fleet
}

/// The fallback reading judged at `now`: unknown while unreadable or older than three
/// collector intervals; failing while the Worker's last check errored or is over 15 min old.
pub fn judge_fallback(read: &CiFallback, now: i64) -> CiFallback {
    let mut fallback = read.clone();
    let fresh = read.availability == CiAvailability::Available
        && read.observed_at_ms.is_some_and(|at| now - at <= STALE_MS);
    if !fresh {
        fallback.state = "unknown".into();
        fallback.check_failing = false;
        if read.availability == CiAvailability::Available {
            fallback.availability = CiAvailability::Stale;
        }
        return fallback;
    }
    fallback.check_failing = read.last_check_error.is_some()
        || read
            .last_check_at_ms
            .is_none_or(|at| now - at > FALLBACK_CHECK_STALE_MS);
    fallback.state = if read.fallback_active == Some(true) {
        "active"
    } else if read.dry_run == Some(true) {
        "dry_run"
    } else {
        "standby"
    }
    .into();
    fallback
}

fn job_target(runner_name: Option<&str>, kind: &str) -> &'static str {
    match runner_name.and_then(runner_host) {
        Some(("factory-linux", _)) => "linux",
        Some(_) => "mac",
        None if kind == "github_hosted" => "github",
        None => "other",
    }
}

/// Where a repository's jobs run now: the targets of the jobs in the latest run of each of
/// its workflows (skipped jobs and jobs never given a runner left out), so jobs from before
/// a repository moved to factory-linux no longer count.
fn placement(repo: &CiRepo, runs: &[CiRun], jobs: &[CiJob], fallback_active: bool) -> CiPlacement {
    let mut placement = CiPlacement {
        runs_on: "unknown".into(),
        fallback_switched: fallback_active
            && repo.variables.linux_runner.as_deref() == Some("ubuntu-latest"),
        ..Default::default()
    };
    let mut runs: Vec<&CiRun> = runs.iter().filter(|r| r.repo == repo.name).collect();
    runs.sort_by_key(|r| std::cmp::Reverse(r.created_ms.unwrap_or(0)));
    let ran = |run: &CiRun| {
        jobs.iter()
            .filter(move |j| {
                j.run_id == run.id
                    && j.runner_name.is_some()
                    && j.conclusion.as_deref() != Some("skipped")
            })
            .collect::<Vec<_>>()
    };
    if let Some(last) = runs.first() {
        placement.last_run_id = Some(last.id);
        placement.last_run_workflow = last.workflow.clone();
        placement.last_run_url = last.url.clone();
        placement.last_run_status = last.status.clone();
        placement.last_run_conclusion = last.conclusion.clone();
        placement.last_run_created_ms = last.created_ms;
        for job in ran(last) {
            let host = job.runner_name.as_deref().and_then(runner_host);
            let runner = CiRunnerRef {
                name: job.runner_name.clone(),
                host: host.as_ref().map(|(h, _)| h.to_string()),
                slot: host.and_then(|(_, s)| s),
                kind: job.runner_kind.clone(),
            };
            if !placement.last_run_runners.contains(&runner) {
                placement.last_run_runners.push(runner);
            }
        }
    }
    let mut workflows = std::collections::BTreeSet::new();
    for run in &runs {
        let jobs = ran(run);
        if jobs.is_empty() || !workflows.insert(run.workflow.clone()) {
            continue;
        }
        for job in jobs {
            let part = CiPlacementPart {
                workflow: run.workflow.clone(),
                job: job.name.clone(),
                target: job_target(job.runner_name.as_deref(), &job.runner_kind).into(),
            };
            if !placement
                .parts
                .iter()
                .any(|p| p.job == part.job && p.target == part.target)
            {
                placement.parts.push(part);
            }
        }
    }
    let targets: std::collections::BTreeSet<&str> =
        placement.parts.iter().map(|p| p.target.as_str()).collect();
    let only =
        |allowed: &[&str]| !targets.is_empty() && targets.iter().all(|t| allowed.contains(t));
    placement.runs_on = if targets.is_empty() {
        "unknown"
    } else if only(&["linux"]) {
        "our_linux"
    } else if only(&["mac"]) {
        "our_mac"
    } else if only(&["linux", "mac"]) {
        "ours"
    } else if only(&["github"]) {
        "github"
    } else {
        "mixed"
    }
    .into();
    placement
}

/// The latest snapshot in memory, the last read failure, and since when the Linux slots or
/// the Mac minis have been short (kept in memory: a restart restarts the 15 min).
#[derive(Default)]
pub struct Store {
    latest: Option<Snapshot>,
    failure: Option<(CiAvailability, String)>,
    linux_short_since: Option<i64>,
    mac_none_since: Option<i64>,
}

impl Store {
    /// Keeps a new snapshot; returns it when it is newer than the one held.
    pub fn apply(&mut self, read: Read) -> Option<&Snapshot> {
        match read {
            Read::Snapshot(snapshot) => {
                self.failure = None;
                if self
                    .latest
                    .as_ref()
                    .is_some_and(|l| l.observed_at_ms >= snapshot.observed_at_ms)
                {
                    return None;
                }
                // Only a new GitHub reading moves the timers; a republished one holds them.
                let fresh = snapshot.github_observed_at_ms.filter(|at| {
                    self.latest
                        .as_ref()
                        .is_none_or(|l| l.github_observed_at_ms.is_none_or(|held| *at > held))
                });
                let counts = fleet(&snapshot);
                if let Some(at) = fresh.filter(|_| counts.known) {
                    let short =
                        counts.linux_online < counts.linux.len() as i64 || counts.linux.is_empty();
                    self.linux_short_since = short.then(|| self.linux_short_since.unwrap_or(at));
                    let none = counts.mac_online == 0;
                    self.mac_none_since = none.then(|| self.mac_none_since.unwrap_or(at));
                }
                self.latest = Some(*snapshot);
                self.latest.as_ref()
            }
            Read::Failed(availability, detail) => {
                self.failure = Some((availability, detail));
                None
            }
        }
    }

    /// The page's view at `now`, with factory-gpu's runner units and factory-mac's runner.
    pub fn view(
        &self,
        now: i64,
        runners: &[RunnerState],
        mac_runner: Option<crate::macos::GithubRunner>,
    ) -> CiView {
        let mut view = CiView {
            interval_ms: INTERVAL_MS,
            ..Default::default()
        };
        if let Some(snapshot) = &self.latest {
            view.availability = CiAvailability::Available;
            view.org = snapshot.org.clone();
            view.observed_at_ms = Some(snapshot.observed_at_ms);
            view.github_observed_at_ms = snapshot.github_observed_at_ms;
            view.auth = snapshot.auth.clone();
            view.rate = snapshot.rate.clone();
            view.installation = snapshot.installation.clone();
            view.runners = snapshot.runners.clone();
            view.groups = snapshot.groups.clone();
            view.queue = snapshot.queue.clone();
            view.runs = snapshot.runs.clone();
            view.repos = snapshot.repos.clone();
            view.billing = snapshot.billing.clone();
            view.local = snapshot.local.clone();
            view.errors = snapshot.errors.clone();
            view.fleet = fleet(snapshot);
            view.fleet.linux_short_since_ms = self.linux_short_since;
            view.fleet.mac_none_since_ms = self.mac_none_since;
            view.fallback = judge_fallback(&snapshot.fallback, now);
            let active = view.fallback.state == "active";
            for repo in &mut view.repos {
                repo.placement = placement(repo, &snapshot.runs, &snapshot.jobs, active);
            }
            if now - snapshot.observed_at_ms > STALE_MS {
                view.availability = CiAvailability::Stale;
                view.detail = Some(format!(
                    "the CI collector last published {} min ago; see journalctl -u factory-ci.service",
                    (now - snapshot.observed_at_ms) / 60_000
                ));
            }
        }
        if let Some((availability, detail)) = &self.failure {
            view.availability = *availability;
            view.detail = Some(detail.clone());
        } else if self.latest.is_none() {
            view.availability = CiAvailability::NotPublished;
            view.detail = Some("CI snapshot not read yet".into());
        }
        // Host monitoring knows whether each unit is busy, idle or restarting.
        if view.local.units.is_empty() {
            view.local.units = runners
                .iter()
                .map(|r| CiUnit {
                    unit: r.unit.clone(),
                    availability: CiAvailability::Unknown,
                    ..Default::default()
                })
                .collect();
        }
        for unit in &mut view.local.units {
            if let Some(state) = runners.iter().find(|r| r.unit == unit.unit) {
                unit.status = Some(state.status);
                unit.restarts_15m = state.restarts_15m;
                if unit.active_state.is_none() {
                    unit.active_state = state.active_state.clone();
                    unit.sub_state = state.sub_state.clone();
                }
            }
        }
        view.local.mac_runner = mac_runner;
        view
    }

    /// The CI alerts' input: None (holds every CI alert) without a fresh snapshot. Within
    /// it, a part that was not read freshly this poll is None and holds its own alert.
    pub fn alert_input(&self, now: i64) -> Option<AlertInput> {
        let snapshot = self.latest.as_ref().filter(|_| self.failure.is_none())?;
        if now - snapshot.observed_at_ms > STALE_MS {
            return None;
        }
        let github = snapshot
            .github_observed_at_ms
            .is_some_and(|at| now - at <= STALE_MS);
        let queue = github
            && matches!(
                snapshot.queue.section.availability,
                CiAvailability::Available | CiAvailability::Partial
            );
        let fleet = Some(fleet(snapshot))
            .filter(|f| github && f.known)
            .map(|mut f| {
                f.linux_short_since_ms = self.linux_short_since;
                f.mac_none_since_ms = self.mac_none_since;
                f
            });
        let fallback =
            Some(judge_fallback(&snapshot.fallback, now)).filter(|f| f.state != "unknown");
        Some(AlertInput {
            observed_at_ms: snapshot.observed_at_ms,
            stuck: queue.then(|| {
                snapshot
                    .queue
                    .items
                    .iter()
                    .filter(|job| job.stuck && job.status != "in_progress")
                    .cloned()
                    .collect()
            }),
            fleet,
            fallback,
        })
    }
}

/// What the alert engine reads. A part is None while it was not read freshly, which holds
/// its alert open or closed.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AlertInput {
    pub observed_at_ms: i64,
    /// The queued jobs the collector flagged stuck.
    pub stuck: Option<Vec<CiQueuedJob>>,
    /// Slots and Mac minis with since when they have been short.
    pub fleet: Option<CiFleet>,
    pub fallback: Option<CiFallback>,
}

/// Opens or creates `ci.db`. It holds only CI history, so a fresh file is created at
/// runtime and later versions migrate it on open (no offline step, unlike requests.db).
pub fn initialize(db: &mut Connection) -> Result<()> {
    use factory_db::migrations::{Migration, run};
    run(
        db,
        &[Migration {
            version: 1,
            sql: SCHEMA_SQL,
            checksum: 0xc49c441ec72ce33a,
        }],
        None,
        |_, _| Ok(()),
        |_, _| Ok(()),
    )?;
    Ok(())
}

fn counts(snapshot: &Snapshot) -> CiSample {
    let online = |r: &&CiRunner| r.status.as_deref() == Some("online");
    let waiting = |j: &&CiQueuedJob| j.status != "in_progress";
    let runners = &snapshot.runners.items;
    let jobs = &snapshot.queue.items;
    CiSample {
        ts_ms: snapshot.observed_at_ms,
        runners_online: runners.iter().filter(online).count() as i64,
        runners_busy: runners.iter().filter(online).filter(|r| r.busy).count() as i64,
        queued: jobs.iter().filter(waiting).count() as i64,
        in_progress: jobs.iter().filter(|j| j.status == "in_progress").count() as i64,
        stuck: jobs.iter().filter(waiting).filter(|j| j.stuck).count() as i64,
        no_runner: jobs.iter().filter(waiting).filter(|j| j.no_runner).count() as i64,
    }
}

const KINDS: [&str; 4] = ["self_hosted", "github_hosted", "blacksmith", "unknown"];

/// Records one snapshot: its jobs (upserted by GitHub job id) and one queue sample.
/// A republished snapshot (rate-limit backoff) adds a sample but changes no job.
pub fn record(db: &mut Connection, snapshot: &Snapshot) -> Result<()> {
    let tx = db.transaction()?;
    {
        let mut upsert = tx.prepare_cached(
            "INSERT INTO ci_jobs(id,run_id,repo,workflow,name,status,conclusion,labels,runner_name,runner_group,runner_kind,local_runner,created_ms,started_ms,completed_ms,url,seen_ms)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17)
             ON CONFLICT(id) DO UPDATE SET run_id=excluded.run_id,repo=excluded.repo,workflow=excluded.workflow,
               name=excluded.name,status=excluded.status,conclusion=excluded.conclusion,labels=excluded.labels,
               runner_name=excluded.runner_name,runner_group=excluded.runner_group,runner_kind=excluded.runner_kind,
               local_runner=excluded.local_runner,created_ms=excluded.created_ms,started_ms=excluded.started_ms,
               completed_ms=excluded.completed_ms,url=excluded.url,seen_ms=excluded.seen_ms
             WHERE excluded.seen_ms >= ci_jobs.seen_ms",
        )?;
        let seen = snapshot
            .github_observed_at_ms
            .unwrap_or(snapshot.observed_at_ms);
        let valid = |ms: Option<i64>| ms.filter(|v| *v >= 0);
        for job in &snapshot.jobs {
            if job.id <= 0 || job.run_id <= 0 || job.repo.is_empty() || job.status.is_empty() {
                continue;
            }
            let kind = if KINDS.contains(&job.runner_kind.as_str()) {
                job.runner_kind.as_str()
            } else {
                "unknown"
            };
            upsert.execute(params![
                job.id,
                job.run_id,
                job.repo,
                job.workflow,
                job.name,
                job.status,
                job.conclusion,
                serde_json::to_string(&job.labels)?,
                job.runner_name,
                job.runner_group,
                kind,
                job.local_runner,
                valid(job.created_ms),
                valid(job.started_ms),
                valid(job.completed_ms),
                job.url,
                seen,
            ])?;
        }
        let sample = counts(snapshot);
        tx.execute(
            "INSERT OR REPLACE INTO ci_samples VALUES (?1,?2,?3,?4,?5,?6,?7)",
            params![
                sample.ts_ms,
                sample.runners_online,
                sample.runners_busy,
                sample.queued,
                sample.in_progress,
                sample.stuck,
                sample.no_runner
            ],
        )?;
    }
    tx.commit()?;
    Ok(())
}

/// Start of the UTC calendar month containing `now`.
pub fn month_start(now: i64) -> i64 {
    use chrono::{Datelike, TimeZone, Utc};
    let at = Utc.timestamp_millis_opt(now).single().unwrap_or_default();
    Utc.with_ymd_and_hms(at.year(), at.month(), 1, 0, 0, 0)
        .single()
        .map_or(now, |d| d.timestamp_millis())
}

/// Job time per kind and repository for completed jobs that started in [start, end).
/// Jobs still running count up to `end`. One indexed range read per window.
fn window(db: &Connection, start: i64, end: i64) -> Result<CiUsageWindow> {
    let mut statement = db.prepare_cached(
        "SELECT repo, runner_kind, count(*), sum(min(coalesce(completed_ms, ?2), ?2) - started_ms)
         FROM ci_jobs WHERE started_ms >= ?1 AND started_ms < ?2
           AND (completed_ms IS NULL OR completed_ms >= started_ms)
         GROUP BY repo, runner_kind ORDER BY repo",
    )?;
    let mut repos: BTreeMap<String, CiMinutes> = BTreeMap::new();
    let mut total = CiMinutes::default();
    let rows = statement.query_map(params![start, end], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)?,
            r.get::<_, Option<i64>>(3)?.unwrap_or(0).max(0),
        ))
    })?;
    for row in rows {
        let (repo, kind, jobs, ms) = row?;
        for minutes in [repos.entry(repo).or_default(), &mut total] {
            minutes.jobs += jobs;
            match kind.as_str() {
                "self_hosted" => minutes.self_hosted_ms += ms,
                "github_hosted" => minutes.github_hosted_ms += ms,
                "blacksmith" => minutes.blacksmith_ms += ms,
                _ => minutes.unknown_ms += ms,
            }
        }
    }
    Ok(CiUsageWindow {
        start_ms: start,
        end_ms: end,
        total,
        repos: repos
            .into_iter()
            .map(|(repo, minutes)| CiRepoMinutes { repo, minutes })
            .collect(),
    })
}

pub fn usage(db: &Connection, now: i64) -> Result<CiUsage> {
    Ok(CiUsage {
        history_since_ms: db.query_row("SELECT min(started_ms) FROM ci_jobs", [], |r| r.get(0))?,
        month: window(db, month_start(now), now)?,
        last_30d: window(db, now - 30 * DAY_MS, now)?,
    })
}

/// Queue samples since `since` (bucketed to at most 360 points, keeping each bucket's
/// maximum) and the windows of jobs that ran on factory hosts in that span.
pub fn history(db: &Connection, range: &str, since: i64, now: i64) -> Result<CiHistory> {
    let span = (now - since).max(1);
    let bucket = (span / 360).max(INTERVAL_MS);
    let mut statement = db.prepare_cached(
        "SELECT (ts_ms / ?2) * ?2 AS b, max(runners_online), max(runners_busy), max(queued),
                max(in_progress), max(stuck), max(no_runner)
         FROM ci_samples WHERE ts_ms >= ?1 GROUP BY b ORDER BY b",
    )?;
    let samples = statement
        .query_map(params![since, bucket], |r| {
            Ok(CiSample {
                ts_ms: r.get(0)?,
                runners_online: r.get(1)?,
                runners_busy: r.get(2)?,
                queued: r.get(3)?,
                in_progress: r.get(4)?,
                stuck: r.get(5)?,
                no_runner: r.get(6)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut statement = db.prepare_cached(
        "SELECT id, repo, workflow, name, runner_name, local_runner, conclusion, started_ms, completed_ms
         FROM ci_jobs WHERE started_ms >= ?1 - 86400000 AND started_ms < ?2
           AND local_runner IS NOT NULL AND (completed_ms IS NULL OR completed_ms >= ?1)
         ORDER BY started_ms LIMIT 2000",
    )?;
    let job_windows = statement
        .query_map(params![since, now], |r| {
            Ok(CiJobWindow {
                id: r.get(0)?,
                repo: r.get(1)?,
                workflow: r.get(2)?,
                name: r.get(3)?,
                runner_name: r.get(4)?,
                local_runner: r.get(5)?,
                conclusion: r.get(6)?,
                started_ms: r.get(7)?,
                completed_ms: r.get(8)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(CiHistory {
        range: range.into(),
        since_ms: since,
        oldest_sample_ms: db.query_row("SELECT min(ts_ms) FROM ci_samples", [], |r| r.get(0))?,
        samples,
        job_windows,
    })
}

/// Finished and unfinished runs in a window, by result.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CiRunCounts {
    /// Finished runs: success + failure + cancelled + skipped.
    pub runs: i64,
    pub success: i64,
    /// Failed, timed out or failed to start.
    pub failure: i64,
    pub cancelled: i64,
    /// Every job skipped.
    pub skipped: i64,
    /// Runs with a job still queued or running; not finished, not counted in `runs`.
    pub unfinished: i64,
}

impl CiRunCounts {
    /// success ÷ (success + failure) in percent; cancelled and skipped are left out.
    /// Null when no run passed or failed.
    fn pass_rate(&self) -> Option<f64> {
        let decided = self.success + self.failure;
        (decided > 0).then(|| 100.0 * self.success as f64 / decided as f64)
    }
}

/// One local calendar day of runs, by the day each run started.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CiDay {
    /// Local midnight (UTC milliseconds) at `utc_offset_minutes`.
    pub day_start_ms: i64,
    #[serde(flatten)]
    pub counts: CiRunCounts,
    pub pass_rate: Option<f64>,
}

/// One local day's busiest repositories and where its jobs ran.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CiDayBreakdown {
    /// The same local midnight as the matching entry of `days`.
    pub day_start_ms: i64,
    /// The day's busiest repositories by runs started (finished or not), at most 3, most
    /// first; ties by name.
    pub top_repos: Vec<CiRepoRuns>,
    /// Jobs of the day's runs (their latest attempts) on self-hosted runners.
    pub jobs_self_hosted: i64,
    /// The same on GitHub-hosted runners.
    pub jobs_github_hosted: i64,
    /// Skipped jobs, other providers and jobs not yet given a runner.
    pub jobs_other: i64,
}

/// One repository's runs on one day.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CiRepoRuns {
    pub repo: String,
    pub runs: i64,
}

/// `GET /v1/ci/daily`: runs, pass rate and failures per local day, from `ci.db` jobs.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CiDaily {
    pub range: String,
    pub since_ms: i64,
    pub utc_offset_minutes: i64,
    /// Oldest job `ci.db` holds: no run before it is known, so earlier days are absent.
    pub history_since_ms: Option<i64>,
    /// Every run that started in the window (since `since_ms`, not the first day's midnight).
    pub totals: CiRunCounts,
    /// success ÷ (success + failure) over the window, in percent. Null when none passed
    /// or failed.
    pub pass_rate: Option<f64>,
    /// Each local day from the window's first day (or the day history starts) through
    /// today, oldest first; days without runs are zeros.
    pub days: Vec<CiDay>,
    /// One entry per entry of `days`, in the same order. Always sent; optional for older
    /// servers.
    #[serde(default)]
    #[schema(required = false)]
    pub breakdown: Vec<CiDayBreakdown>,
}

const FAILED: [&str; 3] = ["failure", "timed_out", "startup_failure"];
/// Runs rarely span a day: their jobs are read from a day before the window, so a run
/// that started just before it is not mistaken for one that started inside it.
const RUN_SPAN_MS: i64 = DAY_MS;

pub const DAILY_SQL: &str = "SELECT run_id, repo, name, id, status, conclusion, created_ms, runner_kind FROM ci_jobs INDEXED BY ci_jobs_created WHERE created_ms >= ?1 AND created_ms <= ?2";

/// Runs that started since `since`, by local day at `offset_minutes`. A run's result
/// comes from the latest attempt of each of its jobs (the highest job id per name), so a
/// re-run that passed replaces the attempt that failed: failed if any job failed, else
/// cancelled if any was cancelled, else skipped if every job was, else success. A run with
/// a job not completed is unfinished. One indexed range read.
pub fn daily(
    db: &Connection,
    range: &str,
    since: i64,
    now: i64,
    offset_minutes: i64,
) -> Result<CiDaily> {
    struct Job {
        id: i64,
        status: String,
        conclusion: Option<String>,
        kind: String,
    }
    #[derive(Default)]
    struct Run {
        started_ms: i64,
        jobs: BTreeMap<Option<String>, Job>,
    }
    let mut runs: BTreeMap<(String, i64), Run> = BTreeMap::new();
    let mut statement = db.prepare_cached(DAILY_SQL)?;
    let rows = statement.query_map(params![since - RUN_SPAN_MS, now], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?,
            Job {
                id: r.get(3)?,
                status: r.get(4)?,
                conclusion: r.get(5)?,
                kind: r.get(7)?,
            },
            r.get::<_, i64>(6)?,
        ))
    })?;
    for row in rows {
        let (run_id, repo, name, job, created) = row?;
        let run = runs.entry((repo, run_id)).or_insert_with(|| Run {
            started_ms: created,
            ..Default::default()
        });
        run.started_ms = run.started_ms.min(created);
        if run.jobs.get(&name).is_none_or(|held| held.id < job.id) {
            run.jobs.insert(name, job);
        }
    }
    let offset = offset_minutes * 60_000;
    let local_day = |ms: i64| (ms + offset).div_euclid(DAY_MS) * DAY_MS - offset;
    let history_since_ms: Option<i64> =
        db.query_row("SELECT min(created_ms) FROM ci_jobs", [], |r| r.get(0))?;
    let first = local_day(history_since_ms.map_or(since, |h| h.max(since)));
    let mut days: Vec<CiDay> = (0..)
        .map(|i| first + i * DAY_MS)
        .take_while(|day| *day <= now)
        .map(|day_start_ms| CiDay {
            day_start_ms,
            ..Default::default()
        })
        .collect();
    let mut breakdown: Vec<CiDayBreakdown> = days
        .iter()
        .map(|d| CiDayBreakdown {
            day_start_ms: d.day_start_ms,
            ..Default::default()
        })
        .collect();
    let mut totals = CiRunCounts::default();
    let mut repos: BTreeMap<i64, BTreeMap<&str, i64>> = BTreeMap::new();
    for ((repo, _), run) in runs
        .iter()
        .filter(|(_, r)| r.started_ms >= since && r.started_ms <= now)
    {
        let jobs = || run.jobs.values();
        let mut counts = CiRunCounts::default();
        if jobs().any(|j| j.status != "completed") {
            counts.unfinished = 1;
        } else {
            counts.runs = 1;
            let any = |c: &str| jobs().any(|j| j.conclusion.as_deref() == Some(c));
            if FAILED.iter().any(|c| any(c)) {
                counts.failure = 1;
            } else if any("cancelled") {
                counts.cancelled = 1;
            } else if jobs().all(|j| j.conclusion.as_deref() == Some("skipped")) {
                counts.skipped = 1;
            } else {
                counts.success = 1;
            }
        }
        let day = local_day(run.started_ms);
        *repos.entry(day).or_default().entry(repo).or_default() += 1;
        if let Some(entry) = breakdown.iter_mut().find(|d| d.day_start_ms == day) {
            for job in jobs() {
                match job.kind.as_str() {
                    "self_hosted" => entry.jobs_self_hosted += 1,
                    "github_hosted" => entry.jobs_github_hosted += 1,
                    _ => entry.jobs_other += 1,
                }
            }
        }
        for target in days
            .iter_mut()
            .filter(|d| d.day_start_ms == day)
            .map(|d| &mut d.counts)
            .chain([&mut totals])
        {
            target.runs += counts.runs;
            target.success += counts.success;
            target.failure += counts.failure;
            target.cancelled += counts.cancelled;
            target.skipped += counts.skipped;
            target.unfinished += counts.unfinished;
        }
    }
    for day in &mut days {
        day.pass_rate = day.counts.pass_rate();
    }
    for day in &mut breakdown {
        let mut busiest: Vec<CiRepoRuns> = repos
            .remove(&day.day_start_ms)
            .unwrap_or_default()
            .into_iter()
            .map(|(repo, runs)| CiRepoRuns {
                repo: repo.into(),
                runs,
            })
            .collect();
        busiest.sort_by(|a, b| b.runs.cmp(&a.runs).then_with(|| a.repo.cmp(&b.repo)));
        busiest.truncate(3);
        day.top_repos = busiest;
    }
    Ok(CiDaily {
        range: range.into(),
        since_ms: since,
        utc_offset_minutes: offset_minutes,
        history_since_ms,
        pass_rate: totals.pass_rate(),
        totals,
        days,
        breakdown,
    })
}

/// Busy factory slots over one bucket: job time divided by the bucket's length, so 1.5
/// means one and a half slots busy on average.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CiUtilizationPoint {
    pub ts_ms: i64,
    /// factory-gpu's Linux slots.
    pub linux_busy: f64,
    /// factory-mac's Mac minis.
    pub mac_busy: f64,
    /// black-mac.
    pub overflow_busy: f64,
}

/// Jobs that started in one hour (24 h) or local day (7 and 30 days), by where they ran,
/// and how long they waited from created to started.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CiPeriod {
    pub start_ms: i64,
    pub jobs_self_hosted: i64,
    pub jobs_github_hosted: i64,
    /// Blacksmith and jobs whose runner is unknown.
    pub jobs_other: i64,
    /// Self-hosted jobs' wait, median and 95th percentile (nearest rank).
    pub wait_median_ms: Option<i64>,
    pub wait_p95_ms: Option<i64>,
    /// GitHub-hosted jobs' median wait.
    pub hosted_wait_median_ms: Option<i64>,
}

/// `GET /v1/ci/capacity`: how busy the factory's runners were and how long jobs waited,
/// computed from `ci.db`'s jobs (kept 400 days), so it survives restarts.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CiCapacity {
    pub range: String,
    pub since_ms: i64,
    pub utc_offset_minutes: i64,
    /// The earliest job start `ci.db` holds; nothing before it is known.
    pub history_since_ms: Option<i64>,
    pub bucket_ms: i64,
    /// One point per bucket from the window's start (or history's), at most 360.
    pub utilization: Vec<CiUtilizationPoint>,
    /// 3 600 000 (hours) for 24h, 86 400 000 (local days) otherwise.
    pub period_ms: i64,
    pub periods: Vec<CiPeriod>,
    /// The whole window, `start_ms` at `since_ms`.
    pub totals: CiPeriod,
}

pub const CAPACITY_SQL: &str = "SELECT runner_name, runner_kind, status, conclusion, created_ms, started_ms, completed_ms, seen_ms FROM ci_jobs INDEXED BY ci_jobs_started WHERE started_ms >= ?1 AND started_ms < ?2";

fn median(sorted: &[i64]) -> Option<i64> {
    let n = sorted.len();
    (n > 0).then(|| {
        if n % 2 == 1 {
            sorted[n / 2]
        } else {
            (sorted[n / 2 - 1] + sorted[n / 2]) / 2
        }
    })
}

fn p95(sorted: &[i64]) -> Option<i64> {
    let n = sorted.len();
    (n > 0).then(|| sorted[(n * 95).div_ceil(100) - 1])
}

#[derive(Default)]
struct PeriodJobs {
    start_ms: i64,
    self_hosted: i64,
    github_hosted: i64,
    other: i64,
    waits: Vec<i64>,
    hosted_waits: Vec<i64>,
}

impl PeriodJobs {
    fn finish(mut self) -> CiPeriod {
        self.waits.sort_unstable();
        self.hosted_waits.sort_unstable();
        CiPeriod {
            start_ms: self.start_ms,
            jobs_self_hosted: self.self_hosted,
            jobs_github_hosted: self.github_hosted,
            jobs_other: self.other,
            wait_median_ms: median(&self.waits),
            wait_p95_ms: p95(&self.waits),
            hosted_wait_median_ms: median(&self.hosted_waits),
        }
    }
}

/// Slot utilization, queue wait and jobs by where they ran since `since`, from `ci.db`'s
/// jobs: jobs given a runner (skipped ones left out) count in the hour or local day at
/// `offset_minutes` they started; a job still running is busy up to `now`, or until three
/// collector intervals after it was last seen if it left every list unfinished. One indexed
/// range read.
pub fn capacity(
    db: &Connection,
    range: &str,
    since: i64,
    now: i64,
    offset_minutes: i64,
) -> Result<CiCapacity> {
    let history_since_ms: Option<i64> =
        db.query_row("SELECT min(started_ms) FROM ci_jobs", [], |r| r.get(0))?;
    let start = history_since_ms.map_or(now, |h| h.max(since)).min(now);
    let span = (now - since).max(1);
    let bucket = (span / 360).max(INTERVAL_MS);
    let first_bucket = start.div_euclid(bucket) * bucket;
    let buckets = ((now - first_bucket) / bucket + 1).max(0) as usize;
    let mut busy = vec![[0_i64; 3]; buckets];
    let offset = offset_minutes * 60_000;
    let period = if range == "24h" { 3_600_000 } else { DAY_MS };
    let align = |ms: i64| (ms + offset).div_euclid(period) * period - offset;
    let first_period = align(start);
    let mut periods: Vec<PeriodJobs> = (0..)
        .map(|i| first_period + i * period)
        .take_while(|p| *p <= now)
        .map(|start_ms| PeriodJobs {
            start_ms,
            ..Default::default()
        })
        .collect();
    let mut totals = PeriodJobs {
        start_ms: since,
        ..Default::default()
    };
    let mut statement = db.prepare_cached(CAPACITY_SQL)?;
    let rows = statement.query_map(params![since - DAY_MS, now], |r| {
        Ok((
            r.get::<_, Option<String>>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, Option<String>>(3)?,
            r.get::<_, Option<i64>>(4)?,
            r.get::<_, i64>(5)?,
            r.get::<_, Option<i64>>(6)?,
            r.get::<_, i64>(7)?,
        ))
    })?;
    for row in rows {
        let (runner, kind, status, conclusion, created, started, completed, seen) = row?;
        let Some(runner) = runner.filter(|_| conclusion.as_deref() != Some("skipped")) else {
            continue;
        };
        if started >= since {
            let index = (started - first_period).div_euclid(period);
            let wait = created.filter(|c| *c <= started).map(|c| started - c);
            let slot = periods.get_mut(index as usize).filter(|_| index >= 0);
            for target in slot.into_iter().chain([&mut totals]) {
                match kind.as_str() {
                    "self_hosted" => {
                        target.self_hosted += 1;
                        target.waits.extend(wait);
                    }
                    "github_hosted" => {
                        target.github_hosted += 1;
                        target.hosted_waits.extend(wait);
                    }
                    _ => target.other += 1,
                }
            }
        }
        let host = match runner_host(&runner) {
            Some(("factory-linux", _)) => 0,
            Some(("factory-mac", _)) => 1,
            Some(_) => 2,
            None => continue,
        };
        let end = match completed {
            Some(end) => end,
            None if status == "completed" => continue,
            None => (seen + STALE_MS).min(now),
        };
        let (from, to) = (started.max(first_bucket), end.min(now));
        let mut at = from;
        while at < to {
            let index = ((at - first_bucket) / bucket) as usize;
            let bucket_end = first_bucket + (index as i64 + 1) * bucket;
            let until = bucket_end.min(to);
            if let Some(cell) = busy.get_mut(index) {
                cell[host] += until - at;
            }
            at = until;
        }
    }
    let round = |ms: i64, length: i64| (ms as f64 / length.max(1) as f64 * 1000.0).round() / 1000.0;
    let utilization = busy
        .iter()
        .enumerate()
        .map(|(i, cell)| {
            let ts_ms = first_bucket + i as i64 * bucket;
            let length = (ts_ms + bucket).min(now) - ts_ms;
            CiUtilizationPoint {
                ts_ms,
                linux_busy: round(cell[0], length),
                mac_busy: round(cell[1], length),
                overflow_busy: round(cell[2], length),
            }
        })
        .filter(|point| point.ts_ms < now)
        .collect();
    Ok(CiCapacity {
        range: range.into(),
        since_ms: since,
        utc_offset_minutes: offset_minutes,
        history_since_ms,
        bucket_ms: bucket,
        utilization,
        period_ms: period,
        periods: periods.into_iter().map(PeriodJobs::finish).collect(),
        totals: totals.finish(),
    })
}

/// Bounded deletes: jobs past 400 days, samples past 30 days. Returns rows removed.
pub fn retain(db: &mut Connection, now: i64) -> Result<u64> {
    let jobs = db.execute(
        "DELETE FROM ci_jobs WHERE id IN (SELECT id FROM ci_jobs
           WHERE coalesce(completed_ms, created_ms, seen_ms) < ?1 LIMIT ?2)",
        params![now - JOB_RETENTION_MS, RETENTION_BATCH],
    )?;
    let samples = db.execute(
        "DELETE FROM ci_samples WHERE ts_ms IN (SELECT ts_ms FROM ci_samples WHERE ts_ms < ?1 LIMIT ?2)",
        params![now - SAMPLE_RETENTION_MS, RETENTION_BATCH],
    )?;
    Ok((jobs + samples) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: i64 = 1_798_737_600_000; // 2026-12-31T17:20:00Z
    const MIN: i64 = 60_000;

    fn db() -> Connection {
        let mut db = Connection::open_in_memory().unwrap();
        initialize(&mut db).unwrap();
        db
    }

    fn job(id: i64, kind: &str, started: i64, minutes: i64) -> CiJob {
        CiJob {
            id,
            run_id: id * 10,
            repo: if id % 2 == 0 { "factory" } else { "wingman" }.into(),
            workflow: Some("CI".into()),
            name: Some("check".into()),
            status: "completed".into(),
            conclusion: Some("success".into()),
            labels: vec!["self-hosted".into()],
            runner_name: Some("factory-linux-20261231170000-ab12cd".into()),
            runner_kind: kind.into(),
            local_runner: (kind == "self_hosted").then(|| "factory-linux".into()),
            created_ms: Some(started - MIN),
            started_ms: Some(started),
            completed_ms: Some(started + minutes * MIN),
            ..Default::default()
        }
    }

    fn snapshot(at: i64, jobs: Vec<CiJob>) -> Snapshot {
        Snapshot {
            schema: 1,
            observed_at_ms: at,
            github_observed_at_ms: Some(at),
            jobs,
            ..Default::default()
        }
    }

    #[test]
    fn migration_is_strict_and_reruns() {
        let mut db = db();
        initialize(&mut db).unwrap();
        let version: i64 = db
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, 1);
        for table in ["ci_jobs", "ci_samples"] {
            let sql: String = db
                .query_row(
                    "SELECT sql FROM sqlite_schema WHERE name=?1",
                    [table],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(sql.trim_end().ends_with("STRICT"), "{table}");
        }
        assert!(
            db.execute(
                "INSERT INTO ci_jobs(id,run_id,repo,status,labels,runner_kind,seen_ms) VALUES (1,1,'r','queued','[]','gpu',1)",
                [],
            )
            .is_err()
        );
    }

    #[test]
    fn usage_counts_job_time_per_kind_window_and_repository() {
        let mut db = db();
        let month = month_start(T0);
        assert_eq!(month, 1_796_083_200_000); // 2026-12-01T00:00:00Z
        let jobs = vec![
            job(2, "self_hosted", T0 - 60 * MIN, 10),
            job(4, "github_hosted", T0 - 120 * MIN, 3),
            job(1, "blacksmith", T0 - 180 * MIN, 7),
            // This month, but before the last 30 days began (Dec 1 17:20).
            job(6, "self_hosted", month + 600 * MIN, 5),
            // Older than 30 days.
            job(8, "github_hosted", T0 - 31 * DAY_MS, 100),
        ];
        record(&mut db, &snapshot(T0, jobs)).unwrap();
        let usage = usage(&db, T0).unwrap();
        assert_eq!(usage.history_since_ms, Some(T0 - 31 * DAY_MS));
        assert_eq!(
            usage.month.total,
            CiMinutes {
                jobs: 4,
                self_hosted_ms: 15 * MIN,
                github_hosted_ms: 3 * MIN,
                blacksmith_ms: 7 * MIN,
                unknown_ms: 0
            }
        );
        assert_eq!(usage.last_30d.total.jobs, 3);
        assert_eq!(usage.last_30d.total.self_hosted_ms, 10 * MIN);
        let factory = &usage.last_30d.repos[0];
        assert_eq!(
            (
                factory.repo.as_str(),
                factory.minutes.self_hosted_ms,
                factory.minutes.github_hosted_ms
            ),
            ("factory", 10 * MIN, 3 * MIN)
        );
        assert_eq!(usage.last_30d.repos[1].minutes.blacksmith_ms, 7 * MIN);
    }

    #[test]
    fn a_job_updates_in_place_and_an_older_reading_never_overwrites_it() {
        let mut db = db();
        let mut running = job(2, "self_hosted", T0 - 5 * MIN, 0);
        running.status = "in_progress".into();
        running.completed_ms = None;
        record(&mut db, &snapshot(T0, vec![running.clone()])).unwrap();
        // Running jobs count up to now.
        assert_eq!(usage(&db, T0).unwrap().month.total.self_hosted_ms, 5 * MIN);
        let done = job(2, "self_hosted", T0 - 5 * MIN, 4);
        record(&mut db, &snapshot(T0 + MIN, vec![done])).unwrap();
        record(&mut db, &snapshot(T0 - MIN, vec![running])).unwrap();
        let (status, count): (String, i64) = db
            .query_row(
                "SELECT status, (SELECT count(*) FROM ci_jobs) FROM ci_jobs",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((status.as_str(), count), ("completed", 1));
        let history = history(&db, "1h", T0 - 3_600_000, T0 + 2 * MIN).unwrap();
        assert_eq!(history.samples.len(), 3);
        assert_eq!(history.job_windows.len(), 1);
        assert_eq!(history.job_windows[0].completed_ms, Some(T0 - MIN));
        assert_eq!(history.job_windows[0].local_runner, "factory-linux");
    }

    #[test]
    fn daily_counts_runs_by_their_latest_attempts_and_local_day() {
        let mut db = db();
        const HOUR: i64 = 3_600_000;
        // T0 is 12:20 ET; 02:00 UTC today is 21:00 ET yesterday.
        let utc_midnight = T0 / DAY_MS * DAY_MS;
        let mut jobs = vec![];
        let mut add =
            |id: i64, run: i64, name: &str, at: i64, status: &str, conclusion: Option<&str>| {
                jobs.push(CiJob {
                    id,
                    run_id: run,
                    repo: "factory".into(),
                    name: Some(name.into()),
                    status: status.into(),
                    conclusion: conclusion.map(Into::into),
                    labels: vec![],
                    runner_kind: "self_hosted".into(),
                    created_ms: Some(at),
                    started_ms: Some(at),
                    completed_ms: (status == "completed").then_some(at + MIN),
                    ..Default::default()
                });
            };
        // 1: two passing jobs. 2: failed, then re-run and passed. 3: cancelled beside a
        // pass. 4: failed beside a cancel. 5: every job skipped. 6: still running.
        // 7: timed out, at 21:00 ET yesterday. 8: eight days ago. 9: started a day
        // before the window; only its last job was created inside it.
        add(10, 1, "check", T0 - HOUR, "completed", Some("success"));
        add(11, 1, "test", T0 - HOUR, "completed", Some("success"));
        add(20, 2, "check", T0 - 2 * HOUR, "completed", Some("failure"));
        add(21, 2, "check", T0 - HOUR, "completed", Some("success"));
        add(30, 3, "check", T0 - HOUR, "completed", Some("cancelled"));
        add(31, 3, "test", T0 - HOUR, "completed", Some("success"));
        add(40, 4, "check", T0 - HOUR, "completed", Some("failure"));
        add(41, 4, "test", T0 - HOUR, "completed", Some("cancelled"));
        add(50, 5, "check", T0 - HOUR, "completed", Some("skipped"));
        add(60, 6, "check", T0 - HOUR, "in_progress", None);
        add(61, 6, "test", T0 - HOUR, "completed", Some("failure"));
        add(
            70,
            7,
            "check",
            utc_midnight + 2 * HOUR,
            "completed",
            Some("timed_out"),
        );
        add(
            80,
            8,
            "check",
            T0 - 8 * DAY_MS,
            "completed",
            Some("failure"),
        );
        add(
            90,
            9,
            "build",
            T0 - 7 * DAY_MS - 2 * HOUR,
            "completed",
            Some("failure"),
        );
        add(
            91,
            9,
            "deploy",
            T0 - 7 * DAY_MS + HOUR,
            "completed",
            Some("success"),
        );
        record(&mut db, &snapshot(T0, jobs)).unwrap();

        let week = daily(&db, "7d", T0 - 7 * DAY_MS, T0, -300).unwrap();
        let totals = week.totals;
        assert_eq!(
            (
                totals.runs,
                totals.success,
                totals.failure,
                totals.cancelled,
                totals.skipped,
                totals.unfinished
            ),
            (6, 2, 2, 1, 1, 1)
        );
        assert_eq!(week.pass_rate, Some(50.0));
        assert_eq!(week.history_since_ms, Some(T0 - 8 * DAY_MS));
        // Eight local days touch a rolling 7-day window; every one is listed.
        assert_eq!(week.days.len(), 8);
        let et_midnight = |ms: i64| (ms - 300 * MIN).div_euclid(DAY_MS) * DAY_MS + 300 * MIN;
        let today = week.days.last().unwrap();
        assert_eq!(today.day_start_ms, et_midnight(T0));
        assert_eq!((today.counts.runs, today.counts.failure), (5, 1));
        assert_eq!(today.pass_rate, Some(200.0 / 3.0));
        let yesterday = &week.days[6];
        assert_eq!(yesterday.day_start_ms, today.day_start_ms - DAY_MS);
        assert_eq!((yesterday.counts.runs, yesterday.counts.failure), (1, 1));
        assert_eq!(yesterday.pass_rate, Some(0.0));
        assert!(
            week.days[..6]
                .iter()
                .all(|d| d.counts == CiRunCounts::default())
        );

        // A month reaches the run eight days ago; history starts that day.
        let month = daily(&db, "30d", T0 - 30 * DAY_MS, T0, -300).unwrap();
        assert_eq!(month.totals.failure, 4);
        assert_eq!(
            month.days.first().unwrap().day_start_ms,
            et_midnight(T0 - 8 * DAY_MS)
        );
        // UTC days put the 02:00 UTC run on today.
        let utc = daily(&db, "7d", T0 - 7 * DAY_MS, T0, 0).unwrap();
        assert_eq!(utc.days.last().unwrap().counts.runs, 6);

        let plan =
            factory_db::explain::query_plan(&db, DAILY_SQL, params![T0 - DAY_MS, T0]).unwrap();
        factory_db::explain::validate(
            &plan,
            &[factory_db::explain::RequiredSearch {
                table: "ci_jobs",
                index: Some("ci_jobs_created"),
            }],
            &[],
        )
        .unwrap();
    }

    #[test]
    fn daily_names_the_busiest_repos_and_where_jobs_ran() {
        let mut db = db();
        let mut jobs = vec![];
        let mut add = |id: i64, run: i64, repo: &str, kind: &str, conclusion: Option<&str>| {
            jobs.push(CiJob {
                id,
                run_id: run,
                repo: repo.into(),
                name: Some(format!("job{id}")),
                status: "completed".into(),
                conclusion: conclusion.map(Into::into),
                labels: vec![],
                runner_kind: kind.into(),
                created_ms: Some(T0 - 60 * MIN),
                started_ms: Some(T0 - 60 * MIN),
                completed_ms: Some(T0 - 59 * MIN),
                ..Default::default()
            });
        };
        // factory: 3 runs, one with a GitHub-hosted job beside a self-hosted one. wingman:
        // 2 runs. zeta and ad-engine: 1 each, so the third place goes to ad-engine by name.
        add(1, 1, "factory", "self_hosted", Some("success"));
        add(2, 1, "factory", "github_hosted", Some("success"));
        add(3, 2, "factory", "self_hosted", Some("failure"));
        add(4, 3, "factory", "unknown", Some("skipped"));
        add(5, 4, "wingman", "github_hosted", Some("success"));
        add(6, 5, "wingman", "github_hosted", Some("success"));
        add(7, 6, "zeta", "self_hosted", Some("success"));
        add(8, 7, "ad-engine", "self_hosted", Some("success"));
        record(&mut db, &snapshot(T0, jobs)).unwrap();
        let week = daily(&db, "7d", T0 - 7 * DAY_MS, T0, 0).unwrap();
        assert_eq!(week.breakdown.len(), week.days.len());
        let today = week.breakdown.last().unwrap();
        assert_eq!(today.day_start_ms, week.days.last().unwrap().day_start_ms);
        let top: Vec<_> = today
            .top_repos
            .iter()
            .map(|r| (r.repo.as_str(), r.runs))
            .collect();
        assert_eq!(top, [("factory", 3), ("wingman", 2), ("ad-engine", 1)]);
        assert_eq!(
            (
                today.jobs_self_hosted,
                today.jobs_github_hosted,
                today.jobs_other
            ),
            (4, 3, 1)
        );
        assert!(
            week.breakdown[..week.breakdown.len() - 1]
                .iter()
                .all(|d| d.top_repos.is_empty() && d.jobs_self_hosted == 0)
        );
    }

    #[test]
    fn runner_names_map_to_machines_and_slots() {
        let host = runner_host;
        assert_eq!(
            host("factory-linux-s3-20270101185719-0a07e4"),
            Some(("factory-linux", Some("3".into())))
        );
        assert_eq!(
            host("factory-linux-20261231170000-ab12cd"),
            Some(("factory-linux", None))
        );
        assert_eq!(
            host("mac-mini-2"),
            Some(("factory-mac", Some("mac-mini-2".into())))
        );
        assert_eq!(
            host("black-mac"),
            Some(("black-mac", Some("black-mac".into())))
        );
        // A label-shaped or truncated name is no factory runner.
        assert_eq!(host("factory-linux-php"), None);
        assert_eq!(host("factory-linux-s2-2027-ab12"), None);
        assert_eq!(host("ubuntu-latest"), None);
    }

    #[test]
    fn fleet_collapses_registrations_by_slot() {
        let runner = |name: &str, status: &str, busy: bool| CiRunner {
            name: name.into(),
            status: Some(status.into()),
            busy,
            current_job: busy.then(|| CiCurrentJob {
                repo: Some("ad-engine".into()),
                job: Some("ci".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let mut snap = snapshot(T0, vec![]);
        snap.runners.section.availability = CiAvailability::Available;
        snap.runners.items = vec![
            runner("factory-linux-s1-20270101185719-0a07e4", "online", false),
            // Slot 2 re-registered while its old registration still lists as busy.
            runner("factory-linux-s2-20270101185713-ad7774", "online", false),
            runner("factory-linux-s2-20270101165028-13b2f1", "online", true),
            runner("factory-linux-s3-20270101120000-deadbe", "offline", false),
            runner("factory-linux-20270101150205-cb4fb3", "offline", false),
            runner("mac-mini-2", "offline", false),
            runner("mac-mini", "online", true),
            runner("black-mac", "online", false),
            runner("someone-elses-runner", "offline", false),
        ];
        snap.local.units = [
            "factory-linux-runner@1.service",
            "factory-linux-runner@2.service",
            "factory-linux-runner@3.service",
            "factory-linux-runner@4.service",
            "amp-runner.service",
        ]
        .into_iter()
        .map(|unit| CiUnit {
            unit: unit.into(),
            active_state: Some(
                if unit.contains("@4") {
                    "failed"
                } else {
                    "active"
                }
                .into(),
            ),
            ..Default::default()
        })
        .collect();
        let fleet = fleet(&snap);
        fn states(slots: &[CiSlot]) -> Vec<(&str, &str)> {
            slots
                .iter()
                .map(|s| (s.slot.as_str(), s.state.as_str()))
                .collect()
        }
        assert_eq!(
            states(&fleet.linux),
            [
                ("1", "idle"),
                ("2", "busy"),
                ("3", "offline"),
                ("4", "offline")
            ]
        );
        assert_eq!(
            fleet.linux[1]
                .current_job
                .as_ref()
                .and_then(|j| j.repo.as_deref()),
            Some("ad-engine")
        );
        assert_eq!(
            fleet.linux[2].detail.as_deref(),
            Some("service running, not registered with GitHub")
        );
        assert_eq!(fleet.linux[3].detail.as_deref(), Some("service failed"));
        assert_eq!(
            states(&fleet.mac),
            [("mac-mini", "busy"), ("mac-mini-2", "offline")]
        );
        assert_eq!(states(&fleet.overflow), [("black-mac", "idle")]);
        assert_eq!(
            (
                fleet.linux_online,
                fleet.linux_busy,
                fleet.mac_online,
                fleet.stale_registrations
            ),
            (2, 1, 1, 2)
        );
        // Unregistered black-mac is standby, not offline.
        snap.runners.items.retain(|r| r.name != "black-mac");
        assert_eq!(
            states(&super::fleet(&snap).overflow),
            [("black-mac", "standby")]
        );
    }

    #[test]
    fn fallback_is_judged_by_its_check_and_freshness() {
        let read = CiFallback {
            availability: CiAvailability::Available,
            observed_at_ms: Some(T0),
            dry_run: Some(false),
            fallback_active: Some(false),
            last_check_at_ms: Some(T0 - 4 * MIN),
            ..Default::default()
        };
        let judged = |read: &CiFallback, at: i64| {
            let f = judge_fallback(read, at);
            (f.state, f.check_failing)
        };
        assert_eq!(judged(&read, T0), ("standby".into(), false));
        assert_eq!(judged(&read, T0 + 4 * MIN), ("unknown".into(), false));
        let mut stale = read.clone();
        stale.last_check_at_ms = Some(T0 - 16 * MIN);
        assert_eq!(judged(&stale, T0), ("standby".into(), true));
        let mut active = read.clone();
        active.fallback_active = Some(true);
        active.last_check_error = Some("GitHub 502".into());
        assert_eq!(judged(&active, T0), ("active".into(), true));
    }

    #[test]
    fn placement_reads_the_latest_run_of_each_workflow() {
        let run = |id: i64, workflow: &str, at: i64| CiRun {
            id,
            repo: "neon".into(),
            workflow: Some(workflow.into()),
            status: Some("completed".into()),
            conclusion: Some("success".into()),
            created_ms: Some(at),
            ..Default::default()
        };
        let job = |run_id: i64, name: &str, runner: &str, kind: &str| CiJob {
            id: run_id * 10 + name.len() as i64,
            run_id,
            repo: "neon".into(),
            name: Some(name.into()),
            status: "completed".into(),
            conclusion: Some("success".into()),
            runner_name: Some(runner.into()),
            runner_kind: kind.into(),
            ..Default::default()
        };
        let repo = CiRepo {
            name: "neon".into(),
            variables: CiVariables {
                linux_runner: Some("factory-linux".into()),
                ..Default::default()
            },
            ..Default::default()
        };
        // Yesterday every job ran on GitHub; today ci runs on slot 2 and deploy stays hosted.
        let runs = vec![
            run(1, "CI", T0 - DAY_MS),
            run(2, "CI", T0 - MIN),
            run(3, "Deploy", T0 - 2 * MIN),
        ];
        let mut jobs = vec![
            job(1, "ci", "GitHub Actions 12", "github_hosted"),
            job(
                2,
                "ci",
                "factory-linux-s2-20270101185713-ad7774",
                "self_hosted",
            ),
            job(3, "deploy", "GitHub Actions 40", "github_hosted"),
        ];
        let mixed = placement(&repo, &runs, &jobs, false);
        assert_eq!(mixed.runs_on, "mixed");
        assert_eq!(mixed.last_run_id, Some(2));
        assert_eq!(
            mixed.last_run_runners,
            [CiRunnerRef {
                name: Some("factory-linux-s2-20270101185713-ad7774".into()),
                host: Some("factory-linux".into()),
                slot: Some("2".into()),
                kind: "self_hosted".into(),
            }]
        );
        // Without the hosted deploy, only today's CI counts: our Linux, not yesterday's GitHub.
        jobs.pop();
        let linux = placement(&repo, &runs[..2], &jobs, false);
        assert_eq!(linux.runs_on, "our_linux");
        assert!(!linux.fallback_switched);
        // The fallback moved the variable to ubuntu-latest.
        let mut moved = repo.clone();
        moved.variables.linux_runner = Some("ubuntu-latest".into());
        assert!(placement(&moved, &runs, &jobs, true).fallback_switched);
    }

    #[test]
    fn capacity_measures_busy_slots_waits_and_where_jobs_ran() {
        let mut db = db();
        let at = |name: &str,
                  kind: &str,
                  id: i64,
                  created: i64,
                  started: i64,
                  completed: Option<i64>| CiJob {
            id,
            run_id: id,
            repo: "ad-engine".into(),
            name: Some("ci".into()),
            status: if completed.is_some() {
                "completed"
            } else {
                "in_progress"
            }
            .into(),
            conclusion: completed.map(|_| "success".into()),
            runner_name: Some(name.into()),
            runner_kind: kind.into(),
            created_ms: Some(created),
            started_ms: Some(started),
            completed_ms: completed,
            ..Default::default()
        };
        let now = T0;
        let s1 = "factory-linux-s1-20270101185719-0a07e4";
        let s2 = "factory-linux-s2-20270101185713-ad7774";
        let jobs = vec![
            // 20 min on slot 1 after a 1 min wait; 10 min on slot 2 after 3 min, still running.
            at(
                s1,
                "self_hosted",
                1,
                now - 31 * MIN,
                now - 30 * MIN,
                Some(now - 10 * MIN),
            ),
            at(s2, "self_hosted", 2, now - 13 * MIN, now - 10 * MIN, None),
            // 6 min on a Mac mini after 5 min; a GitHub-hosted job after 2 min.
            at(
                "mac-mini",
                "self_hosted",
                3,
                now - 25 * MIN,
                now - 20 * MIN,
                Some(now - 14 * MIN),
            ),
            at(
                "GitHub Actions 7",
                "github_hosted",
                4,
                now - 12 * MIN,
                now - 10 * MIN,
                Some(now - 5 * MIN),
            ),
        ];
        record(&mut db, &snapshot(now, jobs)).unwrap();
        // A job that left every list unfinished two hours ago is busy only until 3 min after
        // it was last seen, and a skipped job counts nowhere.
        let mut lost = snapshot(
            now - 2 * 3_600_000,
            vec![at(
                s1,
                "self_hosted",
                5,
                now - 3 * 3_600_000,
                now - 3 * 3_600_000,
                None,
            )],
        );
        let mut skipped = at(
            s2,
            "self_hosted",
            6,
            now - 50 * MIN,
            now - 50 * MIN,
            Some(now - 50 * MIN),
        );
        skipped.conclusion = Some("skipped".into());
        lost.jobs.push(skipped);
        record(&mut db, &lost).unwrap();

        let day = capacity(&db, "24h", now - DAY_MS, now, 0).unwrap();
        assert_eq!(day.bucket_ms, 4 * MIN);
        assert_eq!(day.period_ms, 3_600_000);
        let busy = |f: fn(&CiUtilizationPoint) -> f64| {
            day.utilization
                .iter()
                .map(|p| f(p) * ((p.ts_ms + day.bucket_ms).min(now) - p.ts_ms) as f64)
                .sum::<f64>()
                / MIN as f64
        };
        // 20 + 10 Linux minutes now, plus the lost job's 1 h + 3 min.
        assert!(
            (busy(|p| p.linux_busy) - 93.0).abs() < 0.1,
            "{}",
            busy(|p| p.linux_busy)
        );
        assert!((busy(|p| p.mac_busy) - 6.0).abs() < 0.1);
        let t = &day.totals;
        assert_eq!(
            (t.jobs_self_hosted, t.jobs_github_hosted, t.jobs_other),
            (4, 1, 0)
        );
        // Self-hosted waits 0 (lost job), 1, 3, 5 min: median 2 min, p95 5 min.
        assert_eq!(
            (t.wait_median_ms, t.wait_p95_ms),
            (Some(2 * MIN), Some(5 * MIN))
        );
        assert_eq!(t.hosted_wait_median_ms, Some(2 * MIN));
        assert_eq!(
            day.periods.iter().map(|p| p.jobs_self_hosted).sum::<i64>(),
            4
        );
        // 7 days: local days at UTC-5, everything today.
        let week = capacity(&db, "7d", now - 7 * DAY_MS, now, -300).unwrap();
        assert_eq!(week.period_ms, DAY_MS);
        assert_eq!(week.periods.last().unwrap().jobs_self_hosted, 4);
        let plan =
            factory_db::explain::query_plan(&db, CAPACITY_SQL, params![now - DAY_MS, now]).unwrap();
        factory_db::explain::validate(
            &plan,
            &[factory_db::explain::RequiredSearch {
                table: "ci_jobs",
                index: Some("ci_jobs_started"),
            }],
            &[],
        )
        .unwrap();
    }

    #[test]
    fn retention_keeps_recent_rows() {
        let mut db = db();
        record(
            &mut db,
            &snapshot(
                T0 - 31 * DAY_MS,
                vec![job(2, "self_hosted", T0 - 401 * DAY_MS, 1)],
            ),
        )
        .unwrap();
        record(
            &mut db,
            &snapshot(T0, vec![job(4, "self_hosted", T0 - 399 * DAY_MS, 1)]),
        )
        .unwrap();
        assert_eq!(retain(&mut db, T0).unwrap(), 2);
        let jobs: Vec<i64> = db
            .prepare("SELECT id FROM ci_jobs")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(jobs, [4]);
    }

    #[test]
    fn usage_and_history_reads_use_indexes() {
        let db = db();
        for (sql, params) in [
            (
                "SELECT repo, runner_kind, count(*) FROM ci_jobs WHERE started_ms >= ?1 AND started_ms < ?2 GROUP BY repo, runner_kind",
                vec![0_i64, 1],
            ),
            (
                "SELECT id FROM ci_jobs WHERE started_ms >= ?1 - 86400000 AND started_ms < ?2 AND local_runner IS NOT NULL",
                vec![0, 1],
            ),
        ] {
            let plan =
                factory_db::explain::query_plan(&db, sql, rusqlite::params_from_iter(params))
                    .unwrap();
            assert!(
                plan.iter().any(|line| line.contains("ci_jobs_started")),
                "{plan:?}"
            );
        }
    }

    #[test]
    fn view_marks_stale_and_merges_host_runner_state() {
        let mut store = Store::default();
        let view = store.view(T0, &[], None);
        assert_eq!(view.availability, CiAvailability::NotPublished);
        let mut snap = snapshot(T0, vec![]);
        snap.queue.section.availability = CiAvailability::Partial;
        snap.queue.items = vec![
            CiQueuedJob {
                id: 1,
                status: "queued".into(),
                stuck: true,
                ..Default::default()
            },
            CiQueuedJob {
                id: 2,
                status: "queued".into(),
                no_runner: true,
                ..Default::default()
            },
        ];
        snap.local.units = vec![CiUnit {
            unit: "amp-runner.service".into(),
            availability: CiAvailability::Available,
            n_restarts: Some(2),
            ..Default::default()
        }];
        store.apply(Read::Snapshot(Box::new(snap.clone())));
        let runner = RunnerState {
            unit: "amp-runner.service".into(),
            status: RunnerStatus::Busy,
            active_state: Some("active".into()),
            sub_state: Some("running".into()),
            restarts_15m: Some(0),
            work_processes: Some(3),
            detail: None,
        };
        let view = store.view(T0 + MIN, std::slice::from_ref(&runner), None);
        assert_eq!(view.availability, CiAvailability::Available);
        let unit = &view.local.units[0];
        assert_eq!(
            (unit.status, unit.n_restarts, unit.restarts_15m),
            (Some(RunnerStatus::Busy), Some(2), Some(0))
        );
        let input = store.alert_input(T0 + MIN).unwrap();
        assert_eq!(
            input
                .stuck
                .unwrap()
                .iter()
                .map(|j| j.id)
                .collect::<Vec<_>>(),
            [1]
        );
        // An older file never replaces the newer one held.
        assert!(
            store
                .apply(Read::Snapshot(Box::new(snapshot(T0 - MIN, vec![]))))
                .is_none()
        );
        // Stale: the view says so and the alert holds.
        assert_eq!(
            store.view(T0 + 4 * MIN, &[], None).availability,
            CiAvailability::Stale
        );
        assert!(store.alert_input(T0 + 4 * MIN).is_none());
        // A republished reading (backoff) whose GitHub data is old also holds.
        let mut republished = snap.clone();
        republished.observed_at_ms = T0 + 5 * MIN;
        store.apply(Read::Snapshot(Box::new(republished)));
        assert!(store.alert_input(T0 + 5 * MIN).unwrap().stuck.is_none());
        // A blocked queue holds too.
        let mut blocked = snap;
        blocked.observed_at_ms = T0 + 6 * MIN;
        blocked.github_observed_at_ms = Some(T0 + 6 * MIN);
        blocked.queue.section.availability = CiAvailability::Blocked;
        store.apply(Read::Snapshot(Box::new(blocked)));
        assert!(store.alert_input(T0 + 6 * MIN).unwrap().stuck.is_none());
        store.apply(Read::Failed(CiAvailability::PermissionDenied, "no".into()));
        assert_eq!(
            store.view(T0 + 6 * MIN, &[], None).availability,
            CiAvailability::PermissionDenied
        );
    }
}
