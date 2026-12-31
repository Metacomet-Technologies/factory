import { lazy, Suspense, useMemo, useState, type ReactNode } from "react";
import { Cpu, GitBranch, KeyRound, ListOrdered, Route, Server, Timer } from "lucide-react";
import { useApi } from "../api/client";
import type {
  CiRange,
  CiRepo,
  CiRoute,
  CiRun,
  CiSection,
  CiUsageWindow,
  CiView,
} from "../api/types";
import {
  availabilityChip,
  ciBadge,
  kindLabel,
  missingPermissions,
  runState,
  targetLabel,
} from "../lib/ci";
import { bytes, minutes, ms, seen, usd } from "../lib/format";
import { ResourceState, Warnings } from "./sections";
import { KeyValue } from "./ui/key-value";
import { PageHeader } from "./ui/page-header";
import { Panel, Tile } from "./ui/panel";
import { RangeToggle } from "./ui/range-toggle";
import { Skeleton } from "./ui/skeleton";
import { Stat, StatGrid } from "./ui/stat";
import { StatusChip, StatusText } from "./ui/status-chip";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "./ui/table";

const CiCharts = lazy(() => import("./ci-charts"));
const RANGES: readonly CiRange[] = ["1h", "24h", "7d"];
const date = (value: number | null | undefined) =>
  value == null ? "—" : new Date(value).toLocaleString();

function Head({ labels }: { labels: string[] }) {
  return (
    <TableHeader>
      <TableRow>
        {labels.map((label) => (
          <TableHead key={label}>{label}</TableHead>
        ))}
      </TableRow>
    </TableHeader>
  );
}

/** A section's availability chip; GitHub's own words and the missing permission sit below. */
function SectionChip({ section }: { section: CiSection | undefined }) {
  const chip = availabilityChip(section?.availability);
  return <StatusChip tone={chip.tone}>{chip.label}</StatusChip>;
}

/** Why a section (or a cell) is empty: the permission it needs, then GitHub's answer. */
function Blocked({ section }: { section: CiSection | undefined }) {
  if (!section || section.availability === "available") return null;
  return (
    <p className={section.availability === "error" ? "status-fail" : "status-warn"}>
      {section.missing_permission ? <>Needs {section.missing_permission}. </> : null}
      {section.detail ? <span className="muted">{section.detail}</span> : null}
    </p>
  );
}

const link = (url: string | null | undefined, text: ReactNode) =>
  url ? (
    <a href={url} target="_blank" rel="noreferrer">
      {text}
    </a>
  ) : (
    text
  );

function Access({ view, now }: { view: CiView; now: number }) {
  const missing = missingPermissions(view);
  const privateBlocked = view.repos.filter(
    (repo) => repo.private && repo.runs.availability === "blocked",
  );
  const rate = view.rate;
  const auth = availabilityChip(view.auth.availability);
  return (
    <Panel
      title="GitHub access"
      subtitle="The factory-runners app, read-only; the token is re-minted every poll"
      icon={<KeyRound />}
      index={0}
      tone={missing.length || privateBlocked.length ? "warn" : undefined}
      action={<StatusChip tone={auth.tone}>{auth.label}</StatusChip>}
    >
      <KeyValue
        rows={[
          [
            "Granted",
            Object.entries(view.auth.permissions)
              .map(([name, level]) => `${name}: ${level}`)
              .join(" · ") || "—",
          ],
          [
            "Repository access",
            `${view.installation.repository_selection ?? "—"} · ${view.installation.repos.length} repositories${
              view.installation.repos.length ? ` (${view.installation.repos.join(", ")})` : ""
            }`,
          ],
          [
            "Rate limit",
            `${rate.remaining ?? "—"} of ${rate.limit ?? "—"} left · ${rate.requests_last_hour ?? "—"} counted requests in the last hour (budget ${rate.budget_per_hour ?? "—"}) · ${rate.not_modified_this_poll ?? 0} unchanged (304) this poll`,
          ],
          ["GitHub read", seen(view.github_observed_at_ms, now)],
          ["Collector ran", seen(view.observed_at_ms, now)],
        ]}
      />
      {rate.backoff_until_ms ? (
        <p className="status-warn">
          Backing off until {date(rate.backoff_until_ms)}: {rate.backoff_reason}
        </p>
      ) : null}
      {view.auth.detail ? <p className="status-warn">{view.auth.detail}</p> : null}
      {missing.length || privateBlocked.length ? (
        <div>
          <h3 className="ci-subheading">To light up every section</h3>
          <ul className="ci-list">
            {missing.map((permission) => (
              <li key={permission}>{permission}</li>
            ))}
            {privateBlocked.length ? (
              <li>
                Installation repository access: add {privateBlocked.map((r) => r.name).join(", ")}{" "}
                (or all repositories)
              </li>
            ) : null}
          </ul>
          <p className="muted">
            Sections update on the next poll after access changes; no deploy needed.
          </p>
        </div>
      ) : null}
      <Warnings warnings={view.errors} />
    </Panel>
  );
}

