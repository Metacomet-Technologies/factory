import type { CiDaily, CiHistory, CiRange, CiRun, CiView } from "../src/api/types.ts";

const MIN = 60_000;
const ORG = "Metacomet-Technologies";
const ACTIONS = "Repository permissions → Actions: Read, with the app installed on this repository";
const VARIABLES =
  "Repository permissions → Variables: Read, with the app installed on this repository";
const ADMIN =
  "Repository permissions → Administration: Read, with the app installed on this repository";
const BILLING = "Organization permissions → Administration: Read (enhanced billing usage report)";
const LINUX = "factory-linux-20261231170512-9f3a2c";

const section = (
  availability: CiView["availability"],
  missing: string | null = null,
  detail: string | null = null,
) => ({
  availability,
  missing_permission: missing,
  detail,
});
const blocked = (missing: string, status = 404, message = "Not Found") =>
  section("blocked", missing, `HTTP ${status}: ${message}`);

function runs(now: number): CiRun[] {
  const list: CiRun[] = [];
  const workflows = ["CI", "CI", "Kiosk", "CI", "Deploy docs", "CI", "CI", "Kiosk", "CI", "CI"];
  workflows.forEach((workflow, i) => {
    const started = now - (i * 47 + 6) * MIN;
    const failed = i === 3 || i === 7;
    const hosted = i === 4;
    list.push({
      id: 9000 - i,
      repo: "factory",
      workflow,
      path: `.github/workflows/${workflow.toLowerCase().replace(" ", "-")}.yml`,
      title: [
        "Retire the relay service",
        "kiosk: summarize each device",
        "devices: report the queue",
      ][i % 3]!,
      event: i === 2 ? "pull_request" : "push",
      status: i === 0 ? "in_progress" : "completed",
      conclusion: i === 0 ? null : failed ? "failure" : "success",
      branch: "main",
      sha: `${(0x6c2adc5 - i * 7919).toString(16)}e0f1a2b3c4d5e6f708192a3b4c5d6e7f8091`.slice(
        0,
        40,
      ),
      url: `https://github.com/${ORG}/factory/actions/runs/${9000 - i}`,
      attempt: 1,
      created_ms: started - MIN,
      started_ms: started,
      updated_ms: started + (8 + i) * MIN,
      duration_ms: i === 0 ? null : (8 + i) * MIN,
      runner_kind: hosted ? "github_hosted" : "self_hosted",
      jobs_detail: null,
    });
  });
  return list;
}

