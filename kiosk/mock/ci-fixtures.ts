import type {
  CiCapacity,
  CiDaily,
  CiFallback,
  CiFleet,
  CiHistory,
  CiPlacement,
  CiRange,
  CiRun,
  CiRunner,
  CiView,
} from "../src/api/types.ts";

const MIN = 60_000;
const ORG = "Metacomet-Technologies";
const ACTIONS = "Repository permissions → Actions: Read, with the app installed on this repository";
const VARIABLES =
  "Repository permissions → Variables: Read, with the app installed on this repository";
const ADMIN =
  "Repository permissions → Administration: Read, with the app installed on this repository";
const BILLING = "Organization permissions → Administration: Read (enhanced billing usage report)";
const LINUX = "factory-linux-s2-20270101185713-ad7774";
const SLOTS = [
  "factory-linux-s1-20270101185719-0a07e4",
  LINUX,
  "factory-linux-s3-20270101190402-5be1c9",
  "factory-linux-s4-20270101165144-70924b",
];

/**
 * How the runners look: "steady" (every slot and Mac mini up, black Mac on standby),
 * "fallback" (factory-gpu's slots offline for 25 min and the fallback moved 9 repositories
 * to GitHub) or "short" (slot 3 offline for 20 min, mac-mini-2 offline, the fallback's
 * check erroring). MOCK_CI picks it for the mock server.
 */
export type CiMode = "steady" | "fallback" | "short";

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