function Runners({ view, now }: { view: CiView; now: number }) {
  const runners = view.runners.items;
  const online = runners.filter((r) => r.status === "online").length;
  const busy = runners.filter((r) => r.busy).length;
  return (
    <Panel
      title="Runners"
      subtitle={`${runners.length} self-hosted · ${online} online · ${busy} busy`}
      icon={<Server />}
      index={1}
      action={<SectionChip section={view.runners} />}
    >
      <Blocked section={view.runners} />
      {runners.length ? (
        <Table>
          <Head
            labels={[
              "Runner",
              "Status",
              "Current job",
              "Labels",
              "Group",
              "Scope",
              "OS",
              "Version",
            ]}
          />
          <TableBody>
            {runners.map((runner) => {
              const job = runner.current_job;
              return (
                <TableRow key={`${runner.scope}-${runner.id ?? runner.name}`}>
                  <TableCell className="font-medium">
                    {runner.name}
                    {runner.local_runner ? (
                      <div className="muted">
                        {runner.local_runner} runner{runner.ephemeral ? " · ephemeral" : ""}
                      </div>
                    ) : null}
                  </TableCell>
                  <TableCell>
                    <StatusText tone={runner.status === "online" ? "ok" : "warn"}>
                      {runner.status === "online" ? "Online" : "Offline"}
                    </StatusText>
                    {runner.status === "online" ? ` · ${runner.busy ? "busy" : "idle"}` : ""}
                  </TableCell>
                  <TableCell>
                    {job
                      ? link(
                          job.url,
                          `${job.repo ?? "?"} · ${job.workflow ?? "?"} / ${job.job ?? "?"}`,
                        )
                      : "—"}
                    {job?.started_ms ? (
                      <div className="muted">for {ms(now - job.started_ms)}</div>
                    ) : null}
                  </TableCell>
                  <TableCell>{runner.labels.join(", ") || "—"}</TableCell>
                  <TableCell>{runner.group ?? "—"}</TableCell>
                  <TableCell>
                    {runner.scope === "repo" ? `repository · ${runner.repo}` : "organization"}
                  </TableCell>
                  <TableCell>{runner.os ?? "—"}</TableCell>
                  <TableCell>{runner.version ?? "—"}</TableCell>
                </TableRow>
              );
            })}
          </TableBody>
        </Table>
      ) : view.runners.availability === "available" ? (
        <p className="empty">No self-hosted runners registered.</p>
      ) : null}
      <h3 className="ci-subheading">Runner groups</h3>
      <Blocked section={view.groups} />
      {view.groups.items.length ? (
        <Table>
          <Head
            labels={["Group", "Visibility", "Repositories", "Public repos", "Workflows", "Runners"]}
          />
          <TableBody>
            {view.groups.items.map((group) => (
              <TableRow key={group.id ?? group.name}>
                <TableCell className="font-medium">
                  {group.name}
                  {group.default ? <span className="muted"> · default</span> : null}
                </TableCell>
                <TableCell>{group.visibility ?? "—"}</TableCell>
                <TableCell>
                  {group.visibility === "all"
                    ? "All repositories"
                    : group.repos
                      ? group.repos.join(", ") || "None"
                      : (group.repos_detail ?? "—")}
                </TableCell>
                <TableCell>
                  {group.allows_public_repositories ? "Allowed" : "Not allowed"}
                </TableCell>
                <TableCell>
                  {group.restricted_to_workflows
                    ? `Only ${group.selected_workflows.join(", ") || "none"}`
                    : "Any workflow"}
                </TableCell>
                <TableCell>{group.runner_names.join(", ") || "—"}</TableCell>
              </TableRow>
            ))}
          </TableBody>
        </Table>
      ) : null}
      <h3 className="ci-subheading">Runner hosts</h3>
      <div className="ci-tiles">
        {view.local.units.map((unit) => (
          <Tile
            key={unit.unit}
            tone={
              unit.status === "failing" ? "fail" : (unit.restarts_15m ?? 0) > 0 ? "warn" : undefined
            }
          >
            <div className="row">
              <h4>{unit.unit}</h4>
              <StatusChip
                tone={
                  unit.status === "failing"
                    ? "fail"
                    : unit.status === "busy" || unit.status === "idle"
                      ? "ok"
                      : "neutral"
                }
              >
                {unit.status ?? unit.active_state ?? availabilityChip(unit.availability).label}
              </StatusChip>
            </div>
            <KeyValue
              rows={[
                ["State", `${unit.active_state ?? "—"} (${unit.sub_state ?? "—"})`],
                [
                  "Since",
                  unit.since_ms ? `${date(unit.since_ms)} · ${seen(unit.since_ms, now)}` : "—",
                ],
                [
                  "Restarts",
                  `${unit.n_restarts ?? "—"} total · ${unit.restarts_15m ?? "—"} in 15 min`,
                ],
              ]}
            />
            {unit.detail ? <p className="muted">{unit.detail}</p> : null}
          </Tile>
        ))}
        <Tile>
          <div className="row">
            <h4>factory-mac runner</h4>
            <StatusChip
              tone={
                view.local.mac_runner?.online
                  ? "ok"
                  : view.local.mac_runner?.availability === "available"
                    ? "warn"
                    : "neutral"
              }
            >
              {view.local.mac_runner == null
                ? "Not enrolled"
                : view.local.mac_runner.online
                  ? view.local.mac_runner.busy
                    ? "Busy"
                    : "Idle"
                  : view.local.mac_runner.availability === "available"
                    ? "Offline"
                    : view.local.mac_runner.availability}
            </StatusChip>
          </div>
          <KeyValue
            rows={[
              ["launchd job", view.local.mac_runner?.label ?? "tech.metacomet.factory-mac-runner"],
              ["Reported", seen(view.local.mac_runner?.observed_at_ms, now)],
            ]}
          />
          {view.local.mac_runner?.detail ? (
            <p className="muted">{view.local.mac_runner.detail}</p>
          ) : null}
        </Tile>
      </div>
    </Panel>
  );
}

