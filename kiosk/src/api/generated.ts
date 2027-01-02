export interface paths {
  "/v1/alerts": {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    /** Active alerts and the last 20 cleared ones, as posted to Slack `#factory-alerts`. */
    get: operations["alerts"];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  "/v1/ci": {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    /**
     * Runners, runner groups, the job queue, recent runs, routing, billing or computed
     *     job minutes, and factory-gpu's runner units and job containers, from the latest
     *     snapshot of the root CI collector. Each section carries its availability and, when
     *     GitHub refuses it, the GitHub App permission it needs.
     */
    get: operations["ci"];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  "/v1/ci/capacity": {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    /**
     * How busy factory-gpu's Linux slots and factory-mac's Mac minis were (average busy slots
     *     per bucket), and per hour (24h) or local day (7d, 30d) the jobs by where they ran and
     *     their wait from created to started (self-hosted median and p95, GitHub-hosted median).
     *     Computed from `ci.db`'s jobs, back to `history_since_ms`.
     */
    get: operations["ci_capacity"];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  "/v1/ci/daily": {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    /**
     * Runs, pass rate and failures per local day, computed from `ci.db`'s jobs (kept 400
     *     days, back to `history_since_ms`). Pass rate is success ÷ (success + failure); cancelled
     *     and skipped runs are left out. A run counts on the day it started; its result comes
     *     from the latest attempt of each job.
     */
    get: operations["ci_daily"];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  "/v1/ci/history": {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    /**
     * Queue and runner counts per collector snapshot, and the windows of jobs that ran on
     *     factory hosts, for overlaying on their resource charts.
     */
    get: operations["ci_history"];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  "/v1/deploys": {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    /**
     * Healthy component deploys on factory-gpu (component, commit, time), oldest first, from
     *     factory-deploy's log, for chart markers. History starts when factory-deploy first
     *     logged a deploy (`history_since_ms`).
     */
    get: operations["deploys"];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  "/v1/devices": {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: operations["devices_list"];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  "/v1/devices/factory-gpu": {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: operations["device_current"];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  "/v1/devices/factory-gpu/history": {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: operations["device_history"];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  "/v1/devices/{device_id}": {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    /**
     * An enrolled remote device: stale after 45 s of transport or collection age, and
     *     `unknown` until its first fresh sample since factory-api started. `factory-gpu`
     *     is served the same way at its literal path. `factory-kvm` is read over SSH by a
     *     factory-gpu timer and carries `kvm` (docs/devices.md).
     */
    get: operations["remote_device_current"];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  "/v1/devices/{device_id}/history": {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: operations["remote_device_history"];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  "/v1/devices/{device_id}/samples": {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get?: never;
    put?: never;
    /**
     * One remote sample (docs/devices-ingest.md). Checks run in the contract's order:
     *     method, Sec-Fetch-Site, credential, device binding, content type, body size,
     *     JSON and schema, then rate. Errors use ApiError, adding `error.field` and, for
     *     `unsupported_schema_version`, `accepted_schema_versions`.
     */
    post: operations["ingest_sample"];
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  "/v1/devices/{device_id}/samples/batch": {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get?: never;
    put?: never;
    /**
     * Backlog the agent could not send live (docs/devices-ingest.md, "Batch backfill"):
     *     up to 100 samples, oldest first, each validated on its own. Backfilled samples
     *     write history and recompute their hours' rollups but never update current state,
     *     health, SSE or alerts. Same credential, order of checks and rate as `/samples`.
     */
    post: operations["ingest_batch"];
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  "/v1/fleet": {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: operations["fleet"];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  "/v1/gpu": {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: operations["gpu"];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  "/v1/health": {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: operations["health"];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  "/v1/llm/usage": {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: operations["usage"];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  "/v1/network": {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    /**
     * Every registry target in layer order with its latest stored sample (null
     *     before the first tick), plus network and clock warnings.
     */
    get: operations["network"];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  "/v1/network/events": {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    /** Degraded and down episodes, newest first by started_ms then id, the open one included. */
    get: operations["network_events"];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  "/v1/network/history": {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    /**
     * 1h and 24h read raw bursts in at most 720 buckets per target; jitter is the
     *     mean of the bursts' mdev. 7d and 30d read hourly rollups; jitter is the
     *     nearest-rank p95 of each hour's mdev values. Loss is lost replies over sent.
     */
    get: operations["network_history"];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  "/v1/network/speed-tests": {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    /** Throughput tests that started within the range, for charts. */
    get: operations["network_speed_tests"];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  "/v1/pricing": {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: operations["pricing"];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  "/v1/pricing/confirm/{family}": {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get?: never;
    put?: never;
    post: operations["confirm_selection"];
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  "/v1/pricing/refresh": {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get?: never;
    put?: never;
    post: operations["refresh"];
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  "/v1/settings/ups": {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: operations["get_ups_settings"];
    put: operations["put_ups_settings"];
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  "/v1/stream": {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: operations["stream"];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  "/v1/ups": {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: operations["ups"];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  "/v1/ups/energy": {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    /**
     * Costs round half-up once per range. Coverage counts intervals between reads
     *     no more than 30s apart. An expired leading partial hour is omitted, not estimated.
     *     GPU energy uses the same covered UPS intervals and right-endpoint rounding.
     *     It is null if GPU coverage is missing or its energy exceeds the UPS load.
     */
    get: operations["ups_energy"];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  "/v1/ups/events": {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: operations["ups_events"];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  "/v1/ups/history": {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    /**
     * Raw ranges use at most 720 time buckets. All metrics expose min/avg/max;
     *     runtime is the minimum. Longer ranges include the overlapping hourly bucket.
     */
    get: operations["ups_history"];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
}
export type webhooks = Record<string, never>;
export interface components {
  schemas: {
    ActiveAlert: {
      key: string;
      /** Format: int64 */
      opened_at_ms: number;
      severity: components["schemas"]["AlertSeverity"];
      summary: string;
    };
    /** @enum {string} */
    AlertSeverity: "critical" | "warning" | "info";
    Alerts: {
      active: components["schemas"]["ActiveAlert"][];
      /** @description Last 20 cleared alerts, newest first. */
      recent: components["schemas"]["ClearedAlert"][];
    };
    ApiError: {
      error: components["schemas"]["ErrorDetail"];
    };
    /** @enum {string} */
    Availability: "available" | "unsupported" | "permission_denied" | "stale" | "error";
    BackupView: {
      availability: components["schemas"]["Availability"];
      error?: string | null;
      /** Format: int64 */
      last_attempt_ms?: number | null;
      /** Format: int64 */
      last_success_ms?: number | null;
      /** Format: int64 */
      observed_at_ms: number;
    };
    BatchIngestResult: {
      device_id: string;
      /** Format: int64 */
      received_at_ms: number;
      /** @description One result per request sample, in request order. */
      results: components["schemas"]["BatchSampleResult"][];
    };
    BatchSampleError: {
      code: string;
      field?: string | null;
      message: string;
    };
    /**
     * @description Every result tells the agent to drop the sample from its queue. Backfilled
     *     samples are history only: they never update current state, health or alerts.
     */
    BatchSampleResult: {
      /**
       * Format: int64
       * @description `sent_at_ms - received_at_ms`; null for a rejected sample.
       */
      clock_skew_ms?: number | null;
      error?: components["schemas"]["BatchSampleError"] | null;
      history_written: boolean;
      /** @description Position of the sample in the request, from 0. */
      index: number;
      /** Format: int64 */
      observed_at_ms?: number | null;
      /** @description On ignored: `duplicate`, `expired` or `clock_unsynchronized`. */
      reason?: string | null;
      /** @description `stored` (history row written), `ignored` or `rejected`. */
      result: string;
      /** Format: int64 */
      seq?: number | null;
      session_id?: string | null;
    };
    /**
     * @description The first `type=Battery` power supply. `full` and `full_design` are µAh
     *     (`charge_*`) or µWh (`energy_*`); `unit` says which.
     */
    BatteryHealth: {
      availability: components["schemas"]["Availability"];
      /** Format: int64 */
      cycle_count?: number | null;
      detail?: string | null;
      /** Format: int64 */
      full?: number | null;
      /** Format: int64 */
      full_design?: number | null;
      /**
       * Format: double
       * @description `full / full_design × 100`, 0 to 200.
       */
      health_percent?: number | null;
      /** @description `uAh` or `uWh`. */
      unit?: string | null;
    };
    Burst: {
      /** Format: int32 */
      received: number;
      rtt?: components["schemas"]["Rtt"] | null;
      /** Format: int32 */
      sent: number;
    };
    /** @description The firmware charge ceiling, read only. `source` names the attribute. */
    ChargeLimit: {
      availability: components["schemas"]["Availability"];
      detail?: string | null;
      /** Format: double */
      percent?: number | null;
      source?: string | null;
    };
    CiAuth: {
      /** @default unknown */
      availability: components["schemas"]["CiAvailability"];
      /** @default null */
      detail: string | null;
      /**
       * @description The installation token's permissions, as GitHub granted them this poll.
       * @default {}
       */
      permissions: {
        [key: string]: string;
      };
      /**
       * @description `all` or `selected`.
       * @default null
       */
      repository_selection: string | null;
    };
    /**
     * @description Whether a part of the CI snapshot could be read, and why not.
     * @enum {string}
     */
    CiAvailability:
      | "available"
      | "partial"
      | "blocked"
      | "error"
      | "rate_limited"
      | "deferred"
      | "not_configured"
      | "unsupported"
      | "not_published"
      | "permission_denied"
      | "stale"
      | "unknown";
    /** @description GitHub's billing usage report for Actions this month. */
    CiBilling: components["schemas"]["CiSection"] & {
      /** @default [] */
      items: components["schemas"]["CiBillingItem"][];
      /**
       * @description `YYYY-MM`.
       * @default null
       */
      period: string | null;
    };
    CiBillingItem: {
      /**
       * Format: double
       * @description Included minutes and other discounts.
       * @default 0
       */
      discount_usd: number;
      /**
       * Format: double
       * @default 0
       */
      gross_usd: number;
      /**
       * Format: double
       * @default 0
       */
      net_usd: number;
      /**
       * Format: double
       * @default 0
       */
      quantity: number;
      /** @default  */
      sku: string;
      /** @default null */
      unit: string | null;
    };
    /**
     * @description `GET /v1/ci/capacity`: how busy the factory's runners were and how long jobs waited,
     *     computed from `ci.db`'s jobs (kept 400 days), so it survives restarts.
     */
    CiCapacity: {
      /** Format: int64 */
      bucket_ms: number;
      /**
       * Format: int64
       * @description The earliest job start `ci.db` holds; nothing before it is known.
       */
      history_since_ms?: number | null;
      /**
       * Format: int64
       * @description 3 600 000 (hours) for 24h, 86 400 000 (local days) otherwise.
       */
      period_ms: number;
      periods: components["schemas"]["CiPeriod"][];
      range: string;
      /** Format: int64 */
      since_ms: number;
      /** @description The whole window, `start_ms` at `since_ms`. */
      totals: components["schemas"]["CiPeriod"];
      /** Format: int64 */
      utc_offset_minutes: number;
      /** @description One point per bucket from the window's start (or history's), at most 360. */
      utilization: components["schemas"]["CiUtilizationPoint"][];
    };
    CiCurrentJob: {
      /** @default null */
      job: string | null;
      /** @default null */
      repo: string | null;
      /**
       * Format: int64
       * @default null
       */
      run_id: number | null;
      /**
       * Format: int64
       * @default null
       */
      started_ms: number | null;
      /** @default null */
      url: string | null;
      /** @default null */
      workflow: string | null;
    };
    /** @description `GET /v1/ci/daily`: runs, pass rate and failures per local day, from `ci.db` jobs. */
    CiDaily: {
      /**
       * @description One entry per entry of `days`, in the same order. Always sent; optional for older
       *     servers.
       */
      breakdown?: components["schemas"]["CiDayBreakdown"][];
      /**
       * @description Each local day from the window's first day (or the day history starts) through
       *     today, oldest first; days without runs are zeros.
       */
      days: components["schemas"]["CiDay"][];
      /**
       * Format: int64
       * @description Oldest job `ci.db` holds: no run before it is known, so earlier days are absent.
       */
      history_since_ms?: number | null;
      /**
       * Format: double
       * @description success ÷ (success + failure) over the window, in percent. Null when none passed
       *     or failed.
       */
      pass_rate?: number | null;
      range: string;
      /** Format: int64 */
      since_ms: number;
      /** @description Every run that started in the window (since `since_ms`, not the first day's midnight). */
      totals: components["schemas"]["CiRunCounts"];
      /** Format: int64 */
      utc_offset_minutes: number;
    };
    /** @description One local calendar day of runs, by the day each run started. */
    CiDay: components["schemas"]["CiRunCounts"] & {
      /**
       * Format: int64
       * @description Local midnight (UTC milliseconds) at `utc_offset_minutes`.
       */
      day_start_ms: number;
      /** Format: double */
      pass_rate?: number | null;
    };
    /** @description One local day's busiest repositories and where its jobs ran. */
    CiDayBreakdown: {
      /**
       * Format: int64
       * @description The same local midnight as the matching entry of `days`.
       */
      day_start_ms: number;
      /**
       * Format: int64
       * @description The same on GitHub-hosted runners.
       */
      jobs_github_hosted: number;
      /**
       * Format: int64
       * @description Skipped jobs, other providers and jobs not yet given a runner.
       */
      jobs_other: number;
      /**
       * Format: int64
       * @description Jobs of the day's runs (their latest attempts) on self-hosted runners.
       */
      jobs_self_hosted: number;
      /**
       * @description The day's busiest repositories by runs started (finished or not), at most 3, most
       *     first; ties by name.
       */
      top_repos: components["schemas"]["CiRepoRuns"][];
    };
    /**
     * @description The factory-ci-fallback Worker's public `/status` (docs/ci-fallback.md), read by the
     *     collector every poll; `state` and `check_failing` are judged by factory-api.
     */
    CiFallback: {
      /**
       * @description Whether the collector could read `/status` this poll.
       * @default unknown
       */
      availability: components["schemas"]["CiAvailability"];
      /**
       * @description The Worker's last check errored or is over 15 min old.
       * @default false
       */
      check_failing: boolean;
      /** @default null */
      detail: string | null;
      /** @default null */
      dry_run: boolean | null;
      /** @default null */
      fallback_active: boolean | null;
      /**
       * Format: int64
       * @default null
       */
      last_check_at_ms: number | null;
      /** @default null */
      last_check_error: string | null;
      /**
       * Format: int64
       * @description factory-linux runners online and registered at the last check.
       * @default null
       */
      last_check_online: number | null;
      /**
       * Format: int64
       * @default null
       */
      last_check_total: number | null;
      /**
       * Format: int64
       * @default null
       */
      last_flip_at_ms: number | null;
      /** @default null */
      last_flip_to: string | null;
      /**
       * Format: int64
       * @description Repositories whose LINUX_RUNNER the Worker manages.
       * @default null
       */
      managed: number | null;
      /**
       * @description `self-hosted` or `hosted`.
       * @default null
       */
      mode: string | null;
      /**
       * Format: int64
       * @description When the collector read `/status`.
       * @default null
       */
      observed_at_ms: number | null;
      /**
       * @description `standby` (runners healthy, nothing moved), `active` (managed repositories run
       *     Linux jobs on GitHub-hosted runners), `dry_run` or `unknown` (unreadable or stale).
       * @default
       */
      state: string;
      /**
       * Format: int64
       * @description Managed repositories it switched to GitHub-hosted runners.
       * @default null
       */
      switched_to_hosted: number | null;
      /**
       * @description The status URL the collector read, for links.
       * @default null
       */
      url: string | null;
    };
    /**
     * @description The runners as machines and slots: GitHub's list collapsed by slot, with stale offline
     *     registrations of old ephemeral names left out of every count.
     */
    CiFleet: {
      /**
       * @description False when the runner list could not be read this poll: every count is unknown.
       * @default false
       */
      known: boolean;
      /**
       * @description factory-gpu's slots, one per `factory-linux-runner@N` unit.
       * @default []
       */
      linux: components["schemas"]["CiSlot"][];
      /**
       * Format: int64
       * @default 0
       */
      linux_busy: number;
      /**
       * Format: int64
       * @default 0
       */
      linux_online: number;
      /**
       * Format: int64
       * @description Since when fewer than every Linux slot has been online (alert after 15 min).
       * @default null
       */
      linux_short_since_ms: number | null;
      /**
       * @description factory-mac's Mac minis.
       * @default []
       */
      mac: components["schemas"]["CiSlot"][];
      /**
       * Format: int64
       * @default 0
       */
      mac_busy: number;
      /**
       * Format: int64
       * @description Since when no Mac mini has been online (alert after 15 min).
       * @default null
       */
      mac_none_since_ms: number | null;
      /**
       * Format: int64
       * @default 0
       */
      mac_online: number;
      /**
       * @description black-mac, registered only while every Mac mini is busy or offline.
       * @default []
       */
      overflow: components["schemas"]["CiSlot"][];
      /**
       * Format: int64
       * @description Offline registrations of old ephemeral Linux names GitHub has not pruned yet.
       * @default 0
       */
      stale_registrations: number;
    };
    /** @description `GET /v1/ci/history`. */
    CiHistory: {
      job_windows: components["schemas"]["CiJobWindow"][];
      /**
       * Format: int64
       * @description Oldest queue sample still stored (kept 30 days): how far back `samples` reach.
       */
      oldest_sample_ms?: number | null;
      range: string;
      /** @description Queue and runner counts, at most 360 points (bucket maximums past 6 h). */
      samples: components["schemas"]["CiSample"][];
      /** Format: int64 */
      since_ms: number;
    };
    CiInstallation: {
      /** @default unknown */
      availability: components["schemas"]["CiAvailability"];
      /** @default null */
      detail: string | null;
      /**
       * @description Repositories the installation can read.
       * @default []
       */
      repos: string[];
      /** @default null */
      repository_selection: string | null;
    };
    /** @description A job that ran on a factory host, for overlaying on its resource charts. */
    CiJobWindow: {
      /**
       * Format: int64
       * @description Null while it runs.
       */
      completed_ms?: number | null;
      conclusion?: string | null;
      /** Format: int64 */
      id: number;
      /** @description `factory-linux`, `factory-mac` or `black-mac`. */
      local_runner: string;
      name?: string | null;
      repo: string;
      runner_name?: string | null;
      /** Format: int64 */
      started_ms: number;
      workflow?: string | null;
    };
    CiLocal: {
      /** @default null */
      mac_runner: components["schemas"]["GithubRunner"] | null;
      /**
       * @default {
       *       "availability": "unknown",
       *       "containers_total": null,
       *       "detail": null,
       *       "df": null,
       *       "df_observed_at_ms": null,
       *       "job_containers": null,
       *       "observed_at_ms": null,
       *       "running": null
       *     }
       */
      podman: components["schemas"]["CiPodman"];
      /** @default [] */
      units: components["schemas"]["CiUnit"][];
    };
    /** @description Self-hosted, GitHub-hosted and Blacksmith job time, from job start to completion. */
    CiMinutes: {
      /** Format: int64 */
      blacksmith_ms: number;
      /** Format: int64 */
      github_hosted_ms: number;
      /** Format: int64 */
      jobs: number;
      /** Format: int64 */
      self_hosted_ms: number;
      /** Format: int64 */
      unknown_ms: number;
    };
    /**
     * @description Jobs that started in one hour (24 h) or local day (7 and 30 days), by where they ran,
     *     and how long they waited from created to started.
     */
    CiPeriod: {
      /**
       * Format: int64
       * @description GitHub-hosted jobs' median wait.
       */
      hosted_wait_median_ms?: number | null;
      /** Format: int64 */
      jobs_github_hosted: number;
      /**
       * Format: int64
       * @description Blacksmith and jobs whose runner is unknown.
       */
      jobs_other: number;
      /** Format: int64 */
      jobs_self_hosted: number;
      /** Format: int64 */
      start_ms: number;
      /**
       * Format: int64
       * @description Self-hosted jobs' wait, median and 95th percentile (nearest rank).
       */
      wait_median_ms?: number | null;
      /** Format: int64 */
      wait_p95_ms?: number | null;
    };
    /** @description Where a repository's jobs run now, from the latest run of each of its workflows. */
    CiPlacement: {
      /**
       * @description The fallback is active and this repository's LINUX_RUNNER is ubuntu-latest: it moved.
       * @default false
       */
      fallback_switched: boolean;
      /** @default null */
      last_run_conclusion: string | null;
      /**
       * Format: int64
       * @default null
       */
      last_run_created_ms: number | null;
      /**
       * Format: int64
       * @default null
       */
      last_run_id: number | null;
      /** @default [] */
      last_run_runners: components["schemas"]["CiRunnerRef"][];
      /** @default null */
      last_run_status: string | null;
      /** @default null */
      last_run_url: string | null;
      /** @default null */
      last_run_workflow: string | null;
      /** @default [] */
      parts: components["schemas"]["CiPlacementPart"][];
      /**
       * @description `our_linux`, `our_mac`, `ours` (both), `github`, `mixed` or `unknown`.
       * @default
       */
      runs_on: string;
    };
    /** @description Where a job of the repository's latest run of a workflow ran. */
    CiPlacementPart: {
      /** @default null */
      job: string | null;
      /**
       * @description `linux` (factory-gpu), `mac` (a Mac mini or black-mac), `github` or `other`.
       * @default
       */
      target: string;
      /** @default null */
      workflow: string | null;
    };
    /** @description Rootless podman of the gha-runner user (the factory-linux job containers). */
    CiPodman: {
      /** @default unknown */
      availability: components["schemas"]["CiAvailability"];
      /**
       * Format: int64
       * @description `podman ps -a`.
       * @default null
       */
      containers_total: number | null;
      /** @default null */
      detail: string | null;
      /**
       * @description `podman system df` by type (`images`, `containers`, `volumes`), every 5 min.
       * @default null
       */
      df: {
        [key: string]: components["schemas"]["CiPodmanDisk"];
      } | null;
      /**
       * Format: int64
       * @default null
       */
      df_observed_at_ms: number | null;
      /**
       * Format: int64
       * @description Containers labelled `factory-linux-runner=job`.
       * @default null
       */
      job_containers: number | null;
      /**
       * Format: int64
       * @default null
       */
      observed_at_ms: number | null;
      /**
       * Format: int64
       * @default null
       */
      running: number | null;
    };
    CiPodmanDisk: {
      /**
       * Format: int64
       * @default null
       */
      active: number | null;
      /**
       * Format: int64
       * @default null
       */
      bytes: number | null;
      /**
       * Format: int64
       * @default null
       */
      reclaimable_bytes: number | null;
      /**
       * Format: int64
       * @default null
       */
      total: number | null;
    };
    CiQueue: components["schemas"]["CiSection"] & {
      /** @default [] */
      items: components["schemas"]["CiQueuedJob"][];
    };
    /** @description A queued or running job and who could take it. */
    CiQueuedJob: {
      /** @default [] */
      candidate_groups: string[];
      /**
       * @description Self-hosted runners whose labels and group access match.
       * @default []
       */
      candidates: string[];
      /**
       * Format: int64
       * @default null
       */
      created_ms: number | null;
      /**
       * Format: int64
       * @default 0
       */
      id: number;
      /** @default [] */
      idle_candidates: string[];
      /**
       * @description The requested `runs-on` labels.
       * @default []
       */
      labels: string[];
      /** @default null */
      name: string | null;
      /**
       * @description Queued over 15 min with no matching self-hosted runner online.
       * @default false
       */
      no_runner: boolean;
      /** @default  */
      repo: string;
      /**
       * Format: int64
       * @default 0
       */
      run_id: number;
      /** @default null */
      runner_group: string | null;
      /**
       * @description `self_hosted`, `github_hosted`, `blacksmith` or `unknown`.
       * @default
       */
      runner_kind: string;
      /** @default null */
      runner_name: string | null;
      /**
       * Format: int64
       * @default null
       */
      started_ms: number | null;
      /**
       * @description `queued`, `in_progress`, `waiting`, `pending` or `requested`.
       * @default
       */
      status: string;
      /**
       * @description Queued over 15 min while a matching self-hosted runner is online and idle.
       * @default false
       */
      stuck: boolean;
      /** @default null */
      url: string | null;
      /**
       * Format: int64
       * @description Queued: time waited so far, as of `observed_at_ms`. Running: time it waited.
       * @default 0
       */
      wait_ms: number;
      /** @default null */
      workflow: string | null;
    };
    CiRate: {
      /** @default null */
      backoff_reason: string | null;
      /**
       * Format: int64
       * @default null
       */
      backoff_until_ms: number | null;
      /**
       * Format: int64
       * @default null
       */
      budget_per_hour: number | null;
      /**
       * Format: int64
       * @default null
       */
      limit: number | null;
      /**
       * Format: int64
       * @default null
       */
      not_modified_this_poll: number | null;
      /**
       * Format: int64
       * @default null
       */
      remaining: number | null;
      /**
       * Format: int64
       * @description Requests GitHub counted in the collector's last hour (304s are free).
       * @default null
       */
      requests_last_hour: number | null;
      /**
       * Format: int64
       * @default null
       */
      requests_this_poll: number | null;
      /**
       * Format: int64
       * @default null
       */
      reset_ms: number | null;
      /**
       * Format: int64
       * @default null
       */
      used: number | null;
    };
    CiRepo: {
      /**
       * @default {
       *       "allowed_actions": null,
       *       "availability": "unknown",
       *       "detail": null,
       *       "enabled": null,
       *       "missing_permission": null,
       *       "sha_pinning_required": null
       *     }
       */
      actions_permissions: components["schemas"]["CiRepoPermissions"];
      /**
       * @description Runner groups whose repository access includes it.
       * @default []
       */
      groups: string[];
      /**
       * @description The factory-runners app is installed on it.
       * @default false
       */
      installed: boolean;
      /** @default  */
      name: string;
      /**
       * @description Filled by factory-api from the snapshot's jobs.
       * @default {
       *       "fallback_switched": false,
       *       "last_run_conclusion": null,
       *       "last_run_created_ms": null,
       *       "last_run_id": null,
       *       "last_run_runners": [],
       *       "last_run_status": null,
       *       "last_run_url": null,
       *       "last_run_workflow": null,
       *       "parts": [],
       *       "runs_on": ""
       *     }
       */
      placement: components["schemas"]["CiPlacement"];
      /** @default false */
      private: boolean;
      /**
       * @default {
       *       "linux": {
       *         "detail": null,
       *         "latest": null,
       *         "mismatch": false,
       *         "observed": [],
       *         "target": null,
       *         "variable": null,
       *         "variable_target": null
       *       },
       *       "mac": {
       *         "detail": null,
       *         "latest": null,
       *         "mismatch": false,
       *         "observed": [],
       *         "target": null,
       *         "variable": null,
       *         "variable_target": null
       *       }
       *     }
       */
      routing: components["schemas"]["CiRouting"];
      /**
       * @description Repository-level self-hosted runners (listed in `runners`).
       * @default {
       *       "availability": "unknown",
       *       "detail": null,
       *       "missing_permission": null
       *     }
       */
      runners: components["schemas"]["CiSection"];
      /**
       * @default {
       *       "availability": "unknown",
       *       "detail": null,
       *       "missing_permission": null
       *     }
       */
      runs: components["schemas"]["CiSection"];
      /**
       * @default {
       *       "avg_duration_ms": null,
       *       "runs": 0,
       *       "success_rate": null
       *     }
       */
      stats: components["schemas"]["CiRepoStats"];
      /**
       * @default {
       *       "availability": "unknown",
       *       "detail": null,
       *       "linux_runner": null,
       *       "mac_runner": null,
       *       "missing_permission": null
       *     }
       */
      variables: components["schemas"]["CiVariables"];
    };
    CiRepoMinutes: components["schemas"]["CiMinutes"] & {
      repo: string;
    };
    CiRepoPermissions: components["schemas"]["CiSection"] & {
      /**
       * @description `all`, `local_only` or `selected`.
       * @default null
       */
      allowed_actions: string | null;
      /** @default null */
      enabled: boolean | null;
      /** @default null */
      sha_pinning_required: boolean | null;
    };
    /** @description One repository's runs on one day. */
    CiRepoRuns: {
      repo: string;
      /** Format: int64 */
      runs: number;
    };
    CiRepoStats: {
      /**
       * Format: int64
       * @default null
       */
      avg_duration_ms: number | null;
      /**
       * Format: int64
       * @description Runs shown (at most 10).
       * @default 0
       */
      runs: number;
      /**
       * Format: double
       * @description Successes over decided (success, failure, timed out, startup failure) completed runs.
       * @default null
       */
      success_rate: number | null;
    };
    /** @description Where one family of jobs (Linux or Mac) goes. */
    CiRoute: {
      /** @default null */
      detail: string | null;
      /** @default null */
      latest: string | null;
      /**
       * @description The variable names one target but recent jobs ran on another.
       * @default false
       */
      mismatch: boolean;
      /**
       * @description Targets recent completed jobs ran on.
       * @default []
       */
      observed: string[];
      /**
       * @description The variable's target, else the latest observed one.
       * @default null
       */
      target: string | null;
      /**
       * @description The LINUX_RUNNER or MAC_RUNNER repository variable, verbatim.
       * @default null
       */
      variable: string | null;
      /**
       * @description `factory-linux`, `factory-mac`, `black-mac`, `github_hosted` or `other`.
       * @default null
       */
      variable_target: string | null;
    };
    CiRouting: {
      /**
       * @default {
       *       "detail": null,
       *       "latest": null,
       *       "mismatch": false,
       *       "observed": [],
       *       "target": null,
       *       "variable": null,
       *       "variable_target": null
       *     }
       */
      linux: components["schemas"]["CiRoute"];
      /**
       * @default {
       *       "detail": null,
       *       "latest": null,
       *       "mismatch": false,
       *       "observed": [],
       *       "target": null,
       *       "variable": null,
       *       "variable_target": null
       *     }
       */
      mac: components["schemas"]["CiRoute"];
    };
    CiRun: {
      /**
       * Format: int64
       * @default null
       */
      attempt: number | null;
      /** @default null */
      branch: string | null;
      /** @default null */
      conclusion: string | null;
      /**
       * Format: int64
       * @default null
       */
      created_ms: number | null;
      /**
       * Format: int64
       * @description Completed runs: from run start to the latest job completion of the latest attempt;
       *     null while running or when its jobs are not known.
       * @default null
       */
      duration_ms: number | null;
      /** @default null */
      event: string | null;
      /**
       * Format: int64
       * @default 0
       */
      id: number;
      /** @default null */
      jobs_detail: string | null;
      /** @default null */
      path: string | null;
      /** @default  */
      repo: string;
      /**
       * @description `self_hosted`, `github_hosted`, `blacksmith`, `mixed`, or null before jobs are known.
       * @default null
       */
      runner_kind: string | null;
      /** @default null */
      sha: string | null;
      /**
       * Format: int64
       * @default null
       */
      started_ms: number | null;
      /** @default null */
      status: string | null;
      /** @default null */
      title: string | null;
      /**
       * Format: int64
       * @default null
       */
      updated_ms: number | null;
      /** @default null */
      url: string | null;
      /** @default null */
      workflow: string | null;
    };
    /** @description Finished and unfinished runs in a window, by result. */
    CiRunCounts: {
      /** Format: int64 */
      cancelled: number;
      /**
       * Format: int64
       * @description Failed, timed out or failed to start.
       */
      failure: number;
      /**
       * Format: int64
       * @description Finished runs: success + failure + cancelled + skipped.
       */
      runs: number;
      /**
       * Format: int64
       * @description Every job skipped.
       */
      skipped: number;
      /** Format: int64 */
      success: number;
      /**
       * Format: int64
       * @description Runs with a job still queued or running; not finished, not counted in `runs`.
       */
      unfinished: number;
    };
    /** @description A self-hosted runner: organization-wide, or a repository's own. */
    CiRunner: {
      /** @default false */
      busy: boolean;
      /** @default null */
      current_job: components["schemas"]["CiCurrentJob"] | null;
      /** @default false */
      ephemeral: boolean;
      /** @default null */
      group: string | null;
      /**
       * Format: int64
       * @default null
       */
      group_id: number | null;
      /**
       * Format: int64
       * @default null
       */
      id: number | null;
      /** @default [] */
      labels: string[];
      /**
       * @description The factory host it belongs to: `factory-linux` (also every ephemeral
       *     `factory-linux-<timestamp>-<hex>`), `factory-mac` or `black-mac`.
       * @default null
       */
      local_runner: string | null;
      /** @default  */
      name: string;
      /** @default null */
      os: string | null;
      /**
       * @description For a repository runner, its repository.
       * @default null
       */
      repo: string | null;
      /**
       * @description `org` or `repo`.
       * @default null
       */
      scope: string | null;
      /**
       * @description `online` or `offline`.
       * @default null
       */
      status: string | null;
      /** @default null */
      version: string | null;
    };
    CiRunnerGroup: {
      /** @default false */
      allows_public_repositories: boolean;
      /** @default false */
      default: boolean;
      /**
       * Format: int64
       * @default null
       */
      id: number | null;
      /** @default null */
      name: string | null;
      /**
       * @description The repositories of a `selected` group; null when it is `all` or unreadable.
       * @default null
       */
      repos: string[] | null;
      /** @default null */
      repos_detail: string | null;
      /** @default false */
      restricted_to_workflows: boolean;
      /** @default [] */
      runner_names: string[];
      /** @default [] */
      selected_workflows: string[];
      /**
       * @description `all`, `selected` or `private`.
       * @default null
       */
      visibility: string | null;
    };
    CiRunnerGroups: components["schemas"]["CiSection"] & {
      /** @default [] */
      items: components["schemas"]["CiRunnerGroup"][];
    };
    /** @description A runner a job used, placed on a factory machine when it is one. */
    CiRunnerRef: {
      /**
       * @description `factory-linux`, `factory-mac`, `black-mac`, or null for GitHub-hosted and others.
       * @default null
       */
      host: string | null;
      /**
       * @description `self_hosted`, `github_hosted`, `blacksmith` or `unknown`.
       * @default
       */
      kind: string;
      /** @default null */
      name: string | null;
      /** @default null */
      slot: string | null;
    };
    CiRunners: components["schemas"]["CiSection"] & {
      /** @default [] */
      items: components["schemas"]["CiRunner"][];
    };
    /** @description One snapshot's queue counts. */
    CiSample: {
      /** Format: int64 */
      in_progress: number;
      /** Format: int64 */
      no_runner: number;
      /** Format: int64 */
      queued: number;
      /** Format: int64 */
      runners_busy: number;
      /** Format: int64 */
      runners_online: number;
      /** Format: int64 */
      stuck: number;
      /** Format: int64 */
      ts_ms: number;
    };
    /** @description A section's availability and, when GitHub refuses it, the permission it needs. */
    CiSection: {
      /** @default unknown */
      availability: components["schemas"]["CiAvailability"];
      /**
       * @description GitHub's answer, verbatim (status, message and accepted permissions).
       * @default null
       */
      detail: string | null;
      /**
       * @description The GitHub App permission or installation access that would unblock it.
       * @default null
       */
      missing_permission: string | null;
    };
    /** @description One place a job can run: a factory-gpu Linux slot, a Mac mini, or the black-mac overflow. */
    CiSlot: {
      /** @default null */
      current_job: components["schemas"]["CiCurrentJob"] | null;
      /**
       * @description Why an offline slot is offline, in words.
       * @default null
       */
      detail: string | null;
      /**
       * @description `factory-linux`, `factory-mac` or `black-mac`.
       * @default
       */
      host: string;
      /**
       * @description The registration GitHub lists for it now (an ephemeral name changes every job).
       * @default null
       */
      runner_name: string | null;
      /**
       * @description `1`…`4` for factory-gpu, the runner name for a Mac.
       * @default
       */
      slot: string;
      /**
       * @description `busy`, `idle`, `offline`, or `standby` (black-mac not registered, its normal state).
       * @default
       */
      state: string;
      /**
       * @description factory-gpu's systemd unit for the slot.
       * @default null
       */
      unit: string | null;
      /** @default null */
      unit_active_state: string | null;
    };
    /** @description One factory-gpu runner unit: systemd from the collector, status from host monitoring. */
    CiUnit: {
      /** @default null */
      active_state: string | null;
      /** @default unknown */
      availability: components["schemas"]["CiAvailability"];
      /**
       * @description A factory-gpu slot's job container limits: RUNNER_CPUS and RUNNER_MEMORY (`6g`).
       * @default null
       */
      cpus: string | null;
      /** @default null */
      detail: string | null;
      /** @default null */
      memory: string | null;
      /**
       * Format: int64
       * @description systemd's NRestarts since the unit was last started by hand.
       * @default null
       */
      n_restarts: number | null;
      /**
       * Format: int64
       * @description Automatic restarts in the last 15 min (host monitoring).
       * @default null
       */
      restarts_15m: number | null;
      /**
       * Format: int64
       * @description When the unit last became active.
       * @default null
       */
      since_ms: number | null;
      /** @default null */
      status: components["schemas"]["RunnerStatus"] | null;
      /** @default null */
      sub_state: string | null;
      /** @default  */
      unit: string;
    };
    /** @description Job minutes computed from the jobs factory-api has recorded, not GitHub billing. */
    CiUsage: {
      /**
       * Format: int64
       * @description The earliest job start recorded: totals cover only jobs seen since then, and
       *     only repositories the app can read.
       */
      history_since_ms?: number | null;
      last_30d: components["schemas"]["CiUsageWindow"];
      /** @description The current calendar month (UTC). */
      month: components["schemas"]["CiUsageWindow"];
    };
    CiUsageWindow: {
      /** Format: int64 */
      end_ms: number;
      repos: components["schemas"]["CiRepoMinutes"][];
      /** Format: int64 */
      start_ms: number;
      total: components["schemas"]["CiMinutes"];
    };
    /**
     * @description Busy factory slots over one bucket: job time divided by the bucket's length, so 1.5
     *     means one and a half slots busy on average.
     */
    CiUtilizationPoint: {
      /**
       * Format: double
       * @description factory-gpu's Linux slots.
       */
      linux_busy: number;
      /**
       * Format: double
       * @description factory-mac's Mac minis.
       */
      mac_busy: number;
      /**
       * Format: double
       * @description black-mac.
       */
      overflow_busy: number;
      /** Format: int64 */
      ts_ms: number;
    };
    CiVariables: components["schemas"]["CiSection"] & {
      /** @default null */
      linux_runner: string | null;
      /** @default null */
      mac_runner: string | null;
    };
    /** @description `GET /v1/ci`: every CI section in one read. */
    CiView: {
      auth: components["schemas"]["CiAuth"];
      /** @description The snapshot itself: available, not_published, stale, permission_denied or error. */
      availability: components["schemas"]["CiAvailability"];
      billing: components["schemas"]["CiBilling"];
      detail?: string | null;
      /** @description Collector errors this poll, verbatim. */
      errors: string[];
      /** @description The GitHub-hosted safety net for factory-linux. Always sent; optional for older servers. */
      fallback?: components["schemas"]["CiFallback"];
      /** @description The runners as factory machines and slots. Always sent; optional for older servers. */
      fleet?: components["schemas"]["CiFleet"];
      /**
       * Format: int64
       * @description When GitHub was last read (older than `observed_at_ms` while backing off).
       */
      github_observed_at_ms?: number | null;
      groups: components["schemas"]["CiRunnerGroups"];
      installation: components["schemas"]["CiInstallation"];
      /** Format: int64 */
      interval_ms: number;
      local: components["schemas"]["CiLocal"];
      /**
       * Format: int64
       * @description When the collector last ran.
       */
      observed_at_ms?: number | null;
      org?: string | null;
      queue: components["schemas"]["CiQueue"];
      rate: components["schemas"]["CiRate"];
      repos: components["schemas"]["CiRepo"][];
      runners: components["schemas"]["CiRunners"];
      /** @description The last 10 runs per repository, newest first. */
      runs: components["schemas"]["CiRun"][];
      usage?: components["schemas"]["CiUsage"] | null;
      usage_detail?: string | null;
    };
    ClearedAlert: {
      /** Format: int64 */
      cleared_at_ms: number;
      key: string;
      /** Format: int64 */
      opened_at_ms: number;
      severity: components["schemas"]["AlertSeverity"];
      summary: string;
    };
    ClockView: {
      availability: components["schemas"]["Availability"];
      /** Format: int64 */
      observed_at_ms: number;
      synchronized?: boolean | null;
    };
    CollectorHealth: {
      detail?: string | null;
      drives: components["schemas"]["Availability"];
      /** Format: int64 */
      fast_interval_ms: number;
      fast_ok: boolean;
      filesystems: components["schemas"]["Availability"];
      /** Format: int64 */
      last_fast_ms?: number | null;
      /** Format: int64 */
      last_slow_ms?: number | null;
      /** Format: int64 */
      slow_interval_ms: number;
      smart: components["schemas"]["Availability"];
    };
    Cooling: {
      fans: components["schemas"]["NamedMetric"][];
      fans_availability: components["schemas"]["Availability"];
      temperatures: components["schemas"]["NamedMetric"][];
      temperatures_availability: components["schemas"]["Availability"];
    };
    Cpu: {
      iowait: components["schemas"]["Metric"];
      load1: components["schemas"]["Metric"];
      load15: components["schemas"]["Metric"];
      load5: components["schemas"]["Metric"];
      temperature: components["schemas"]["Metric"];
      utilization: components["schemas"]["Metric"];
    };
    CrashReport: {
      /** Format: int64 */
      at_ms: number;
      /** @description Process name from the report file name. */
      process: string;
    };
    /** @description `.ips` and `.crash` reports in the system and CI user's DiagnosticReports. */
    CrashReports: {
      availability: components["schemas"]["Availability"];
      detail?: string | null;
      /**
       * Format: int64
       * @description Reports written in the last 24 h.
       */
      last_24h?: number | null;
      /** Format: int64 */
      observed_at_ms: number;
      /** @description The newest, at most 8. */
      recent: components["schemas"]["CrashReport"][];
    };
    /**
     * @description factory-api's own record of the dashboard a device shows: when its browser last
     *     fetched dashboard data (any successful `GET /v1/…` or `/version.json` from one of
     *     the device's tailnet addresses, as Tailscale Serve reports them). Server-owned.
     */
    DashboardRefresh: {
      /** @description `unsupported` until the device's address is known. */
      availability: components["schemas"]["Availability"];
      detail?: string | null;
      /** Format: int64 */
      last_refresh_ms?: number | null;
      /**
       * Format: int64
       * @description factory-api start: no refresh before it is known.
       */
      tracking_since_ms: number;
    };
    /**
     * @description The writable data volume (`/System/Volumes/Data`). APFS volumes share their
     *     container, so `size_bytes` is the container and `free_bytes` what any volume in it
     *     can still use.
     */
    DataVolume: {
      availability: components["schemas"]["Availability"];
      detail?: string | null;
      /** Format: int64 */
      free_bytes?: number | null;
      /**
       * Format: double
       * @description `free_bytes / size_bytes`, 0 to 100.
       */
      free_percent?: number | null;
      mountpoint?: string | null;
      /** Format: int64 */
      observed_at_ms: number;
      /** Format: int64 */
      size_bytes?: number | null;
    };
    /** @description One component that passed its health probes at a commit. */
    DeployEvent: {
      /** @description A deploy/components.conf name, such as factory-api or kiosk. */
      component: string;
      /** Format: int64 */
      deployed_at_ms: number;
      /** @description The full commit SHA. */
      sha: string;
    };
    /** @description `GET /v1/deploys`. */
    Deploys: {
      /** @description Oldest first. */
      events: components["schemas"]["DeployEvent"][];
      /**
       * Format: int64
       * @description Oldest stored deploy: no deploy before it is known.
       */
      history_since_ms?: number | null;
      range: string;
      /** Format: int64 */
      since_ms: number;
    };
    /** @description Size of the CI user's `~/Library/Developer/Xcode/DerivedData`. */
    DerivedData: {
      availability: components["schemas"]["Availability"];
      /** Format: int64 */
      bytes?: number | null;
      detail?: string | null;
      /** Format: int64 */
      observed_at_ms: number;
    };
    DeviceHistory: {
      device_id: string;
      /**
       * @description Used % per mountpoint, stored in history.db at most once a minute: 1h and 24h
       *     in at most 360 buckets of raw samples, 7d and 30d one point per stored hour.
       *     Empty before the first stored sample and for devices without filesystems.
       */
      filesystems?: components["schemas"]["FilesystemHistory"][];
      /**
       * Format: int64
       * @description Oldest stored filesystem hour for this device: how far back `filesystems` reach.
       */
      filesystems_since_ms?: number | null;
      /** Format: int64 */
      generated_at_ms: number;
      /**
       * Format: int64
       * @description Oldest hourly rollup stored for this device: history reaches back this far.
       *     Null before the first sample.
       */
      hourly_since_ms?: number | null;
      /**
       * @description factory-kvm kvmd samples (temperature, memory, throttling flags), one a minute,
       *     stored and served like `monitoring`. Empty for every other device.
       */
      kvm?: components["schemas"]["KvmPoint"][];
      /**
       * Format: int64
       * @description Oldest kvmd sample or stored hour.
       */
      kvm_since_ms?: number | null;
      /**
       * @description factory-mac's macOS health (data volume free space, memory and thermal pressure,
       *     failed launchd jobs, crash reports, updates, Time Machine, runner, DerivedData,
       *     simulators), live and backfilled samples, stored and served like `monitoring`.
       *     Empty for devices that send no macos block.
       */
      macos?: components["schemas"]["MacPoint"][];
      /**
       * Format: int64
       * @description Oldest macOS sample or stored hour.
       */
      macos_since_ms?: number | null;
      /**
       * @description factory-gpu host monitoring (pressure, journal error rate, Ollama latency, runner
       *     state). Stored in history.db, so it survives restarts: 1h and 24h come from the
       *     last 24 h held in memory (24h bucketed to about 360 points); 7d and 30d are one
       *     point per stored hour with `ts_ms` at the hour start. Empty for remote devices.
       */
      monitoring?: components["schemas"]["MonitoringPoint"][];
      /**
       * Format: int64
       * @description Oldest host monitoring collection or stored hour: how far back it reaches.
       */
      monitoring_since_ms?: number | null;
      /**
       * @description Console platform health (battery, temperatures, throttling, memory pressure,
       *     OOM kills, failed units, kiosk, SSD wear), live and backfilled samples, stored
       *     and served like `monitoring`. Empty for devices that send no platform block.
       */
      platform?: components["schemas"]["PlatformPoint"][];
      /**
       * Format: int64
       * @description Oldest platform sample or stored hour.
       */
      platform_since_ms?: number | null;
      /** @description Raw buckets for 1h; hourly rollups for 24h, 7d and 30d (at most 744 points). */
      points: components["schemas"]["DevicePoint"][];
      range: string;
    };
    DeviceList: {
      devices: components["schemas"]["DeviceSummary"][];
      /** Format: int64 */
      generated_at_ms: number;
    };
    DeviceMetric: {
      /** Format: double */
      avg?: number | null;
      /** Format: double */
      max?: number | null;
      /** Format: double */
      min?: number | null;
    };
    DevicePoint: {
      cpu_percent: components["schemas"]["DeviceMetric"];
      cpu_temp_c: components["schemas"]["DeviceMetric"];
      disk_read_bps: components["schemas"]["DeviceMetric"];
      disk_write_bps: components["schemas"]["DeviceMetric"];
      load1: components["schemas"]["DeviceMetric"];
      memory_used_bytes: components["schemas"]["DeviceMetric"];
      net_rx_bps: components["schemas"]["DeviceMetric"];
      net_tx_bps: components["schemas"]["DeviceMetric"];
      /** Format: int64 */
      sample_count: number;
      /** Format: int64 */
      ts_ms: number;
    };
    /**
     * @description Request body of `POST /v1/devices/{device_id}/samples/batch`: backlog the agent
     *     could not send live, oldest first. Each sample follows the single-sample contract.
     */
    DeviceSampleBatchV1: {
      /** @description 1 to 100 samples. */
      samples: components["schemas"]["DeviceSampleV1"][];
    };
    /**
     * @description Request body of `POST /v1/devices/{device_id}/samples`, schema version 1
     *     (docs/devices-ingest.md, "Sample fields"). The handler validates the raw JSON
     *     itself with the contract's error codes; this type documents the shape, and a
     *     test proves the contract examples fit it. Unknown fields are ignored, and the
     *     server-owned fields `health`, `gpus`, `generated_at_ms`, `warnings`,
     *     `maintenance.services` and `maintenance.ups` are rejected.
     */
    DeviceSampleV1: {
      agent: components["schemas"]["SampleAgent"];
      collector: components["schemas"]["CollectorHealth"];
      cooling: components["schemas"]["Cooling"];
      cpu: components["schemas"]["Cpu"];
      /** @description Must equal the path id and the credential's device. */
      device_id: string;
      disk_io: components["schemas"]["DiskIo"];
      /** @description At most 16. */
      drives: components["schemas"]["Drive"][];
      /** @description At most 32. */
      filesystems: components["schemas"]["Filesystem"][];
      identity: components["schemas"]["HostIdentity"];
      macos?: components["schemas"]["MacOs"] | null;
      maintenance: components["schemas"]["SampleMaintenance"];
      memory: components["schemas"]["Ram"];
      network: components["schemas"]["Network"];
      /**
       * Format: int64
       * @description Device wall clock (Unix ms) when the fast sample was taken.
       */
      observed_at_ms: number;
      platform?: components["schemas"]["Platform"] | null;
      power?: components["schemas"]["Power"] | null;
      queue?: components["schemas"]["SampleQueue"] | null;
      /**
       * Format: int64
       * @description Only `1` is accepted.
       * @example 1
       */
      schema_version: number;
      /**
       * Format: int64
       * @description Device wall clock (Unix ms) when this attempt was sent.
       */
      sent_at_ms: number;
      /**
       * Format: int64
       * @description Per-session counter, 1 to 2^53 − 1.
       */
      seq: number;
      /**
       * Format: uuid
       * @description Random UUID v4 per agent process start.
       */
      session_id: string;
    };
    DeviceSummary: {
      device_id: string;
      health: components["schemas"]["HealthStatus"];
      href: string;
      /** @description Same as `DeviceView.satellite`. */
      satellite?: boolean;
    };
    DeviceView: {
      dashboard_refresh?: components["schemas"]["DashboardRefresh"] | null;
      device: components["schemas"]["HostSnapshot"];
      /** Format: int64 */
      generated_at_ms: number;
      ingest?: components["schemas"]["IngestView"] | null;
      kvm?: components["schemas"]["KvmView"] | null;
      maintenance?: components["schemas"]["NodeMaintenance"] | null;
      monitoring?: components["schemas"]["HostMonitoring"] | null;
      /**
       * @description True for a satellite node (`satellite = true` in the fleet config): optional
       *     to the factory, so its problems only warn and its being off is expected.
       */
      satellite?: boolean;
      warnings: string[];
    };
    DiskIo: {
      read: components["schemas"]["Metric"];
      write: components["schemas"]["Metric"];
    };
    Drive: {
      available_spare: components["schemas"]["Metric"];
      id: string;
      kernel: string;
      media_critical: boolean;
      media_errors: components["schemas"]["Metric"];
      model?: string | null;
      size: components["schemas"]["Metric"];
      smart: components["schemas"]["SmartStatus"];
      /** Format: double */
      spare_threshold_percent?: number | null;
      temperature: components["schemas"]["Metric"];
      /** Format: int64 */
      unsafe_shutdowns?: number | null;
    };
    ErrorDetail: {
      code: string;
      message: string;
    };
    FailedUnit: {
      name: string;
      /** @description systemd `UnitFileState`, such as `enabled`, `static` or `disabled`. */
      unit_file_state?: string | null;
    };
    /** @description `systemctl list-units --state=failed`, without transient `systemd-run` units. */
    FailedUnits: {
      availability: components["schemas"]["Availability"];
      detail?: string | null;
      /** @description At most 64. */
      failed: components["schemas"]["FailedUnit"][];
    };
    Family: {
      family: string;
      pending?: components["schemas"]["Selection"] | null;
      rates?: components["schemas"]["Rates"] | null;
      selected?: components["schemas"]["Selection"] | null;
    };
    /** @description Fan speeds in `rpm`. `unsupported` when macOS offers no reader without a new tool. */
    Fans: {
      availability: components["schemas"]["Availability"];
      detail?: string | null;
      /** @description At most 8. */
      fans: components["schemas"]["NamedMetric"][];
      /** Format: int64 */
      observed_at_ms: number;
    };
    Filesystem: {
      fill?: components["schemas"]["FilesystemFill"] | null;
      fstype: string;
      id: string;
      inodes_used_percent: components["schemas"]["Metric"];
      mountpoint: string;
      size: components["schemas"]["Metric"];
      source: string;
      used: components["schemas"]["Metric"];
      used_percent: components["schemas"]["Metric"];
    };
    FilesystemFill: {
      /**
       * Format: double
       * @description Used-space change per hour over the window; negative while shrinking.
       */
      bytes_per_hour: number;
      /**
       * Format: double
       * @description Hours until full at that rate; null unless growing.
       */
      hours_to_full?: number | null;
      /**
       * @description At least two thirds of the window's sample intervals grew, so the rate is a
       *     trend rather than one large write.
       */
      sustained: boolean;
      /**
       * Format: int64
       * @description Span of the samples the rate covers, at most 2 h.
       */
      window_ms: number;
    };
    /** @description One mountpoint's used % over the range. */
    FilesystemHistory: {
      mountpoint: string;
      points: components["schemas"]["FilesystemPoint"][];
    };
    FilesystemPoint: {
      /** Format: int64 */
      sample_count: number;
      /** Format: int64 */
      ts_ms: number;
      used_percent: components["schemas"]["DeviceMetric"];
    };
    Fleet: {
      /** Format: int64 */
      generated_at_ms: number;
      nodes: components["schemas"]["Node"][];
    };
    FleetChange: {
      node: string;
      ok: boolean;
      service: string;
    };
    /**
     * @description The CI runner's launchd job: factory-mac's `tech.metacomet.factory-mac-runner`
     *     supervisor daemon, or a GitHub `actions.runner.*` daemon or CI-user agent.
     */
    GithubRunner: {
      /** @description `unsupported` when no runner is installed. */
      availability: components["schemas"]["Availability"];
      /** @description `Runner.Worker` is running: a job is executing. */
      busy?: boolean | null;
      /** @description When available: the other installed runner jobs and their launchd state. */
      detail?: string | null;
      /** @description The job launchd runs, else the first loaded, else the first installed. */
      label?: string | null;
      /** Format: int64 */
      observed_at_ms: number;
      /** @description `Runner.Listener` is running: connected to GitHub as far as this host knows. */
      online?: boolean | null;
    };
    Gpu: {
      current?: components["schemas"]["GpuCurrent"] | null;
      details?: components["schemas"]["GpuDetails"] | null;
      history: components["schemas"]["GpuHistory"][];
      loaded_models: string[];
    };
    GpuCurrent: {
      /** Format: double */
      memory_total_mib: number;
      /** Format: double */
      memory_used_mib: number;
      /** Format: double */
      power_w: number;
      /** Format: double */
      temperature_c: number;
      /** Format: int64 */
      ts_ms: number;
      /** Format: double */
      utilization_percent: number;
    };
    /** @description One extended GPU 0 reading, or a bucket of readings for ranges past 1 h. */
    GpuDetailPoint: {
      /**
       * @description Named `clocks_event_reasons.active` bits (gpu_idle, sw_power_cap,
       *     hw_slowdown, hw_thermal_slowdown, hw_power_brake_slowdown, ...). A bucket
       *     lists every reason active in any of its readings. Null when unreported.
       */
      clock_event_reasons?: string[] | null;
      /** Format: double */
      clock_graphics_max_mhz?: number | null;
      /** Format: double */
      clock_graphics_mhz?: number | null;
      /** Format: double */
      clock_memory_max_mhz?: number | null;
      /** Format: double */
      clock_memory_mhz?: number | null;
      /** Format: double */
      clock_sm_max_mhz?: number | null;
      /** Format: double */
      clock_sm_mhz?: number | null;
      /** Format: double */
      decoder_percent?: number | null;
      /** Format: double */
      encoder_percent?: number | null;
      /** Format: double */
      fan_percent?: number | null;
      /**
       * Format: int32
       * @description Current PCIe link. The driver drops it to gen 1 when the bus is idle, so
       *     current versus max is only meaningful under PCIe load.
       */
      pcie_gen?: number | null;
      /** Format: int32 */
      pcie_gen_max?: number | null;
      /** Format: int32 */
      pcie_width?: number | null;
      /** Format: int32 */
      pcie_width_max?: number | null;
      /** Format: double */
      power_limit_w?: number | null;
      /** Format: double */
      power_w: number;
      /**
       * Format: int32
       * @description Performance state number (P0 fastest; P8 is the normal idle state).
       */
      pstate?: number | null;
      /** Format: int64 */
      ts_ms: number;
      /** Format: double */
      utilization_percent: number;
    };
    GpuDetails: {
      current?: components["schemas"]["GpuDetailPoint"] | null;
      flags: components["schemas"]["GpuFlag"][];
      /**
       * @description Read from meter's database, so it survives restarts. 1h and 24h use raw
       *     readings (meter keeps them 7 days); 24h is bucketed to about 360 points.
       *     7d and 30d use meter's hourly summaries (kept indefinitely), one point per
       *     hour with `ts_ms` at the hour start.
       */
      history: components["schemas"]["GpuDetailPoint"][];
      /**
       * Format: int64
       * @description Oldest raw extended reading meter still stores.
       */
      history_since_ms?: number | null;
      /** @description Compute processes and their GPU memory; null when nvidia-smi could not list them. */
      processes?: components["schemas"]["GpuProcess"][] | null;
      /**
       * Format: int64
       * @description Oldest basic GPU sample meter stores (hourly summaries included): how far
       *     back `/v1/gpu` history reaches. Null before the first sample.
       */
      samples_since_ms?: number | null;
      /** @description The meter sampler's health and GPU PCI presence. */
      status: components["schemas"]["GpuSamplerStatus"];
    };
    /** @description Advisory verdict text; flags never page. */
    GpuFlag: {
      detail: string;
      /** @description `pstate_not_idle` or `hw_slowdown`. */
      key: string;
      /** Format: int64 */
      since_ms: number;
    };
    GpuHistory: {
      /** Format: double */
      memory_used_mib: number;
      /** Format: double */
      power_w: number;
      /** Format: double */
      temperature_c: number;
      /** Format: int64 */
      ts_ms: number;
      /** Format: double */
      utilization_percent: number;
    };
    /** @description One `nvidia-smi --query-compute-apps` row. */
    GpuProcess: {
      /** Format: int32 */
      pid: number;
      process_name: string;
      /**
       * Format: double
       * @description `None` when the driver does not report it (`[N/A]`).
       */
      used_memory_mib?: number | null;
    };
    /** @description The meter GPU sampler's own health, independent of whether a reading exists. */
    GpuSamplerStatus: {
      /** Format: int64 */
      checked_at_ms?: number | null;
      /** Format: int32 */
      consecutive_failures: number;
      error?: string | null;
      /**
       * Format: int64
       * @description First failure of the current failing streak.
       */
      failing_since_ms?: number | null;
      /** Format: int64 */
      last_success_ms?: number | null;
      /** @description "pending" before the first attempt, then "ok" or "failed". */
      nvidia_smi: string;
      /** @description The NVIDIA display PCI addresses found, such as 0000:2b:00.0. */
      pci_devices: string[];
      /**
       * @description An NVIDIA display controller (vendor 0x10de, class 0x03xxxx) is listed under
       *     /sys/bus/pci/devices. Null when sysfs could not be read.
       */
      pci_present?: boolean | null;
    };
    GpuSlot: {
      /** Format: int64 */
      index: number;
      memory_total: components["schemas"]["Metric"];
      memory_used: components["schemas"]["Metric"];
      power: components["schemas"]["Metric"];
      temperature: components["schemas"]["Metric"];
      utilization: components["schemas"]["Metric"];
    };
    Health: {
      /** Format: int64 */
      built_at_ms: number;
      git_dirty: boolean;
      git_sha: string;
      inputs_fingerprint: string;
      /** @description SHA-256 (first 12 hex) of the whole `meter/openapi.json` used at build time. */
      meter_openapi_expected: string;
      /** @description Meter's served contract hash; null when unreachable or not reported. */
      meter_openapi_sha256?: string | null;
      meter_sync?: components["schemas"]["MeterSync"] | null;
      /**
       * @description SHA-256 (first 12 hex) of the served `/openapi.json`, byte-identical to
       *     the committed `factory-api/openapi.json` snapshot: the kiosk's API contract.
       */
      openapi_sha256: string;
      retention: components["schemas"]["RequestRetention"];
      status: string;
      /** Format: int64 */
      uptime_ms: number;
      version: string;
    };
    HealthReason: {
      detail: string;
      metric: string;
      status: components["schemas"]["HealthStatus"];
      threshold: string;
      /** Format: double */
      value?: number | null;
    };
    HealthReport: {
      reasons: components["schemas"]["HealthReason"][];
      status: components["schemas"]["HealthStatus"];
    };
    /** @enum {string} */
    HealthStatus: "critical" | "warning" | "healthy" | "unknown" | "stale";
    HostIdentity: {
      boot_id?: string | null;
      hostname?: string | null;
      uptime: components["schemas"]["Metric"];
    };
    /** @description The latest 30 s host collection (factory-gpu only). */
    HostMonitoring: {
      journal_errors: components["schemas"]["JournalErrors"];
      /** Format: int64 */
      observed_at_ms: number;
      ollama: components["schemas"]["OllamaLatency"];
      pressure: components["schemas"]["Pressure"];
      runners: components["schemas"]["RunnerState"][];
      units: components["schemas"]["SystemdUnits"];
    };
    HostSnapshot: {
      collector: components["schemas"]["CollectorHealth"];
      cooling: components["schemas"]["Cooling"];
      cpu: components["schemas"]["Cpu"];
      device_id: string;
      disk_io: components["schemas"]["DiskIo"];
      drives: components["schemas"]["Drive"][];
      filesystems: components["schemas"]["Filesystem"][];
      gpus: components["schemas"]["GpuSlot"][];
      health: components["schemas"]["HealthReport"];
      identity: components["schemas"]["HostIdentity"];
      macos?: components["schemas"]["MacOs"] | null;
      maintenance: components["schemas"]["Maintenance"];
      memory: components["schemas"]["Ram"];
      network: components["schemas"]["Network"];
      /** Format: int64 */
      observed_at_ms: number;
      platform?: components["schemas"]["Platform"] | null;
      power?: components["schemas"]["Power"] | null;
    };
    IngestResult: {
      current_updated: boolean;
      device_id: string;
      history_written: boolean;
      /** Format: int64 */
      observed_at_ms: number;
      /** @description Null on stored, except `clock_unsynchronized`; `duplicate`, `out_of_order` or `expired` on ignored. */
      reason?: string | null;
      /** Format: int64 */
      received_at_ms: number;
      /** @description `stored` or `ignored`. */
      result: string;
      /** Format: int64 */
      seq: number;
      session_id: string;
    };
    IngestView: {
      agent_version?: string | null;
      /**
       * @description `clock_skew_ms` is beyond ±5 s: the device clock, not latency, is off. A flag
       *     and a view warning only; it opens no alert.
       */
      clock_skew_flagged?: boolean;
      /**
       * Format: int64
       * @description `sent_at_ms - received_at_ms` of the last accepted request, including latency.
       */
      clock_skew_ms?: number | null;
      /**
       * Format: int64
       * @description Sequence gaps within a session since factory-api started.
       */
      dropped_samples: number;
      identity_conflict: boolean;
      /**
       * Format: int64
       * @description Server clock when the last accepted sample arrived; null before the first one.
       */
      last_received_at_ms?: number | null;
      queue?: components["schemas"]["QueueView"] | null;
      /** Format: int64 */
      seq?: number | null;
      session_id?: string | null;
      /** @description Always `remote`. */
      source: string;
    };
    /** @description Journal entries at priority err or worse (0 to 3), every unit and the kernel. */
    JournalErrors: {
      availability: components["schemas"]["Availability"];
      /** @description The last hour had more than 5000 entries; the counts are a lower bound. */
      capped: boolean;
      detail?: string | null;
      /** Format: int64 */
      last_15m?: number | null;
      /** Format: int64 */
      last_hour?: number | null;
      /** @description Busiest sources over the last hour, at most five. */
      top_sources: components["schemas"]["JournalSource"][];
    };
    JournalSource: {
      /** Format: int64 */
      count: number;
      /** @description systemd unit, else syslog identifier, else command. */
      name: string;
    };
    /** @description The kiosk browser (`--kiosk` Chrome or Chromium) and the internal panel. */
    KioskState: {
      /** @description Host of the browser's `--app=` URL. */
      app_host?: string | null;
      availability: components["schemas"]["Availability"];
      backlight?: string | null;
      /** Format: double */
      backlight_percent?: number | null;
      browser_running?: boolean | null;
      browser_user?: string | null;
      detail?: string | null;
      /** @description Internal panel connector, such as `eDP-1`. */
      panel?: string | null;
      /** @description DRM `dpms`, such as `On`. */
      panel_dpms?: string | null;
      /** @description DRM `status`, such as `connected`. */
      panel_status?: string | null;
      /** @description Panel connected, enabled, DPMS On, backlight above 0 and not blanked. */
      screen_on?: boolean | null;
    };
    /** @enum {string} */
    KvmAvailability:
      | "available"
      | "unreachable"
      | "error"
      | "not_published"
      | "permission_denied"
      | "stale";
    /** @description One kvmd throttling flag: active now, or at some point since boot. */
    KvmFlag: {
      now: boolean;
      past: boolean;
    };
    /**
     * @description `hw.health` from one successful read. A value kvmd leaves out, or sends out of
     *     range, is null.
     */
    KvmHealth: {
      /** Format: double */
      cpu_percent?: number | null;
      /** Format: double */
      cpu_temp_c?: number | null;
      /** Format: int64 */
      memory_available_bytes?: number | null;
      /** Format: double */
      memory_percent?: number | null;
      /** Format: int64 */
      memory_total_bytes?: number | null;
      throttling?: components["schemas"]["KvmThrottling"] | null;
    };
    /** @description `hw.platform`, without the board serial. */
    KvmPlatform: {
      /** @description Compute module, such as `Raspberry Pi Compute Module 4 Rev 1.1`. */
      base?: string | null;
      board?: string | null;
      /** @description kvmd model, such as `v4mini`. */
      model?: string | null;
      type?: string | null;
      video?: string | null;
    };
    /** @description One helper sample, or a bucket of them for ranges past 1 h. Null: no reading. */
    KvmPoint: {
      /** @description False when no sample in the span read kvmd. */
      available: boolean;
      /** Format: double */
      cpu_percent?: number | null;
      /** Format: double */
      cpu_temp_c?: number | null;
      freq_capped?: boolean | null;
      /** Format: double */
      memory_percent?: number | null;
      throttled?: boolean | null;
      /** Format: int64 */
      ts_ms: number;
      /** @description A bucket is true if any sample had the flag active. */
      undervoltage?: boolean | null;
    };
    /**
     * @description `hw.health.throttling`: the Raspberry Pi firmware flags kvmd parses. A flag kvmd
     *     leaves out is null.
     */
    KvmThrottling: {
      freq_capped?: components["schemas"]["KvmFlag"] | null;
      /** @description kvmd's own setting: true when it ignores past flags in its health verdict. */
      ignore_past?: boolean | null;
      /** Format: int64 */
      raw_flags?: number | null;
      throttled?: components["schemas"]["KvmFlag"] | null;
      undervoltage?: components["schemas"]["KvmFlag"] | null;
    };
    /** @description `DeviceView.kvm`: factory-kvm's kvmd reading and how it was read. */
    KvmView: {
      availability: components["schemas"]["KvmAvailability"];
      /** @description Why the reading is not available. */
      detail?: string | null;
      health?: components["schemas"]["KvmHealth"] | null;
      /** Format: int64 */
      interval_ms: number;
      /**
       * Format: int64
       * @description The newest successful read since factory-api started.
       */
      last_available_ms?: number | null;
      /**
       * Format: int64
       * @description When the helper last tried to read kvmd; null before the first snapshot.
       */
      observed_at_ms?: number | null;
      platform?: components["schemas"]["KvmPlatform"] | null;
      /** @description Always `ssh`: root@factory-kvm runs curl against `/run/kvmd/kvmd.sock`. */
      transport: string;
    };
    LaunchdJob: {
      /** @description `system`, or `user` for the CI user's GUI domain. */
      domain: string;
      label: string;
      /**
       * Format: int64
       * @description `launchctl list` status: the last exit code, or the negated signal.
       */
      last_exit: number;
    };
    /** @description Loaded launchd jobs that are not running and last exited non-zero. */
    LaunchdJobs: {
      availability: components["schemas"]["Availability"];
      detail?: string | null;
      /** @description At most 32. */
      failed: components["schemas"]["LaunchdJob"][];
      /**
       * Format: int64
       * @description All of them, even past the 32 listed.
       */
      failed_count?: number | null;
      /** Format: int64 */
      observed_at_ms: number;
    };
    /**
     * @description Declaration order is registry order; diagnosis blames the first down layer, else the first failing one.
     * @enum {string}
     */
    Layer: "lan" | "wan" | "dns" | "tailnet";
    LlmRequest: {
      client_hostname: string;
      /** Format: double */
      latency_ms: number;
      model?: string | null;
      /** Format: int64 */
      output_tokens?: number | null;
      /** Format: int64 */
      prompt_tokens?: number | null;
    };
    MacOs: {
      crashes: components["schemas"]["CrashReports"];
      data_volume: components["schemas"]["DataVolume"];
      derived_data: components["schemas"]["DerivedData"];
      fans: components["schemas"]["Fans"];
      launchd: components["schemas"]["LaunchdJobs"];
      memory_pressure: components["schemas"]["MemoryPressure"];
      /** @description `hw.model`, such as `Mac16,10`. */
      model?: string | null;
      /**
       * Format: int64
       * @description Device wall clock when the block was assembled; not newer than the sample.
       */
      observed_at_ms: number;
      /** @description `kern.osversion`, such as `26C91`. */
      os_build?: string | null;
      /** @description `kern.osproductversion`, such as `27.3.1`. */
      os_version?: string | null;
      runner: components["schemas"]["GithubRunner"];
      simulators: components["schemas"]["Simulators"];
      /** @description At most 8 internal disks. */
      ssd: components["schemas"]["SsdHealth"][];
      thermal: components["schemas"]["ThermalPressure"];
      time_machine: components["schemas"]["TimeMachine"];
      updates: components["schemas"]["SoftwareUpdates"];
    };
    /**
     * @description One sample, or a bucket of them for ranges past 1 h. Levels are ranks: memory
     *     0 normal, 1 warning, 2 critical; thermal 0 nominal to 4 sleeping. A bucket keeps the
     *     mean of measurements, the most of levels and counts, `runner_online` false if any
     *     sample was, and `runner_busy` and `restart_required` true if any sample was.
     */
    MacPoint: {
      /** Format: int64 */
      crashes_24h?: number | null;
      /** Format: double */
      data_free_bytes?: number | null;
      /** Format: double */
      data_free_percent?: number | null;
      /** Format: double */
      derived_data_bytes?: number | null;
      /** Format: int64 */
      failed_jobs?: number | null;
      /** Format: double */
      memory_free_percent?: number | null;
      /** Format: int64 */
      memory_pressure_level?: number | null;
      restart_required?: boolean | null;
      runner_busy?: boolean | null;
      runner_online?: boolean | null;
      /** Format: int64 */
      simulators?: number | null;
      /** Format: int64 */
      thermal_level?: number | null;
      time_machine_running?: boolean | null;
      /** Format: int64 */
      ts_ms: number;
      /** Format: int64 */
      updates_pending?: number | null;
    };
    Maintenance: {
      backup: components["schemas"]["BackupView"];
      clock: components["schemas"]["ClockView"];
      reboot: components["schemas"]["RebootView"];
      services: components["schemas"]["Service"][];
      ups: components["schemas"]["UpsSummary"];
    };
    MaintenanceProbe_AutoUpdate:
      | ({
          apply: boolean;
          check: boolean;
        } & {
          /** @enum {string} */
          availability: "available";
        })
      | {
          /** @enum {string} */
          availability: "unsupported";
          error?: string | null;
        }
      | {
          /** @enum {string} */
          availability: "error";
          error?: string | null;
        };
    MaintenanceProbe_HeldPackages:
      | ({
          packages: string[];
        } & {
          /** @enum {string} */
          availability: "available";
        })
      | {
          /** @enum {string} */
          availability: "unsupported";
          error?: string | null;
        }
      | {
          /** @enum {string} */
          availability: "error";
          error?: string | null;
        };
    MaintenanceProbe_JournalSize:
      | ({
          /** Format: int64 */
          value: number;
        } & {
          /** @enum {string} */
          availability: "available";
        })
      | {
          /** @enum {string} */
          availability: "unsupported";
          error?: string | null;
        }
      | {
          /** @enum {string} */
          availability: "error";
          error?: string | null;
        };
    MaintenanceProbe_RebootSetting:
      | ({
          value: boolean;
        } & {
          /** @enum {string} */
          availability: "available";
        })
      | {
          /** @enum {string} */
          availability: "unsupported";
          error?: string | null;
        }
      | {
          /** @enum {string} */
          availability: "error";
          error?: string | null;
        };
    MaintenanceProbe_UpdateCounts:
      | ({
          /** Format: int64 */
          other: number;
          /** Format: int64 */
          security: number;
        } & {
          /** @enum {string} */
          availability: "available";
        })
      | {
          /** @enum {string} */
          availability: "unsupported";
          error?: string | null;
        }
      | {
          /** @enum {string} */
          availability: "error";
          error?: string | null;
        };
    /** @enum {string} */
    MaintenanceServiceState: "enabled" | "disabled" | "absent" | "unknown";
    MaintenanceServices: {
      availability: components["schemas"]["ProbeAvailability"];
      error?: string | null;
      fstrim_timer: components["schemas"]["MaintenanceServiceState"];
      smartd: components["schemas"]["MaintenanceServiceState"];
      unattended_upgrades: components["schemas"]["MaintenanceServiceState"];
    };
    MaintenanceSnapshot: {
      held: components["schemas"]["MaintenanceProbe_HeldPackages"];
      journal_bytes: components["schemas"]["MaintenanceProbe_JournalSize"];
      /** Format: int64 */
      observed_at_ms: number;
      /** Format: int32 */
      schema: number;
      services: components["schemas"]["MaintenanceServices"];
      tailscale_auto_update: components["schemas"]["MaintenanceProbe_AutoUpdate"];
      unattended_auto_reboot: components["schemas"]["MaintenanceProbe_RebootSetting"];
      updates: components["schemas"]["MaintenanceProbe_UpdateCounts"];
    };
    /** @description `kern.memorystatus_vm_pressure_level` and `kern.memorystatus_level`. */
    MemoryPressure: {
      availability: components["schemas"]["Availability"];
      detail?: string | null;
      /**
       * Format: double
       * @description Memory the kernel considers free, 0 to 100.
       */
      free_percent?: number | null;
      /** @description `normal`, `warning` or `critical`. */
      level?: string | null;
      /** Format: int64 */
      observed_at_ms: number;
    };
    /** @description Meter to API request sync, the overview's Sync row. */
    MeterSync: {
      /** @description The last sync attempt's error; null after a successful sync. */
      error?: string | null;
      /**
       * Format: int64
       * @description Time since the last successful sync, or since start before one.
       */
      lag_ms: number;
      rebuilding: boolean;
      /**
       * @description "ok" (synced under 2 min ago), "lagging" (2 to 5 min), "stalled" (over
       *     5 min, as the `meter:sync` alert), "rebuilding" (replaying request
       *     history, usage incomplete), or "starting" (no sync yet since start).
       */
      state: string;
      /**
       * Format: int64
       * @description Last successful sync; null before the first one since start.
       */
      synced_at_ms?: number | null;
    };
    Metric: {
      availability: components["schemas"]["Availability"];
      detail?: string | null;
      /** Format: int64 */
      observed_at_ms: number;
      unit: string;
      /** Format: double */
      value?: number | null;
    };
    ModelUsage: {
      /** Format: double */
      avg_gen_tps?: number | null;
      /** Format: double */
      avg_prompt_tps?: number | null;
      model?: string | null;
      /** Format: int64 */
      output_tokens: number;
      /** Format: double */
      p50_latency_ms?: number | null;
      /** Format: double */
      p95_latency_ms?: number | null;
      /** Format: int64 */
      prompt_tokens: number;
      requests: number;
      /** Format: double */
      total_load_ms: number;
    };
    /** @description One collection, or a bucket of them for ranges past 1 h. Null: unreadable. */
    MonitoringPoint: {
      amp_runner?: components["schemas"]["RunnerStatus"] | null;
      /** Format: double */
      cpu_some_avg10?: number | null;
      /** Format: double */
      io_full_avg10?: number | null;
      /** Format: double */
      io_some_avg10?: number | null;
      /**
       * Format: int64
       * @description New error-priority journal entries in this point's span.
       */
      journal_errors?: number | null;
      /** Format: double */
      journal_errors_per_min?: number | null;
      /** Format: double */
      memory_full_avg10?: number | null;
      /** Format: double */
      memory_some_avg10?: number | null;
      /**
       * Format: double
       * @description Mean successful `/api/tags` latency.
       */
      ollama_latency_ms?: number | null;
      /** @description False when any probe in the span failed. */
      ollama_ok?: boolean | null;
      /** Format: int64 */
      ts_ms: number;
    };
    NamedMetric: {
      metric: components["schemas"]["Metric"];
      name: string;
    };
    Network: {
      rx: components["schemas"]["Metric"];
      tx: components["schemas"]["Metric"];
    };
    /** @enum {string} */
    NetworkEndReason: "recovered" | "changed" | "restart";
    /**
     * @description One degraded or down episode. `state`, `layer` and `reason` are the link
     *     state it records; it is never healthy.
     */
    NetworkEvent: components["schemas"]["NetworkLinkState"] & {
      end_reason?: components["schemas"]["NetworkEndReason"] | null;
      /**
       * Format: int64
       * @description Null while the episode is open.
       */
      ended_ms?: number | null;
      /** Format: int64 */
      id: number;
      /**
       * Format: double
       * @description Peaks over the faulting layer's chosen targets while the episode lasted.
       */
      peak_loss_percent?: number | null;
      /** Format: int64 */
      peak_mdev_us?: number | null;
      /**
       * Format: int64
       * @description Average RTT; null while nothing came back.
       */
      peak_rtt_us?: number | null;
      /** Format: int64 */
      started_ms: number;
    };
    NetworkEvents: {
      /** @description Newest first: started_ms descending, then id descending. */
      events: components["schemas"]["NetworkEvent"][];
      /**
       * Format: int64
       * @description The last event's id, to pass as `before` for the next page; null on the last page.
       */
      next_before?: number | null;
    };
    NetworkHistory: {
      range: string;
      resolution: components["schemas"]["Resolution"];
      series: components["schemas"]["NetworkSeries"][];
    };
    NetworkLatency: {
      /** Format: double */
      avg?: number | null;
      /** Format: double */
      max?: number | null;
      /** Format: double */
      min?: number | null;
    };
    NetworkLinkState:
      | {
          /** @enum {string} */
          state: "healthy";
        }
      | {
          layer: components["schemas"]["Layer"];
          reason: components["schemas"]["NetworkReason"];
          /** @enum {string} */
          state: "degraded";
        }
      | {
          layer: components["schemas"]["Layer"];
          /** @enum {string} */
          state: "down";
        };
    NetworkPoint: {
      /**
       * Format: double
       * @description Raw buckets: mean of the bursts' mdev. Hourly points: nearest-rank p95.
       */
      jitter_ms?: number | null;
      /** @description Average is weighted by received replies; all null when nothing came back. */
      latency_ms: components["schemas"]["NetworkLatency"];
      /** Format: double */
      loss_percent: number;
      /** Format: int64 */
      sample_count: number;
      /** Format: int64 */
      ts_ms: number;
    };
    /** @enum {string} */
    NetworkReason: "loss" | "latency" | "jitter";
    NetworkSeries: {
      layer: components["schemas"]["Layer"];
      points: components["schemas"]["NetworkPoint"][];
      target: string;
    };
    /** @enum {string} */
    NetworkSpeedOutcome: "ok" | "failed" | "timeout";
    /** @description One stored throughput test. Rates are bits per second; latencies are average RTT to the first wan target. */
    NetworkSpeedTest: {
      /** @description Cloudflare colo code. The public IP is never stored. */
      colo?: string | null;
      /**
       * Format: int64
       * @description Nearest-rank p90 of per-request rates; null unless the outcome is ok.
       */
      download_bps?: number | null;
      /**
       * Format: int64
       * @description Bytes moved, for every outcome.
       */
      download_bytes: number;
      /**
       * Format: double
       * @description Bursts run while that direction transferred.
       */
      download_loaded_latency_ms?: number | null;
      /** Format: int64 */
      ended_ms: number;
      /** @description Always set for failed tests. */
      error?: string | null;
      /** Format: int64 */
      id: number;
      /**
       * Format: double
       * @description One burst before the transfers.
       */
      idle_latency_ms?: number | null;
      outcome: components["schemas"]["NetworkSpeedOutcome"];
      /** Format: int64 */
      started_ms: number;
      /** Format: int64 */
      upload_bps?: number | null;
      /** Format: int64 */
      upload_bytes: number;
      /** Format: double */
      upload_loaded_latency_ms?: number | null;
    };
    NetworkSpeedTests: {
      range: string;
      /** @description Oldest first. */
      tests: components["schemas"]["NetworkSpeedTest"][];
    };
    NetworkStatus: {
      device_id: string;
      /** Format: int64 */
      generated_at_ms: number;
      latest_speed_test?: components["schemas"]["NetworkSpeedTest"] | null;
      open_event?: components["schemas"]["NetworkEvent"] | null;
      /** @description The stored open event's state; healthy when none is open. */
      state: components["schemas"]["NetworkLinkState"];
      /** @description Registry order: lan, wan, dns, tailnet. */
      targets: components["schemas"]["NetworkTarget"][];
      warnings: string[];
    };
    NetworkTarget: {
      latest?: components["schemas"]["Sample"] | null;
      layer: components["schemas"]["Layer"];
      probe: components["schemas"]["ProbeKind"];
      target: string;
    };
    Node: {
      /** Format: int64 */
      last_seen_ms?: number | null;
      name: string;
      online: boolean;
      os?: string | null;
      /** @description Optional to normal operations (factory-console): offline is not a failure. */
      satellite: boolean;
      services: components["schemas"]["Service"][];
      tailscale_ip?: string | null;
    };
    NodeMaintenance:
      | (components["schemas"]["MaintenanceSnapshot"] & {
          /** @enum {string} */
          availability: "available";
        })
      | (components["schemas"]["MaintenanceSnapshot"] & {
          /** @enum {string} */
          availability: "stale";
        })
      | {
          /** @enum {string} */
          availability: "not_published";
        }
      | {
          /** @enum {string} */
          availability: "permission_denied";
          error: string;
        }
      | {
          /** @enum {string} */
          availability: "unsupported";
          error: string;
        }
      | {
          /** @enum {string} */
          availability: "error";
          error: string;
        };
    /** @description `GET /api/tags` on Ollama itself; lists installed models without loading one. */
    OllamaLatency: {
      availability: components["schemas"]["Availability"];
      detail?: string | null;
      /** Format: int32 */
      http_status?: number | null;
      /** Format: double */
      latency_ms?: number | null;
      /** Format: int64 */
      observed_at_ms: number;
    };
    /** @description Kernel OOM-killer kills since boot (`oom_kill` in `/proc/vmstat`). */
    OomKills: {
      availability: components["schemas"]["Availability"];
      /** Format: int64 */
      count?: number | null;
      detail?: string | null;
    };
    Platform: {
      battery: components["schemas"]["BatteryHealth"];
      charge_limit: components["schemas"]["ChargeLimit"];
      /** @description applesmc chassis fans, read every fast sample; never the amdgpu fan. At most 8. */
      chassis_fans: components["schemas"]["NamedMetric"][];
      /**
       * @description coretemp `Package id 0`, read every fast sample (`cpu.temperature` is the slow
       *     sample's).
       */
      cpu_package: components["schemas"]["Metric"];
      /** @description Discrete GPU (amdgpu) edge temperature. */
      gpu_temperature: components["schemas"]["Metric"];
      /** @description Running kernel release (`/proc/sys/kernel/osrelease`). */
      kernel?: string | null;
      kiosk: components["schemas"]["KioskState"];
      /** @description `/proc/pressure/memory`. */
      memory_pressure: components["schemas"]["PressureResource"];
      /**
       * Format: int64
       * @description Device wall clock when the block was read; not newer than the sample.
       */
      observed_at_ms: number;
      oom_kills: components["schemas"]["OomKills"];
      /** @description NVMe wear from the SMART snapshot, beside the drive's SMART fields. At most 16. */
      ssd: components["schemas"]["SsdWear"][];
      t2: components["schemas"]["T2Drivers"];
      throttling: components["schemas"]["Throttling"];
      units: components["schemas"]["FailedUnits"];
    };
    /**
     * @description One sample, or a bucket of them for ranges past 1 h. Event counts are the
     *     increase since the previous sample of the same boot; null across a reboot.
     */
    PlatformPoint: {
      /** Format: int64 */
      battery_cycle_count?: number | null;
      /** Format: double */
      battery_health_percent?: number | null;
      /** @description A bucket is false if any sample in it was false. */
      browser_running?: boolean | null;
      /** Format: double */
      charge_limit_percent?: number | null;
      /** Format: int64 */
      core_throttle_events?: number | null;
      /** Format: double */
      cpu_package_c?: number | null;
      /**
       * Format: int64
       * @description Failed units in the sample; a bucket reports its most.
       */
      failed_units?: number | null;
      /** Format: double */
      gpu_temp_c?: number | null;
      /** Format: double */
      memory_full_avg10?: number | null;
      /** Format: double */
      memory_some_avg10?: number | null;
      /** Format: int64 */
      oom_kills?: number | null;
      /** Format: int64 */
      package_throttle_events?: number | null;
      screen_on?: boolean | null;
      /** Format: double */
      ssd_percentage_used?: number | null;
      /** Format: int64 */
      ts_ms: number;
    };
    Power: {
      adapter_online?: boolean | null;
      availability: components["schemas"]["Availability"];
      /** Format: double */
      battery_percent?: number | null;
      /** Format: double */
      battery_power_w?: number | null;
      battery_status?: string | null;
      detail?: string | null;
      /** Format: int64 */
      observed_at_ms: number;
    };
    Pressure: {
      cpu: components["schemas"]["PressureResource"];
      io: components["schemas"]["PressureResource"];
      memory: components["schemas"]["PressureResource"];
    };
    PressureAverages: {
      /**
       * Format: double
       * @description Percent of time stalled over the last 10, 60 and 300 s.
       */
      avg10: number;
      /** Format: double */
      avg300: number;
      /** Format: double */
      avg60: number;
      /**
       * Format: int64
       * @description Total stall time since boot, microseconds.
       */
      total_us: number;
    };
    /**
     * @description One `/proc/pressure/<resource>` file. `some`: at least one task stalled;
     *     `full`: all non-idle tasks stalled (absent for CPU on older kernels).
     */
    PressureResource: {
      availability: components["schemas"]["Availability"];
      detail?: string | null;
      full?: components["schemas"]["PressureAverages"] | null;
      some?: components["schemas"]["PressureAverages"] | null;
    };
    Pricing: {
      families: components["schemas"]["Family"][];
      warnings: string[];
    };
    PricingChanged: {
      family: string;
      pending_model_id?: string | null;
    };
    /** @enum {string} */
    ProbeAvailability: "available" | "unsupported" | "error";
    /** @enum {string} */
    ProbeKind: "icmp" | "resolve" | "tcp_connect";
    /**
     * @description `ingest.queue`: a devices-agent queue report. The agent measures it just before
     *     each live upload; backfilled samples never change it.
     */
    QueueView: {
      /**
       * Format: int64
       * @description Unsent samples waiting on the device, not counting the upload that carried
       *     this report.
       */
      backlog_samples: number;
      /**
       * Format: int64
       * @description Since `since_ms`: samples never delivered because they failed the agent's
       *     local contract check, could not be written to the queue, or factory-api
       *     rejected them.
       */
      discarded_samples: number;
      /**
       * Format: int64
       * @description Since `since_ms`: unsent samples the size cap evicted.
       */
      evicted_samples: number;
      /**
       * Format: int64
       * @description Since `since_ms`: unsent samples deleted after 7 days.
       */
      expired_samples: number;
      /**
       * Format: int64
       * @description The size cap; over it the oldest unsent samples are evicted first.
       */
      max_bytes: number;
      /**
       * Format: int64
       * @description Device clock when the agent measured the queue.
       */
      observed_at_ms: number;
      /**
       * Format: int64
       * @description Age of the oldest of them at `observed_at_ms`; null when the backlog is empty.
       */
      oldest_backlog_age_ms?: number | null;
      /**
       * Format: int64
       * @description Server clock when the upload carrying this report arrived: the last upload
       *     that got through.
       */
      received_at_ms: number;
      /**
       * Format: int64
       * @description Device clock when the agent process started; the counters start there.
       */
      since_ms: number;
      /**
       * Format: int64
       * @description Every sample in the queue file, sent (kept 24 h) or not.
       */
      stored_samples: number;
      /**
       * Format: int64
       * @description Bytes the queue's rows and indexes use.
       */
      used_bytes: number;
    };
    Ram: {
      available: components["schemas"]["Metric"];
      swap_free: components["schemas"]["Metric"];
      swap_total: components["schemas"]["Metric"];
      total: components["schemas"]["Metric"];
      used: components["schemas"]["Metric"];
    };
    Rates: {
      /** Format: int64 */
      fetched_at_ms: number;
      /** Format: double */
      input_per_mtok: number;
      /** Format: double */
      output_per_mtok: number;
      source: string;
    };
    RebootView: {
      alert_due?: boolean | null;
      availability: components["schemas"]["Availability"];
      /** Format: int64 */
      consecutive_skips?: number | null;
      /** Format: int64 */
      days_pending?: number | null;
      detail?: string | null;
      /** Format: int64 */
      last_check_ms?: number | null;
      last_decision?: string | null;
      /** Format: int64 */
      pending_since_ms?: number | null;
      reboot_required?: boolean | null;
    };
    /**
     * @description Raw request retention of the API copy (MET-206): rows older than 365 days,
     *     only when the verified rollup, the cost backfill and frozen costs cover them.
     *     Runs after each five-minute rollup run.
     */
    RequestRetention: {
      /** Format: int64 */
      checked_at_ms?: number | null;
      /**
       * Format: int64
       * @description Rows with `ts_ms` strictly below this were eligible in the last run.
       */
      cutoff_ms?: number | null;
      /** @description Skip reasons, error, or a note that pruning continues next run. */
      detail?: string | null;
      /**
       * Format: int64
       * @description Lowest request ID still cached after the last run; null when empty.
       */
      oldest_retained_id?: number | null;
      /**
       * Format: int64
       * @description Last run that was allowed to prune, and the rows it deleted.
       */
      pruned_at_ms?: number | null;
      /** Format: int64 */
      pruned_rows: number;
      /**
       * Format: int64
       * @description Rows deleted by every run since this process started.
       */
      pruned_rows_since_start: number;
      /**
       * Format: int64
       * @description Start of the current streak of skipped or failed runs; alerts after 24 h.
       */
      skipped_since_ms?: number | null;
      /**
       * @description "pending" before the first run; "ok"; "skipped" when a gate is unmet;
       *     "failed" when the job errored, leaving every row in place.
       */
      status: string;
    };
    /** @enum {string} */
    Resolution: "raw" | "hourly";
    RestartingUnit: {
      active_state: string;
      /** Format: int64 */
      restarts_15m: number;
      sub_state: string;
      unit: string;
    };
    Rtt: {
      /** Format: int64 */
      avg_us: number;
      /** Format: int64 */
      max_us: number;
      /**
       * Format: int64
       * @description Jitter, as iputils computes it: the population standard deviation.
       */
      mdev_us: number;
      /** Format: int64 */
      min_us: number;
    };
    RunnerState: {
      active_state?: string | null;
      detail?: string | null;
      /**
       * Format: int64
       * @description Automatic restarts within the last 15 min.
       */
      restarts_15m?: number | null;
      status: components["schemas"]["RunnerStatus"];
      sub_state?: string | null;
      unit: string;
      /**
       * Format: int32
       * @description Processes in the unit's control group besides the runner's idle ones.
       */
      work_processes?: number | null;
    };
    /** @enum {string} */
    RunnerStatus: "busy" | "idle" | "failing" | "standby" | "stopped" | "unknown";
    Sample: components["schemas"]["Burst"] & {
      /**
       * @description What was probed: the gateway or WAN IP, the resolved name, or the
       *     resolved tailnet socket address. Null when it could not be found.
       */
      address?: string | null;
      layer: components["schemas"]["Layer"];
      target: string;
      /**
       * Format: int64
       * @description Start of the tick; every target in one tick shares it.
       */
      ts_ms: number;
    };
    SampleAgent: {
      /** @description `factory-devices-agent`, at most 64 bytes. */
      name: string;
      /** @description Agent semver, at most 64 bytes. */
      version: string;
    };
    /** @description Only the device-reported parts of maintenance; services and UPS are server-owned. */
    SampleMaintenance: {
      backup: components["schemas"]["BackupView"];
      clock: components["schemas"]["ClockView"];
      reboot: components["schemas"]["RebootView"];
    };
    /**
     * @description `queue` in a sample: the devices-agent queue report. Every count is a
     *     non-negative integer; the `*_samples` counters other than `backlog_samples` and
     *     `stored_samples` start at `since_ms`.
     */
    SampleQueue: {
      /**
       * Format: int64
       * @description Unsent samples, not counting the one this report travels with.
       */
      backlog_samples: number;
      /**
       * Format: int64
       * @description Samples never delivered: failed the local check, not stored, or rejected.
       */
      discarded_samples: number;
      /**
       * Format: int64
       * @description Unsent samples the size cap evicted.
       */
      evicted_samples: number;
      /**
       * Format: int64
       * @description Unsent samples deleted after 7 days.
       */
      expired_samples: number;
      /**
       * Format: int64
       * @description The queue's size cap in bytes.
       */
      max_bytes: number;
      /**
       * Format: int64
       * @description Device clock when the queue was measured; at most 60 s ahead of the server.
       */
      observed_at_ms: number;
      /**
       * Format: int64
       * @description Age of the oldest unsent sample at `observed_at_ms`; null when there is none.
       */
      oldest_backlog_age_ms?: number | null;
      /**
       * Format: int64
       * @description Device clock when the agent process started.
       */
      since_ms: number;
      /**
       * Format: int64
       * @description Every sample in the queue file, sent or not.
       */
      stored_samples: number;
      /**
       * Format: int64
       * @description Bytes the rows and indexes use.
       */
      used_bytes: number;
    };
    Selection: {
      /** Format: int64 */
      effective_from_ms: number;
      model_id: string;
    };
    Service: {
      /** Format: int64 */
      built_at_ms?: number | null;
      /** Format: int64 */
      checked_at_ms: number;
      detail?: string | null;
      git_dirty?: boolean | null;
      git_sha?: string | null;
      inputs_fingerprint?: string | null;
      kind: components["schemas"]["ServiceKind"];
      /** Format: double */
      latency_ms?: number | null;
      name: string;
      ok: boolean;
      target: string;
      version?: string | null;
    };
    /** @enum {string} */
    ServiceKind: "http" | "tcp" | "rdp" | "systemd";
    /** @description The CI user's simulator devices (CoreSimulator device sets). */
    Simulators: {
      availability: components["schemas"]["Availability"];
      /** Format: int64 */
      count?: number | null;
      detail?: string | null;
      /** Format: int64 */
      observed_at_ms: number;
    };
    SmartStatus: {
      availability: components["schemas"]["Availability"];
      detail?: string | null;
      /** Format: int64 */
      observed_at_ms: number;
      passed?: boolean | null;
    };
    /** @description `softwareupdate -l --no-scan`: the cached result of macOS's own scan. */
    SoftwareUpdates: {
      availability: components["schemas"]["Availability"];
      detail?: string | null;
      /** Format: int64 */
      observed_at_ms: number;
      /** Format: int64 */
      pending?: number | null;
      /** @description Any pending update needs a restart. */
      restart_required?: boolean | null;
      /** @description At most 8. */
      titles: string[];
    };
    SpendAvoided: {
      /** Format: double */
      estimated_usd: number;
      family: string;
      model_id?: string | null;
      unpriced_requests: number;
      /** Format: double */
      usd: number;
    };
    /**
     * @description `diskutil info -plist`: `SMARTStatus`. `healthy` is set only from a reported
     *     status (`Verified` true, `Failing` false); without one the drive is `unsupported`.
     */
    SsdHealth: {
      availability: components["schemas"]["Availability"];
      detail?: string | null;
      /** @description `disk0`. */
      device: string;
      healthy?: boolean | null;
      model?: string | null;
      /** Format: int64 */
      observed_at_ms: number;
      smart_status?: string | null;
    };
    SsdWear: {
      /** @description `unsupported` when the drive's SMART is not passed through. */
      availability: components["schemas"]["Availability"];
      detail?: string | null;
      kernel: string;
      /**
       * Format: double
       * @description NVMe `percentage_used`, 0 to 255; null when the drive does not report it.
       */
      percentage_used?: number | null;
      /** Format: int64 */
      unsafe_shutdowns?: number | null;
    };
    StreamEvent: {
      data: unknown;
      /** Format: int64 */
      ts_ms: number;
      /**
       * @description Named SSE event: gpu.sample, ups.sample, ups.event, network.sample, network.speedtest,
       *     llm.request, fleet.change, pricing.changed, or devices.sample. ups.sample
       *     data is UpsCurrent or null on failure. devices.sample data is a device view, or null when
       *     the collector fails. History is not in the event.
       *     ups.event data is UpsEvent, sent once when an event opens and once when it closes.
       *     Zero-length self_test events send both an open frame and a closed frame.
       *     network.sample data is the array of Sample probed by one 30-second tick.
       *     network.speedtest data is the NetworkSpeedTest row, sent once after it is stored.
       */
      type: string;
    };
    SystemdUnits: {
      availability: components["schemas"]["Availability"];
      detail?: string | null;
      /** @description Units in the failed state, every type. */
      failed: string[];
      /** @description Services with at least one automatic restart in the last 15 min. */
      restarting: components["schemas"]["RestartingUnit"][];
    };
    T2Component: {
      detail?: string | null;
      /** @description `t2bce_core`, `t2bce_vhci`, `applesmc`, `fans`, `keyboard` or `sensors`. */
      name: string;
      present: boolean;
    };
    T2Drivers: {
      availability: components["schemas"]["Availability"];
      /** @description At most 16. */
      components: components["schemas"]["T2Component"][];
      detail?: string | null;
    };
    /** @description `powermetrics --samplers thermal` (root): `Current pressure level`. */
    ThermalPressure: {
      availability: components["schemas"]["Availability"];
      detail?: string | null;
      /** @description `nominal`, `moderate`, `heavy`, `trapping` or `sleeping`. */
      level?: string | null;
      /** Format: int64 */
      observed_at_ms: number;
    };
    /**
     * @description Cumulative thermal throttle events since boot, summed per physical core and per
     *     package (`/sys/devices/system/cpu/cpu*\/thermal_throttle`).
     */
    Throttling: {
      availability: components["schemas"]["Availability"];
      /** Format: int64 */
      core_events?: number | null;
      detail?: string | null;
      /** Format: int64 */
      package_events?: number | null;
    };
    /** @description `tmutil`: `unsupported` when no destination is configured. */
    TimeMachine: {
      availability: components["schemas"]["Availability"];
      detail?: string | null;
      /** Format: int64 */
      last_backup_ms?: number | null;
      /** Format: int64 */
      observed_at_ms: number;
      running?: boolean | null;
    };
    Totals: {
      /** Format: int64 */
      output_tokens: number;
      /** Format: int64 */
      prompt_tokens: number;
      requests: number;
    };
    Ups: {
      current?: components["schemas"]["UpsCurrent"] | null;
      /** Format: int64 */
      generated_at_ms: number;
      warnings: string[];
    };
    UpsCurrent: {
      /** Format: double */
      battery_v?: number | null;
      /** Format: double */
      charge_low_percent?: number | null;
      /** Format: double */
      charge_percent?: number | null;
      /** Format: double */
      charge_warning_percent?: number | null;
      flags: string[];
      /** Format: double */
      input_v?: number | null;
      /** Format: double */
      load_nominal_w?: number | null;
      /** Format: double */
      load_percent?: number | null;
      /** Format: double */
      load_w?: number | null;
      low_battery?: boolean | null;
      model?: string | null;
      on_battery?: boolean | null;
      on_line?: boolean | null;
      /** Format: double */
      output_v?: number | null;
      replace_battery?: boolean | null;
      /** Format: int64 */
      runtime_low_s?: number | null;
      /** Format: int64 */
      runtime_s?: number | null;
      status?: string | null;
      test_result?: string | null;
      /** Format: int64 */
      ts_ms: number;
    };
    UpsEnergy: {
      /** Format: int64 */
      cost_nano_usd?: number | null;
      /** Format: double */
      coverage_percent: number;
      /** Format: int64 */
      electricity_rate_micro_usd_per_kwh?: number | null;
      /** Format: int64 */
      energy_mwh: number;
      /** Format: int64 */
      gpu_energy_mwh?: number | null;
    };
    UpsEvent: {
      detail?: string | null;
      end_reason?: string | null;
      /** Format: int64 */
      ended_ms?: number | null;
      /** Format: int64 */
      id: number;
      kind: string;
      /** Format: double */
      min_charge_percent?: number | null;
      /** Format: int64 */
      min_runtime_s?: number | null;
      /** Format: int64 */
      started_ms: number;
    };
    UpsEvents: {
      events: components["schemas"]["UpsEvent"][];
      /** Format: int64 */
      next_before_id?: number | null;
      /**
       * Format: int64
       * @description Pass both cursor fields to avoid skipping simultaneous transitions.
       */
      next_before_ms?: number | null;
    };
    UpsMetric: {
      /** Format: double */
      avg?: number | null;
      /** Format: double */
      max?: number | null;
      /** Format: double */
      min?: number | null;
    };
    UpsPoint: {
      charge_percent: components["schemas"]["UpsMetric"];
      input_v: components["schemas"]["UpsMetric"];
      load_w: components["schemas"]["UpsMetric"];
      /** Format: int64 */
      runtime_s?: number | null;
      /** Format: int64 */
      sample_count: number;
      /** Format: int64 */
      ts_ms: number;
    };
    UpsSettings: {
      /** Format: int64 */
      battery_installed_ms: number | null;
      /** Format: int64 */
      electricity_rate_micro_usd_per_kwh: number | null;
    };
    UpsSummary: {
      availability: components["schemas"]["Availability"];
      /** Format: double */
      charge_percent?: number | null;
      detail?: string | null;
      href: string;
      /** Format: int64 */
      observed_at_ms: number;
      status?: string | null;
    };
    Usage: {
      /** Format: int64 */
      generated_at_ms: number;
      models: components["schemas"]["ModelUsage"][];
      /**
       * @description True when percentiles come from merged fixed-bucket latency histograms
       *     (ranges beyond 30 days); otherwise they are exact nearest-rank values.
       */
      percentiles_approximate?: boolean;
      range: string;
      spend_avoided: components["schemas"]["SpendAvoided"][];
      totals: components["schemas"]["Totals"];
      warnings: string[];
    };
  };
  responses: never;
  parameters: never;
  requestBodies: never;
  headers: never;
  pathItems: never;
}
export type $defs = Record<string, never>;
export interface operations {
  alerts: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["Alerts"];
        };
      };
    };
  };
  ci: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["CiView"];
        };
      };
    };
  };
  ci_capacity: {
    parameters: {
      query?: {
        /** @description 24h, 7d (default) or 30d, ending now */
        range?: string;
        /** @description Local time's offset from UTC for hour and day boundaries, -840 to 840 (default 0, UTC) */
        utc_offset_minutes?: number;
      };
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["CiCapacity"];
        };
      };
      /** @description Invalid request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
      /** @description Internal error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
    };
  };
  ci_daily: {
    parameters: {
      query?: {
        /** @description 24h, 7d (default) or 30d, ending now */
        range?: string;
        /** @description Local time's offset from UTC for day boundaries, -840 to 840 (default 0, UTC); the kiosk sends the browser's */
        utc_offset_minutes?: number;
      };
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["CiDaily"];
        };
      };
      /** @description Invalid request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
      /** @description Internal error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
    };
  };
  ci_history: {
    parameters: {
      query?: {
        /** @description 1h, 24h (default), 7d, 30d (queue samples are kept 30 days; oldest_sample_ms says how far back they reach) */
        range?: string;
      };
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["CiHistory"];
        };
      };
      /** @description Invalid request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
      /** @description Internal error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
    };
  };
  deploys: {
    parameters: {
      query?: {
        /** @description 1h, 24h, 7d (default) or 30d */
        range?: string;
      };
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["Deploys"];
        };
      };
      /** @description Invalid request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
      /** @description Internal error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
    };
  };
  devices_list: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["DeviceList"];
        };
      };
    };
  };
  device_current: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["DeviceView"];
        };
      };
      /** @description Not found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
    };
  };
  device_history: {
    parameters: {
      query?: {
        /** @description 1h (default), 24h, 7d, or 30d. 24h and longer read the hourly rollups, kept indefinitely; hourly_since_ms says how far back they reach. */
        range?: string;
      };
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["DeviceHistory"];
        };
      };
      /** @description Invalid request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
      /** @description Not found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
    };
  };
  remote_device_current: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        device_id: string;
      };
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["DeviceView"];
        };
      };
      /** @description Not found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
    };
  };
  remote_device_history: {
    parameters: {
      query?: {
        /** @description 1h (default), 24h, 7d, or 30d. 24h and longer read the hourly rollups, kept indefinitely; hourly_since_ms says how far back they reach. */
        range?: string;
      };
      header?: never;
      path: {
        device_id: string;
      };
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["DeviceHistory"];
        };
      };
      /** @description Invalid request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
      /** @description Not found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
    };
  };
  ingest_sample: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        device_id: string;
      };
      cookie?: never;
    };
    /** @description Schema version 1 sample; see docs/devices-ingest.md */
    requestBody: {
      content: {
        "application/json": components["schemas"]["DeviceSampleV1"];
      };
    };
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["IngestResult"];
        };
      };
      /** @description Invalid request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
      /** @description Method not allowed */
      405: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
      /** @description Request too large */
      413: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
      /** @description Unsupported media type */
      415: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
      /** @description Too many requests */
      429: {
        headers: {
          /** @description Seconds before retrying */
          "Retry-After"?: number;
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
      /** @description Internal error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
    };
  };
  ingest_batch: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        device_id: string;
      };
      cookie?: never;
    };
    /** @description 1 to 100 schema version 1 samples, oldest first */
    requestBody: {
      content: {
        "application/json": components["schemas"]["DeviceSampleBatchV1"];
      };
    };
    responses: {
      /** @description OK; one result per sample */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["BatchIngestResult"];
        };
      };
      /** @description Invalid envelope */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
      /** @description Method not allowed */
      405: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
      /** @description Request too large */
      413: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
      /** @description Unsupported media type */
      415: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
      /** @description Too many requests */
      429: {
        headers: {
          /** @description Seconds before retrying */
          "Retry-After"?: number;
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
      /** @description Internal error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
    };
  };
  fleet: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["Fleet"];
        };
      };
    };
  };
  gpu: {
    parameters: {
      query?: {
        /** @description 1h (default), 24h, 7d, 30d. 30d is hourly before meter's 7-day raw retention; details.samples_since_ms says how far back meter's history reaches. */
        range?: string;
      };
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["Gpu"];
        };
      };
      /** @description Invalid request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
    };
  };
  health: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["Health"];
        };
      };
    };
  };
  usage: {
    parameters: {
      query?: {
        /** @description 24h (default), 7d, 30d, 365d. Percentiles are exact nearest-rank values through 30d; 365d percentiles come from merged latency histograms and set percentiles_approximate. */
        range?: string;
      };
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["Usage"];
        };
      };
      /** @description Invalid request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
    };
  };
  network: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["NetworkStatus"];
        };
      };
      /** @description Internal error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
    };
  };
  network_events: {
    parameters: {
      query?: {
        /** @description 1–200; default 50 */
        limit?: number;
        /** @description Exclusive cursor: an event id, such as the previous page's next_before. The page continues after that event in (started_ms, id) descending order; an unknown id is a 400. */
        before?: number;
      };
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["NetworkEvents"];
        };
      };
      /** @description Invalid request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
      /** @description Internal error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
    };
  };
  network_history: {
    parameters: {
      query?: {
        /** @description 1h, 24h (default), 7d, 30d */
        range?: string;
      };
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["NetworkHistory"];
        };
      };
      /** @description Invalid request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
      /** @description Internal error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
    };
  };
  network_speed_tests: {
    parameters: {
      query?: {
        /** @description 24h, 7d (default), 30d, 365d */
        range?: string;
      };
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["NetworkSpeedTests"];
        };
      };
      /** @description Invalid request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
      /** @description Internal error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
    };
  };
  pricing: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["Pricing"];
        };
      };
    };
  };
  confirm_selection: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        family: string;
      };
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["Pricing"];
        };
      };
      /** @description Not found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
      /** @description Conflict */
      409: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
    };
  };
  refresh: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["Pricing"];
        };
      };
    };
  };
  get_ups_settings: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["UpsSettings"];
        };
      };
      /** @description Internal error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
    };
  };
  put_ups_settings: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody: {
      content: {
        "application/json": components["schemas"]["UpsSettings"];
      };
    };
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["UpsSettings"];
        };
      };
      /** @description Invalid request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
      /** @description Request too large */
      413: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
      /** @description Internal error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
      /** @description Unavailable */
      503: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
    };
  };
  stream: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "text/event-stream": components["schemas"]["StreamEvent"];
        };
      };
    };
  };
  ups: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["Ups"];
        };
      };
    };
  };
  ups_energy: {
    parameters: {
      query?: {
        /** @description 1h, 24h (default), 7d, 30d, 365d */
        range?: string;
      };
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["UpsEnergy"];
        };
      };
      /** @description Invalid request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
      /** @description Internal error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
    };
  };
  ups_events: {
    parameters: {
      query?: {
        /** @description 1–200; default 50 */
        limit?: number;
        /** @description Exclusive timestamp cursor */
        before_ms?: number;
        /** @description Use with next_before_ms to page simultaneous events without loss */
        before_id?: number;
      };
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["UpsEvents"];
        };
      };
      /** @description Invalid request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
      /** @description Internal error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
    };
  };
  ups_history: {
    parameters: {
      query?: {
        /** @description 1h, 24h (default), 7d, 30d, 365d */
        range?: string;
      };
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["UpsPoint"][];
        };
      };
      /** @description Invalid request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
      /** @description Internal error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          "application/json": components["schemas"]["ApiError"];
        };
      };
    };
  };
}