/** The snapshot as GitHub answers today: runner and group reads only, plus public factory. */
export function ciFixtures(
  outage: boolean,
  range: CiRange = "24h",
): { view: CiView; history: CiHistory } {
  const now = Date.now();
  const recent = runs(now);
  const view: CiView = {
    availability: outage ? "stale" : "available",
    detail: outage
      ? "the CI collector last published 7 min ago; see journalctl -u factory-ci.service"
      : null,
    interval_ms: 60_000,
    org: ORG,
    observed_at_ms: now - (outage ? 7 * MIN : 20_000),
    github_observed_at_ms: now - (outage ? 7 * MIN : 20_000),
    auth: {
      availability: "available",
      detail: null,
      permissions: { metadata: "read", organization_self_hosted_runners: "write" },
      repository_selection: "selected",
    },
    rate: {
      limit: 5000,
      remaining: 4871,
      used: 129,
      reset_ms: now + 38 * MIN,
      requests_last_hour: 412,
      requests_this_poll: 6,
      not_modified_this_poll: 4,
      budget_per_hour: 2400,
      backoff_until_ms: null,
      backoff_reason: null,
    },
    installation: {
      availability: "available",
      repository_selection: "selected",
      repos: [],
      detail: null,
    },
    runners: {
      ...section("available"),
      items: [
        {
          id: 41,
          name: LINUX,
          os: "Linux",
          status: "online",
          busy: true,
          labels: ["self-hosted", "Linux", "X64", "factory-linux"],
          group_id: 3,
          group: "factory-linux",
          scope: "org",
          repo: null,
          ephemeral: true,
          local_runner: "factory-linux",
          version: "2.330.0",
          current_job: {
            repo: "factory",
            workflow: "CI",
            job: "rust (tests)",
            run_id: 9000,
            url: `https://github.com/${ORG}/factory/actions/runs/9000`,
            started_ms: now - 6 * MIN,
          },
        },
        {
          id: 12,
          name: "factory-mac",
          os: "macOS",
          status: "online",
          busy: false,
          labels: ["self-hosted", "macOS", "ARM64", "factory-mac"],
          group_id: 1,
          group: "Default",
          scope: "org",
          repo: null,
          ephemeral: false,
          local_runner: "factory-mac",
          version: "2.330.0",
          current_job: null,
        },
      ],
    },
    groups: {
      ...section("available"),
      items: [
        {
          id: 1,
          name: "Default",
          visibility: "all",
          default: true,
          allows_public_repositories: false,
          restricted_to_workflows: false,
          selected_workflows: [],
          repos: null,
          repos_detail: null,
          runner_names: ["factory-mac"],
        },
        {
          id: 3,
          name: "factory-linux",
          visibility: "selected",
          default: false,
          allows_public_repositories: true,
          restricted_to_workflows: false,
          selected_workflows: [],
          repos: ["factory", "pass-the-baton", "wingman"],
          repos_detail: null,
          runner_names: [LINUX],
        },
      ],
    },
    queue: {
      ...section(
        "partial",
        ACTIONS,
        "2 of 3 repositories are not readable: pass-the-baton, wingman",
      ),
      items: [
        {
          id: 77001,
          run_id: 9001,
          repo: "factory",
          workflow: "Kiosk",
          name: "devices (matrix)",
          status: "queued",
          labels: ["self-hosted", "factory-linux"],
          runner_name: null,
          runner_group: null,
          runner_kind: "self_hosted",
          created_ms: now - 4 * MIN,
          started_ms: null,
          wait_ms: 4 * MIN,
          candidates: [LINUX],
          candidate_groups: ["factory-linux"],
          idle_candidates: [],
          stuck: false,
          no_runner: false,
          url: `https://github.com/${ORG}/factory/actions/runs/9001/job/77001`,
        },
        {
          id: 77000,
          run_id: 9000,
          repo: "factory",
          workflow: "CI",
          name: "rust (tests)",
          status: "in_progress",
          labels: ["self-hosted", "factory-linux"],
          runner_name: LINUX,
          runner_group: "factory-linux",
          runner_kind: "self_hosted",
          created_ms: now - 7 * MIN,
          started_ms: now - 6 * MIN,
          wait_ms: MIN,
          candidates: [LINUX],
          candidate_groups: ["factory-linux"],
          idle_candidates: [],
          stuck: false,
          no_runner: false,
          url: `https://github.com/${ORG}/factory/actions/runs/9000/job/77000`,
        },
      ],
    },
    runs: recent,
    repos: [
      {
        name: "factory",
        private: false,
        installed: false,
        groups: ["factory-linux"],
        runs: section("available"),
        variables: {
          ...blocked(VARIABLES, 403, "Resource not accessible by integration"),
          linux_runner: null,
          mac_runner: null,
        },
        actions_permissions: {
          ...blocked(ADMIN, 403, "Resource not accessible by integration"),
          enabled: null,
          allowed_actions: null,
          sha_pinning_required: null,
        },
        runners: blocked(ADMIN, 403, "Resource not accessible by integration"),
        stats: { runs: 10, success_rate: 7 / 9, avg_duration_ms: 12.5 * MIN },
        routing: {
          linux: {
            variable: null,
            variable_target: null,
            observed: ["factory-linux", "github_hosted"],
            latest: "factory-linux",
            target: "factory-linux",
            mismatch: false,
            detail: null,
          },
          mac: {
            variable: null,
            variable_target: null,
            observed: [],
            latest: null,
            target: null,
            mismatch: false,
            detail: null,
          },
        },
      },
      ...["pass-the-baton", "wingman"].map((name) => ({
        name,
        private: true,
        installed: false,
        groups: ["Default", "factory-linux"],
        runs: blocked(ACTIONS),
        variables: { ...blocked(VARIABLES), linux_runner: null, mac_runner: null },
        actions_permissions: {
          ...blocked(ADMIN),
          enabled: null,
          allowed_actions: null,
          sha_pinning_required: null,
        },
        runners: blocked(ADMIN),
        stats: { runs: 0, success_rate: null, avg_duration_ms: null },
        routing: {
          linux: {
            variable: null,
            variable_target: null,
            observed: [],
            latest: null,
            target: null,
            mismatch: false,
            detail: null,
          },
          mac: {
            variable: null,
            variable_target: null,
            observed: [],
            latest: null,
            target: null,
            mismatch: false,
            detail: null,
          },
        },
      })),
    ],
    billing: {
      ...blocked(
        BILLING,
        403,
        "Resource not accessible by integration; GitHub says it accepts: administration=read",
      ),
      period: null,
      items: [],
    },
    usage: {
      history_since_ms: now - 9 * 86_400_000,
      month: {
        start_ms: now - 30 * 86_400_000,
        end_ms: now,
        total: {
          jobs: 412,
          self_hosted_ms: 2_940 * MIN,
          github_hosted_ms: 184 * MIN,
          blacksmith_ms: 0,
          unknown_ms: 6 * MIN,
        },
        repos: [
          {
            repo: "factory",
            jobs: 412,
            self_hosted_ms: 2_940 * MIN,
            github_hosted_ms: 184 * MIN,
            blacksmith_ms: 0,
            unknown_ms: 6 * MIN,
          },
        ],
      },
      last_30d: {
        start_ms: now - 30 * 86_400_000,
        end_ms: now,
        total: {
          jobs: 412,
          self_hosted_ms: 2_940 * MIN,
          github_hosted_ms: 184 * MIN,
          blacksmith_ms: 0,
          unknown_ms: 6 * MIN,
        },
        repos: [
          {
            repo: "factory",
            jobs: 412,
            self_hosted_ms: 2_940 * MIN,
            github_hosted_ms: 184 * MIN,
            blacksmith_ms: 0,
            unknown_ms: 6 * MIN,
          },
        ],
      },
    },
    usage_detail: null,
    local: {
      units: [
        {
          unit: "factory-linux-runner.service",
          availability: "available",
          active_state: "active",
          sub_state: "running",
          since_ms: now - 26 * 3_600_000,
          n_restarts: 3,
          restarts_15m: 0,
          status: "busy",
          detail: null,
        },
        {
          unit: "amp-runner.service",
          availability: "available",
          active_state: "active",
          sub_state: "running",
          since_ms: now - 50 * 3_600_000,
          n_restarts: 0,
          restarts_15m: 0,
          status: "idle",
          detail: null,
        },
      ],
      podman: {
        availability: "available",
        detail: null,
        observed_at_ms: now - 20_000,
        containers_total: 3,
        job_containers: 2,
        running: 1,
        df: {
          images: { total: 7, active: 1, bytes: 6_400_000_000, reclaimable_bytes: 4_100_000_000 },
          containers: { total: 3, active: 1, bytes: 210_000_000, reclaimable_bytes: 12_000_000 },
          volumes: { total: 2, active: 1, bytes: 1_900_000_000, reclaimable_bytes: 0 },
        },
        df_observed_at_ms: now - 3 * MIN,
      },
      mac_runner: {
        availability: "available",
        observed_at_ms: now - 15_000,
        label: "tech.metacomet.factory-mac-runner",
        online: true,
        busy: false,
        detail: null,
      },
    },
    errors: [],
  };
  const span = { "1h": 3_600_000, "24h": 86_400_000, "7d": 604_800_000, "30d": 2_592_000_000 }[
    range
  ];
  const points = 60;
  const history: CiHistory = {
    range,
    since_ms: now - span,
    oldest_sample_ms: now - 30 * 86_400_000,
    samples: Array.from({ length: points }, (_, i) => ({
      ts_ms: now - span + ((i + 1) * span) / points,
      runners_online: 2,
      runners_busy: i % 7 < 3 ? 1 : 0,
      queued: i % 11 === 0 ? 2 : i % 5 === 0 ? 1 : 0,
      in_progress: i % 7 < 3 ? 1 : 0,
      stuck: 0,
      no_runner: 0,
    })),
    job_windows: recent
      .filter(
        (run) =>
          run.runner_kind === "self_hosted" &&
          run.started_ms != null &&
          run.started_ms > now - span,
      )
      .map((run) => ({
        id: run.id * 10,
        repo: run.repo,
        workflow: run.workflow ?? null,
        name: "rust (tests)",
        runner_name: LINUX,
        local_runner: "factory-linux",
        conclusion: run.conclusion ?? null,
        started_ms: run.started_ms!,
        completed_ms: run.status === "completed" ? (run.updated_ms ?? null) : null,
      })),
  };
  return { view, history };
}