function Queue({ view, now }: { view: CiView; now: number }) {
  const items = view.queue.items;
  const observed = view.github_observed_at_ms ?? now;
  return (
    <Panel
      title="Queue"
      subtitle="Queued and running jobs across readable repositories"
      icon={<ListOrdered />}
      index={2}
      tone={items.some((job) => job.stuck) ? "fail" : undefined}
      action={<SectionChip section={view.queue} />}
    >
      <Blocked section={view.queue} />
      {items.length === 0 ? (
        <p className="empty">No queued or running jobs.</p>
      ) : (
        <Table>
          <Head
            labels={[
              "Repository",
              "Workflow / job",
              "Status",
              "Requested labels",
              "Queued",
              "Wait",
              "Could run on",
              "Flag",
            ]}
          />
          <TableBody>
            {items.map((job) => {
              const waiting = job.status !== "in_progress";
              return (
                <TableRow key={job.id}>
                  <TableCell className="font-medium">{job.repo}</TableCell>
                  <TableCell>
                    {link(job.url, `${job.workflow ?? "?"} / ${job.name ?? "?"}`)}
                  </TableCell>
                  <TableCell>
                    {job.status.replace("_", " ")}
                    {job.runner_name ? <div className="muted">on {job.runner_name}</div> : null}
                  </TableCell>
                  <TableCell>{job.labels.join(", ") || "—"}</TableCell>
                  <TableCell>{date(job.created_ms)}</TableCell>
                  <TableCell>
                    {ms(waiting ? job.wait_ms + Math.max(0, now - observed) : job.wait_ms)}
                  </TableCell>
                  <TableCell>
                    {job.runner_kind === "github_hosted" || job.runner_kind === "blacksmith"
                      ? kindLabel[job.runner_kind]
                      : job.candidates.length
                        ? `${job.candidates.join(", ")}${job.candidate_groups.length ? ` (${job.candidate_groups.join(", ")})` : ""}`
                        : "No matching runner"}
                  </TableCell>
                  <TableCell>
                    {job.stuck ? (
                      <StatusChip tone="fail">Stuck: idle runner</StatusChip>
                    ) : job.no_runner ? (
                      <StatusChip tone="warn">No runner online</StatusChip>
                    ) : (
                      "—"
                    )}
                  </TableCell>
                </TableRow>
              );
            })}
          </TableBody>
        </Table>
      )}
      <p className="muted">
        Stuck: queued over 15 min while a matching self-hosted runner is online and idle (the only
        CI Slack alert). Matching uses labels, runner group repository access, public-repository and
        workflow restrictions.
      </p>
    </Panel>
  );
}

