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

/// The latest snapshot in memory, and the last read failure.
#[derive(Default)]
pub struct Store {
    latest: Option<Snapshot>,
    failure: Option<(CiAvailability, String)>,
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

    /// `ci:stuck_queue` input: None (holds the alert) unless a fresh snapshot read the queue.
    pub fn alert_input(&self, now: i64) -> Option<AlertInput> {
        let snapshot = self.latest.as_ref().filter(|_| self.failure.is_none())?;
        if now - snapshot.observed_at_ms > STALE_MS
            || snapshot
                .github_observed_at_ms
                .is_none_or(|at| now - at > STALE_MS)
            || !matches!(
                snapshot.queue.section.availability,
                CiAvailability::Available | CiAvailability::Partial
            )
        {
            return None;
        }
        Some(AlertInput {
            observed_at_ms: snapshot.observed_at_ms,
            stuck: snapshot
                .queue
                .items
                .iter()
                .filter(|job| job.stuck && job.status != "in_progress")
                .cloned()
                .collect(),
        })
    }
}

/// What the alert engine reads: the queued jobs the collector flagged stuck.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AlertInput {
    pub observed_at_ms: i64,
    pub stuck: Vec<CiQueuedJob>,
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
        assert_eq!(input.stuck.iter().map(|j| j.id).collect::<Vec<_>>(), [1]);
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
        assert!(store.alert_input(T0 + 5 * MIN).is_none());
        // A blocked queue holds too.
        let mut blocked = snap;
        blocked.observed_at_ms = T0 + 6 * MIN;
        blocked.github_observed_at_ms = Some(T0 + 6 * MIN);
        blocked.queue.section.availability = CiAvailability::Blocked;
        store.apply(Read::Snapshot(Box::new(blocked)));
        assert!(store.alert_input(T0 + 6 * MIN).is_none());
        store.apply(Read::Failed(CiAvailability::PermissionDenied, "no".into()));
        assert_eq!(
            store.view(T0 + 6 * MIN, &[], None).availability,
            CiAvailability::PermissionDenied
        );
    }
}