/**
 * `/v1/ci/daily`: 7 days of 41 passed and 9 failed runs (82%, Degraded), repeated across 30
 * days. It differs from the snapshot's latest runs on purpose: pages read the rate from here.
 */
export function ciDailyFixture(range: "24h" | "7d" | "30d" = "7d", now = Date.now()): CiDaily {
  const success = [5, 7, 4, 8, 6, 3, 8];
  const failure = [1, 2, 0, 3, 1, 0, 2];
  const cancelled = [1, 0, 0, 1, 0, 0, 1];
  const count = range === "24h" ? 1 : range === "7d" ? 7 : 30;
  const midnight = new Date(now);
  midnight.setHours(0, 0, 0, 0);
  const days = Array.from({ length: count }, (_, i) => {
    const day = new Date(midnight);
    day.setDate(day.getDate() - (count - 1 - i));
    const k = (i + 7 - (count % 7)) % 7;
    const counts = {
      success: success[k]!,
      failure: failure[k]!,
      cancelled: cancelled[k]!,
      skipped: 0,
      unfinished: i === count - 1 ? 1 : 0,
    };
    return {
      day_start_ms: day.getTime(),
      runs: counts.success + counts.failure + counts.cancelled,
      ...counts,
      pass_rate: (100 * counts.success) / (counts.success + counts.failure || 1),
    };
  });
  const sum = (key: "runs" | "success" | "failure" | "cancelled" | "skipped" | "unfinished") =>
    days.reduce((total, day) => total + day[key], 0);
  const totals = {
    runs: sum("runs"),
    success: sum("success"),
    failure: sum("failure"),
    cancelled: sum("cancelled"),
    skipped: sum("skipped"),
    unfinished: sum("unfinished"),
  };
  return {
    range,
    since_ms: now - { "24h": 1, "7d": 7, "30d": 30 }[range] * 86_400_000,
    utc_offset_minutes: -new Date(now).getTimezoneOffset(),
    history_since_ms: now - 40 * 86_400_000,
    pass_rate: (100 * totals.success) / (totals.success + totals.failure),
    totals,
    days,
  };
}