function RepoRuns({ repo, runs }: { repo: CiRepo; runs: CiRun[] }) {
  const stats = repo.stats;
  return (
    <div className="ci-repo">
      <div className="row">
        <h3 className="ci-subheading">{repo.name}</h3>
        <span className="muted">
          {stats.success_rate == null ? "—" : `${Math.round(stats.success_rate * 100)}% success`} ·
          avg {ms(stats.avg_duration_ms)} over {stats.runs} runs
        </span>
      </div>
      <Table>
        <Head labels={["Workflow", "Event", "Result", "Duration", "Runner", "Branch", "Commit"]} />
        <TableBody>
          {runs.map((run) => {
            const state = runState(run.status, run.conclusion);
            return (
              <TableRow key={run.id}>
                <TableCell className="font-medium">
                  {link(run.url, run.workflow ?? "?")}
                  {run.title ? <div className="muted ci-title">{run.title}</div> : null}
                </TableCell>
                <TableCell>{run.event ?? "—"}</TableCell>
                <TableCell>
                  {state.tone === "fail" ? (
                    <StatusChip tone="fail">{state.label}</StatusChip>
                  ) : state.tone === "neutral" ? (
                    state.label
                  ) : (
                    <StatusText tone={state.tone}>{state.label}</StatusText>
                  )}
                </TableCell>
                <TableCell>{ms(run.duration_ms)}</TableCell>
                <TableCell>
                  {run.runner_kind ? (kindLabel[run.runner_kind] ?? run.runner_kind) : "—"}
                </TableCell>
                <TableCell>{run.branch ?? "—"}</TableCell>
                <TableCell className="font-mono">{run.sha ? run.sha.slice(0, 7) : "—"}</TableCell>
              </TableRow>
            );
          })}
        </TableBody>
      </Table>
    </div>
  );
}