/** Runs of the repositories that moved to the factory's runners today. */
function otherRuns(now: number): CiRun[] {
  return [
    ["ad-engine", "tests", 9],
    ["neon", "CI", 14],
    ["ranger-stations", "iOS", 22],
    ["website", "Tests", 31],
    ["xgenesports", "build", 300],
  ].map(([repo, workflow, ago], i) => ({
    id: 8000 + i,
    repo: repo as string,
    workflow: workflow as string,
    path: null,
    title: "Update dependencies",
    event: "push",
    status: "completed",
    conclusion: "success",
    branch: "main",
    sha: `${(0xabc1234 + i).toString(16)}${"0".repeat(33)}`,
    url: `https://github.com/${ORG}/${repo}/actions/runs/${8000 + i}`,
    attempt: 1,
    created_ms: now - (ago as number) * MIN,
    started_ms: now - (ago as number) * MIN,
    updated_ms: now - ((ago as number) - 4) * MIN,
    duration_ms: 4 * MIN,
    runner_kind:
      repo === "xgenesports"
        ? "github_hosted"
        : repo === "neon" || repo === "ranger-stations"
          ? "mixed"
          : "self_hosted",
    jobs_detail: null,
  }));
}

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
  mode: CiMode = "steady",
): { view: CiView; history: CiHistory } {
  const now = Date.now();
  const recent = runs(now);
  const others = otherRuns(now);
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
    runners: { ...section("available"), items: runnerItems(now, mode) },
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
          runner_names: [],
        },
        {
          id: 6,
          name: "linux-private",
          visibility: "selected",
          default: false,
          allows_public_repositories: true,
          restricted_to_workflows: false,
          selected_workflows: [],
          repos: ["ad-engine", "factory", "neon", "pass-the-baton", "website", "wingman"],
          repos_detail: null,
          runner_names: [],
        },
        {
          id: 7,
          name: "macos-private",
          visibility: "selected",
          default: false,
          allows_public_repositories: false,
          restricted_to_workflows: false,
          selected_workflows: [],
          repos: ["ranger-stations"],
          repos_detail: null,
          runner_names: [],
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
          candidate_groups: ["linux-private"],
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
          runner_group: "linux-private",
          runner_kind: "self_hosted",
          created_ms: now - 7 * MIN,
          started_ms: now - 6 * MIN,
          wait_ms: MIN,
          candidates: [LINUX],
          candidate_groups: ["linux-private"],
          idle_candidates: [],
          stuck: false,
          no_runner: false,
          url: `https://github.com/${ORG}/factory/actions/runs/9000/job/77000`,
        },
      ],
    },
    runs: [...recent, ...others],
    repos: [
      {
        name: "factory",
        private: false,
        installed: false,
        groups: ["linux-private"],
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
        placement: placement(
          "mixed",
          recent[0]!,
          [{ name: LINUX, host: "factory-linux", slot: "2", kind: "self_hosted" }],
          [
            { workflow: "CI", job: "rust (tests)", target: "linux" },
            { workflow: "Deploy docs", job: "pages", target: "github" },
          ],
        ),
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
        groups: ["Default", "linux-private"],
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
        placement: placement("unknown", null, [], []),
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
      ...others.map((run) => {
        const moved =
          mode === "fallback" && run.repo !== "xgenesports" && run.repo !== "ranger-stations";
        const linux =
          run.repo === "xgenesports" || run.repo === "ranger-stations"
            ? null
            : moved
              ? "ubuntu-latest"
              : "factory-linux";
        const targets: Record<
          string,
          { on: string; parts: CiPlacement["parts"]; runners: CiPlacement["last_run_runners"] }
        > = {
          "ad-engine": {
            on: "our_linux",
            parts: [{ workflow: "tests", job: "ci", target: "linux" }],
            runners: [{ name: SLOTS[2]!, host: "factory-linux", slot: "3", kind: "self_hosted" }],
          },
          neon: {
            on: "mixed",
            parts: [
              { workflow: "CI", job: "ci", target: "linux" },
              { workflow: "CI", job: "deploy", target: "github" },
            ],
            runners: [
              { name: SLOTS[0]!, host: "factory-linux", slot: "1", kind: "self_hosted" },
              { name: "GitHub Actions 41", host: null, slot: null, kind: "github_hosted" },
            ],
          },
          "ranger-stations": {
            on: "mixed",
            parts: [
              { workflow: "iOS", job: "iPhone", target: "mac" },
              { workflow: "iOS", job: "lint", target: "github" },
            ],
            runners: [
              { name: "mac-mini-2", host: "factory-mac", slot: "mac-mini-2", kind: "self_hosted" },
              { name: "GitHub Actions 12", host: null, slot: null, kind: "github_hosted" },
            ],
          },
          website: {
            on: "our_linux",
            parts: [{ workflow: "Tests", job: "tests", target: "linux" }],
            runners: [{ name: SLOTS[3]!, host: "factory-linux", slot: "4", kind: "self_hosted" }],
          },
          xgenesports: {
            on: "github",
            parts: [{ workflow: "build", job: "build", target: "github" }],
            runners: [{ name: "GitHub Actions 3", host: null, slot: null, kind: "github_hosted" }],
          },
        };
        const target = targets[run.repo]!;
        return {
          name: run.repo,
          private: true,
          installed: true,
          groups: ["linux-private"],
          runs: section("available"),
          variables: { ...section("available"), linux_runner: linux, mac_runner: null },
          actions_permissions: {
            ...section("available"),
            enabled: true,
            allowed_actions: "all",
            sha_pinning_required: false,
          },
          runners: section("available"),
          stats: { runs: 1, success_rate: 1, avg_duration_ms: 4 * MIN },
          routing: {
            linux: {
              variable: linux,
              variable_target: linux ? "factory-linux" : null,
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
          placement: {
            ...placement(
              moved ? "github" : target.on,
              run,
              moved
                ? [{ name: "GitHub Actions 9", host: null, slot: null, kind: "github_hosted" }]
                : target.runners,
              target.parts,
            ),
            fallback_switched: moved,
          },
        };
      }),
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
        ...[1, 2, 3, 4].map((slot) => ({
          unit: `factory-linux-runner@${slot}.service`,
          availability: "available" as const,
          active_state: "active",
          sub_state: "running",
          since_ms: now - 7 * 3_600_000,
          n_restarts: slot === 3 ? 3 : 0,
          restarts_15m: 0,
          status: null,
          detail: null,
          cpus: "3",
          memory: "6g",
        })),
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
          cpus: null,
          memory: null,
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
    fleet: fleetOf(runnerItems(now, mode), now, mode),
    fallback: fallbackOf(now, mode),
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

function runner(
  name: string,
  up: boolean,
  busy: boolean,
  labels: string[],
  now: number,
  job?: [string, string, string, number],
): CiRunner {
  return {
    id: name.length * 7 + (name.charCodeAt(name.length - 1) % 50),
    name,
    os: name.startsWith("mac") ? "macOS" : "unknown",
    status: up ? "online" : "offline",
    busy,
    labels,
    group_id: null,
    group: name.startsWith("mac") ? "macos-private" : "linux-private",
    scope: "org",
    repo: null,
    ephemeral: name.startsWith("factory-linux"),
    local_runner: name.startsWith("mac") ? "factory-mac" : "factory-linux",
    version: "2.331.0",
    current_job: job
      ? {
          repo: job[0],
          workflow: job[1],
          job: job[2],
          run_id: 9000,
          url: `https://github.com/${ORG}/${job[0]}/actions/runs/9000`,
          started_ms: now - job[3] * MIN,
        }
      : null,
  };
}

/** GitHub's list: the four slots' current registrations, two stale offline ones, two Mac minis. */
function runnerItems(now: number, mode: CiMode): CiRunner[] {
  const linux = ["factory-linux", "factory-linux-php"];
  const mac = ["factory-mac", "ranger-ios", "mac-mini", "self-hosted", "macOS", "ARM64"];
  const slotUp = (slot: number) => mode !== "fallback" && !(mode === "short" && slot === 3);
  return [
    runner(SLOTS[0]!, slotUp(1), false, linux, now),
    runner(LINUX, slotUp(2), slotUp(2), ["self-hosted", "Linux", "X64", ...linux], now, [
      "factory",
      "CI",
      "rust (tests)",
      6,
    ]),
    runner(
      SLOTS[2]!,
      slotUp(3),
      slotUp(3),
      linux,
      now,
      slotUp(3) ? ["ad-engine", "tests", "ci", 2] : undefined,
    ),
    runner(SLOTS[3]!, slotUp(4), false, linux, now),
    runner("factory-linux-s3-20270101120000-deadbe", false, false, linux, now),
    runner("factory-linux-20261231170512-9f3a2c", false, false, linux, now),
    runner("mac-mini", true, false, mac, now),
    runner(
      "mac-mini-2",
      mode !== "short",
      mode !== "short",
      mac,
      now,
      mode !== "short" ? ["ranger-stations", "iOS", "iPhone", 11] : undefined,
    ),
  ];
}

/** The fleet factory-api folds from `runnerItems` (ci.rs fleet()). */
function fleetOf(items: CiRunner[], now: number, mode: CiMode): CiFleet {
  const state = (r: CiRunner) => (r.status !== "online" ? "offline" : r.busy ? "busy" : "idle");
  const linux = SLOTS.map((name, i) => {
    const r = items.find((item) => item.name === name)!;
    const up = state(r) !== "offline";
    return {
      slot: String(i + 1),
      host: "factory-linux",
      state: state(r),
      runner_name: up ? name : null,
      unit: `factory-linux-runner@${i + 1}.service`,
      unit_active_state: "active",
      current_job: up ? r.current_job : null,
      detail: up ? null : "service running, not registered with GitHub",
    };
  });
  const mac = items
    .filter((r) => r.name.startsWith("mac-mini"))
    .map((r) => ({
      slot: r.name,
      host: "factory-mac",
      state: state(r),
      runner_name: r.name,
      unit: null,
      unit_active_state: null,
      current_job: r.current_job,
      detail: null,
    }));
  const count = (slots: { state: string }[], s?: string) =>
    slots.filter((slot) => (s ? slot.state === s : slot.state !== "offline")).length;
  return {
    known: true,
    linux,
    mac,
    overflow: [
      {
        slot: "black-mac",
        host: "black-mac",
        state: "standby",
        runner_name: null,
        unit: null,
        unit_active_state: null,
        current_job: null,
        detail: null,
      },
    ],
    linux_online: count(linux),
    linux_busy: count(linux, "busy"),
    mac_online: count(mac),
    mac_busy: count(mac, "busy"),
    stale_registrations: items.filter(
      (r) => r.name.startsWith("factory-linux") && r.status !== "online",
    ).length,
    linux_short_since_ms:
      mode === "fallback" ? now - 25 * MIN : mode === "short" ? now - 20 * MIN : null,
    mac_none_since_ms: null,
  };
}

function fallbackOf(now: number, mode: CiMode): CiFallback {
  const active = mode === "fallback";
  return {
    availability: "available",
    detail: null,
    observed_at_ms: now - 20_000,
    url: "https://factory-ci-fallback.metacomet.workers.dev/status",
    state: active ? "active" : "standby",
    check_failing: mode === "short",
    dry_run: false,
    mode: active ? "hosted" : "self-hosted",
    fallback_active: active,
    last_check_at_ms: now - 3 * MIN,
    last_check_online: active ? 0 : 4,
    last_check_total: 4,
    last_check_error: mode === "short" ? "GitHub 502: Bad Gateway" : null,
    last_flip_at_ms: active ? now - 15 * MIN : null,
    last_flip_to: active ? "hosted" : null,
    managed: 9,
    switched_to_hosted: active ? 9 : 0,
  };
}

function placement(
  runsOn: string,
  run: CiRun | null,
  runners: CiPlacement["last_run_runners"],
  parts: CiPlacement["parts"],
): CiPlacement {
  return {
    runs_on: runsOn,
    parts,
    fallback_switched: false,
    last_run_id: run?.id ?? null,
    last_run_workflow: run?.workflow ?? null,
    last_run_url: run?.url ?? null,
    last_run_status: run?.status ?? null,
    last_run_conclusion: run?.conclusion ?? null,
    last_run_created_ms: run?.created_ms ?? null,
    last_run_runners: runners,
  };
}

/**
 * `/v1/ci/capacity`: busy slots following a working day (Linux peaks near 3 of 4 in the
 * afternoon, the Mac minis busy in bursts), 8–40 jobs a day mostly on our machines since
 * today's switch, and waits of 20 s to 2 min on our runners.
 */
export function ciCapacityFixture(
  range: "24h" | "7d" | "30d" = "24h",
  now = Date.now(),
): CiCapacity {
  const span = { "24h": 1, "7d": 7, "30d": 30 }[range] * 86_400_000;
  const since = now - span;
  const bucket = Math.max(60_000, Math.floor(span / 360));
  const first = Math.floor(since / bucket) * bucket;
  const utilization: CiCapacity["utilization"] = [];
  for (let ts = first; ts < now; ts += bucket) {
    const hour = new Date(ts).getHours() + new Date(ts).getMinutes() / 60;
    const day = Math.max(0, Math.sin(((hour - 8) / 12) * Math.PI));
    const wobble = (Math.sin(ts / 1_700_000) + 1) / 2;
    utilization.push({
      ts_ms: ts,
      linux_busy: Math.round(day * (1.4 + 1.6 * wobble) * 1000) / 1000,
      mac_busy: Math.round(day * (wobble > 0.7 ? 1.2 : 0.2) * 1000) / 1000,
      overflow_busy: 0,
    });
  }
  const period = range === "24h" ? 3_600_000 : 86_400_000;
  const start = new Date(since);
  if (range === "24h") start.setMinutes(0, 0, 0);
  else start.setHours(0, 0, 0, 0);
  const periods: CiCapacity["periods"] = [];
  for (let at = start.getTime(), i = 0; at <= now; at += period, i++) {
    const today = at > now - (range === "24h" ? 10 : 1) * period;
    const busy =
      range === "24h"
        ? Math.max(0, Math.round(6 * Math.sin(((new Date(at).getHours() - 8) / 12) * Math.PI)))
        : 14 + ((i * 7) % 26);
    const ours = today ? busy : Math.round(busy * 0.2);
    periods.push({
      start_ms: at,
      jobs_self_hosted: ours,
      jobs_github_hosted: busy - ours + (i % 3),
      jobs_other: 0,
      wait_median_ms: ours ? 20_000 + ((i * 13) % 40) * 1000 : null,
      wait_p95_ms: ours ? 60_000 + ((i * 29) % 60) * 1000 : null,
      hosted_wait_median_ms: 8_000 + ((i * 5) % 12) * 1000,
    });
  }
  const sum = (key: "jobs_self_hosted" | "jobs_github_hosted") =>
    periods.reduce((t, p) => t + p[key], 0);
  return {
    range,
    since_ms: since,
    utc_offset_minutes: -new Date(now).getTimezoneOffset(),
    history_since_ms: now - 40 * 86_400_000,
    bucket_ms: bucket,
    utilization,
    period_ms: period,
    periods,
    totals: {
      start_ms: since,
      jobs_self_hosted: sum("jobs_self_hosted"),
      jobs_github_hosted: sum("jobs_github_hosted"),
      jobs_other: 0,
      wait_median_ms: 34_000,
      wait_p95_ms: 98_000,
      hosted_wait_median_ms: 11_000,
    },
  };
}

/**
 * `/v1/ci/daily`: 7 days of 41 passed and 9 failed runs (82%, Degraded), repeated across 30
 * days. It differs from the snapshot's latest runs on purpose: pages read the rate from here.
 */
export function ciDailyFixture(range: "24h" | "7d" | "30d" = "7d", now = Date.now()): CiDaily {
  const success = [5, 7, 4, 8, 6, 3, 8];
  const failure = [1, 2, 0, 3, 1, 0, 2];
  const cancelled = [1, 0, 0, 1, 0, 0, 1];
  const skipped = [0, 1, 0, 0, 0, 1, 0];
  const busiest = ["ad-engine", "factory", "neon", "ranger-stations"];
  // Like the API: the window reaches back 24, 168 or 720 hours from now, so it touches one
  // calendar day more than its length (the first one partly).
  const count = range === "24h" ? 2 : range === "7d" ? 8 : 31;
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
      skipped: skipped[k]!,
      unfinished: i === count - 1 ? 1 : 0,
    };
    const runs = counts.success + counts.failure + counts.cancelled + counts.skipped;
    return {
      day_start_ms: day.getTime(),
      runs,
      ...counts,
      pass_rate: (100 * counts.success) / (counts.success + counts.failure || 1),
    };
  });
  const breakdown = days.map((day, i) => {
    const k = (i + 7 - (count % 7)) % 7;
    const started = day.runs + day.unfinished;
    // The busiest repository takes about half the day's runs, the next two split the rest.
    const first = Math.ceil(started / 2);
    const second = Math.ceil((started - first) / 2);
    return {
      day_start_ms: day.day_start_ms,
      top_repos: [
        { repo: busiest[k % 4]!, runs: first },
        { repo: busiest[(k + 1) % 4]!, runs: second },
        { repo: busiest[(k + 2) % 4]!, runs: started - first - second },
      ].filter((repo) => repo.runs > 0),
      jobs_self_hosted: 2 * started,
      jobs_github_hosted: started,
      jobs_other: day.skipped,
    };
  });
  // Totals count runs since since_ms: the first, partial day's fixture runs fall before it.
  const sum = (key: "runs" | "success" | "failure" | "cancelled" | "skipped" | "unfinished") =>
    days.slice(1).reduce((total, day) => total + day[key], 0);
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
    breakdown,
  };
}