function Runs({ view }: { view: CiView }) {
  const readable = view.repos.filter((repo) => repo.runs.availability === "available");
  const blocked = view.repos.filter((repo) => repo.runs.availability !== "available");
  return (
    <Panel
      title="Recent runs"
      subtitle="The last 10 workflow runs per repository"
      icon={<GitBranch />}
      index={3}
      action={
        <StatusChip tone={blocked.length ? "warn" : "ok"}>
          {readable.length} of {view.repos.length} readable
        </StatusChip>
      }
    >
      {readable.map((repo) => (
        <RepoRuns
          key={repo.name}
          repo={repo}
          runs={view.runs.filter((run) => run.repo === repo.name)}
        />
      ))}
      {readable.length === 0 ? (
        <p className="empty">No repository's runs are readable yet.</p>
      ) : null}
      {blocked.length ? (
        <p className="status-warn">
          Not readable: {blocked.map((repo) => repo.name).join(", ")}. Needs{" "}
          {blocked[0]!.runs.missing_permission ?? blocked[0]!.runs.detail ?? "access"}.
        </p>
      ) : null}
    </Panel>
  );
}

function RouteCell({ route, variables }: { route: CiRoute; variables: CiSection }) {
  return (
    <>
      {route.mismatch ? (
        <StatusText tone="warn">{targetLabel(route.target)}</StatusText>
      ) : (
        targetLabel(route.target)
      )}
      <div className="muted">
        {variables.availability === "available"
          ? route.variable
            ? `variable ${route.variable}`
            : "variable unset"
          : "variable unreadable"}
        {route.observed.length ? ` · ran on ${route.observed.map(targetLabel).join(", ")}` : ""}
      </div>
      {route.detail ? <div className="status-warn">{route.detail}</div> : null}
    </>
  );
}

function Routing({ view }: { view: CiView }) {
  const mismatches = view.repos.filter((r) => r.routing.linux.mismatch || r.routing.mac.mismatch);
  return (
    <Panel
      title="Routing"
      subtitle="LINUX_RUNNER and MAC_RUNNER against where recent jobs ran"
      icon={<Route />}
      index={4}
      tone={mismatches.length ? "warn" : undefined}
      action={
        <StatusChip tone={mismatches.length ? "warn" : "ok"}>
          {mismatches.length ? `${mismatches.length} mismatched` : "No mismatches seen"}
        </StatusChip>
      }
    >
      <Table>
        <Head
          labels={["Repository", "Linux jobs", "Mac jobs", "Runner groups", "Actions settings"]}
        />
        <TableBody>
          {view.repos.map((repo) => (
            <TableRow key={repo.name}>
              <TableCell className="font-medium">
                {repo.name}
                <div className="muted">
                  {repo.private ? "private" : "public"}
                  {repo.installed ? " · app installed" : ""}
                </div>
              </TableCell>
              <TableCell>
                <RouteCell route={repo.routing.linux} variables={repo.variables} />
              </TableCell>
              <TableCell>
                <RouteCell route={repo.routing.mac} variables={repo.variables} />
              </TableCell>
              <TableCell>{repo.groups.join(", ") || "—"}</TableCell>
              <TableCell>
                {repo.actions_permissions.availability === "available"
                  ? `${repo.actions_permissions.enabled ? "enabled" : "disabled"} · ${repo.actions_permissions.allowed_actions ?? "—"} actions`
                  : "unreadable"}
              </TableCell>
            </TableRow>
          ))}
        </TableBody>
      </Table>
      {view.repos.some((repo) => repo.variables.availability !== "available") ? (
        <p className="muted">
          Variables need{" "}
          {view.repos.find((repo) => repo.variables.missing_permission)?.variables
            .missing_permission ?? "Variables: Read"}
          ; until then the target comes from where recent jobs ran.
        </p>
      ) : null}
    </Panel>
  );
}

function MinutesTable({ window, title }: { window: CiUsageWindow; title: string }) {
  return (
    <>
      <h3 className="ci-subheading">{title}</h3>
      <Table>
        <Head
          labels={["Repository", "Jobs", "Self-hosted", "GitHub-hosted", "Blacksmith", "Unknown"]}
        />
        <TableBody>
          {[...window.repos, { repo: "Total", ...window.total }].map((row) => (
            <TableRow key={row.repo}>
              <TableCell className="font-medium">{row.repo}</TableCell>
              <TableCell>{row.jobs}</TableCell>
              <TableCell>{minutes(row.self_hosted_ms)}</TableCell>
              <TableCell>{minutes(row.github_hosted_ms)}</TableCell>
              <TableCell>{minutes(row.blacksmith_ms)}</TableCell>
              <TableCell>{minutes(row.unknown_ms)}</TableCell>
            </TableRow>
          ))}
        </TableBody>
      </Table>
    </>
  );
}

function Usage({ view }: { view: CiView }) {
  const billing = view.billing;
  const usage = view.usage;
  return (
    <Panel
      title="Usage"
      subtitle="GitHub Actions billing when readable; job minutes computed from job timings otherwise"
      icon={<Timer />}
      index={5}
      action={<SectionChip section={billing} />}
    >
      {billing.availability === "available" ? (
        <Table>
          <Head
            labels={[
              `SKU (${billing.period ?? "this month"})`,
              "Quantity",
              "Gross",
              "Included / discount",
              "Net",
            ]}
          />
          <TableBody>
            {billing.items.map((item) => (
              <TableRow key={item.sku}>
                <TableCell className="font-medium">{item.sku}</TableCell>
                <TableCell>
                  {Math.round(item.quantity)} {item.unit ?? ""}
                </TableCell>
                <TableCell>{usd(item.gross_usd)}</TableCell>
                <TableCell>{usd(item.discount_usd)}</TableCell>
                <TableCell>{usd(item.net_usd)}</TableCell>
              </TableRow>
            ))}
          </TableBody>
        </Table>
      ) : (
        <Blocked section={billing} />
      )}
      <div className="row">
        <h3 className="ci-subheading">Computed job minutes</h3>
        <StatusChip tone="neutral">Computed, not billing</StatusChip>
      </div>
      {usage ? (
        <>
          <StatGrid columns={3}>
            <Stat
              label="Self-hosted this month"
              value={usage.month.total.self_hosted_ms}
              format={minutes}
            />
            <Stat
              label="GitHub-hosted this month"
              value={usage.month.total.github_hosted_ms}
              format={minutes}
            />
            <Stat
              label="Blacksmith this month"
              value={usage.month.total.blacksmith_ms}
              format={minutes}
            />
          </StatGrid>
          <p className="muted">
            Start to completion of every job factory-api recorded since{" "}
            {date(usage.history_since_ms)}, in readable repositories only.
          </p>
          <MinutesTable window={usage.month} title="This month (UTC)" />
          <MinutesTable window={usage.last_30d} title="Last 30 days" />
        </>
      ) : (
        <p className="status-warn">{view.usage_detail ?? "No job history yet."}</p>
      )}
    </Panel>
  );
}

function Resources({ view, revision }: { view: CiView; revision: number }) {
  const [range, setRange] = useState<CiRange>("1h");
  const history = useApi("/v1/ci/history", `?range=${range}`, revision);
  const gpu = useApi("/v1/devices/factory-gpu/history", `?range=${range}`, revision);
  const gpuUse = useApi("/v1/gpu", `?range=${range}`, revision);
  const devices = useApi("/v1/devices", "", revision);
  const hasMac =
    devices.data?.devices.some((device) => device.device_id === "factory-mac") ?? false;
  const mac = useApi(
    "/v1/devices/factory-mac/history" as "/v1/devices/{device_id}/history",
    `?range=${range}`,
    revision,
    { enabled: hasMac },
  );
  const current = useApi("/v1/devices/factory-gpu", "", revision);
  const podman = view.local.podman;
  const windows = useMemo(() => history.data?.job_windows ?? [], [history.data]);
  const disks =
    current.data?.device.filesystems.filter((fs) =>
      ["/", "/var", "/var/lib", "/home"].includes(fs.mountpoint),
    ) ?? [];
  return (
    <Panel
      title="Runner hosts during jobs"
      subtitle="factory-gpu and factory-mac load, with factory job windows shaded"
      icon={<Cpu />}
      index={6}
      action={
        <RangeToggle
          value={range}
          options={RANGES}
          onChange={setRange}
          label="Host history range"
        />
      }
    >
      <ResourceState resource={history} title="CI history unavailable" />
      <ResourceState resource={gpu} title="factory-gpu history unavailable" />
      {history.data && gpu.data ? (
        <Suspense fallback={<Skeleton className="trend-chart" aria-label="Loading host charts" />}>
          <CiCharts
            samples={history.data.samples}
            windows={windows}
            gpu={gpu.data.points}
            gpuUse={gpuUse.data?.history ?? []}
            mac={mac.data?.points ?? null}
          />
        </Suspense>
      ) : null}
      <div className="ci-tiles">
        <Tile>
          <h4>Job containers (gha-runner podman)</h4>
          {podman.availability === "available" ? (
            <KeyValue
              rows={[
                [
                  "Job containers",
                  `${podman.job_containers ?? "—"} labelled factory-linux-runner=job`,
                ],
                [
                  "All containers",
                  `${podman.containers_total ?? "—"} · ${podman.running ?? "—"} running`,
                ],
                ...Object.entries(podman.df ?? {}).map(
                  ([kind, disk]) =>
                    [
                      `Disk · ${kind}`,
                      `${bytes(disk.bytes)} (${disk.total ?? "—"}, ${bytes(disk.reclaimable_bytes)} reclaimable)`,
                    ] as const,
                ),
              ]}
            />
          ) : (
            <p className="status-warn">
              {podman.detail ?? availabilityChip(podman.availability).label}
            </p>
          )}
          {podman.availability === "available" && podman.detail ? (
            <p className="muted">{podman.detail}</p>
          ) : null}
        </Tile>
        <Tile>
          <h4>factory-gpu disks</h4>
          {disks.length ? (
            <KeyValue
              rows={disks.map(
                (fs) =>
                  [
                    fs.mountpoint,
                    `${fs.used_percent.value == null ? "—" : `${Math.round(fs.used_percent.value)}%`} used`,
                  ] as const,
              )}
            />
          ) : (
            <p className="muted">{current.error ?? "No filesystem reading yet."}</p>
          )}
        </Tile>
      </div>
      {!hasMac ? (
        <p className="muted">factory-mac is not enrolled, so its load is not shown.</p>
      ) : null}
    </Panel>
  );
}

/** /ci: every CI section in one place. */
export default function CiPage({ now, revision }: { now: number; revision: number }) {
  const ci = useApi("/v1/ci", "", revision);
  const view = ci.data;
  const badge = ciBadge(view);
  return (
    <main id="main" className="dashboard ci-page">
      <PageHeader
        eyebrow="Continuous integration"
        title="CI"
        aside={
          <span className="row">
            <StatusChip tone={badge.tone}>{badge.label}</StatusChip>
            <span>Collected every 60 s on factory-gpu</span>
          </span>
        }
      />
      <ResourceState resource={ci} title="CI unavailable" />
      {view && view.availability !== "available" ? (
        <p className={view.availability === "not_published" ? "muted" : "status-warn"}>
          {availabilityChip(view.availability).label}: {view.detail}
        </p>
      ) : null}
      {view ? (
        <>
          <Access view={view} now={now} />
          <Runners view={view} now={now} />
          <Queue view={view} now={now} />
          <Runs view={view} />
          <Routing view={view} />
          <Usage view={view} />
          <Resources view={view} revision={revision} />
        </>
      ) : null}
    </main>
  );
}
