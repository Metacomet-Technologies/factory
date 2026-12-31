import { Workflow } from "lucide-react";
import type { Resource } from "../api/client";
import type { CiView } from "../api/types";
import { ciBadge } from "../lib/ci";
import { seen } from "../lib/format";
import { ResourceState } from "./sections";
import { Panel } from "./ui/panel";
import { StatusChip } from "./ui/status-chip";

/**
 * Overview card: queue verdict, runners, the latest run and how much GitHub lets the
 * collector read, laid out like a Fleet tile's host reading. Links to /ci.
 */
export function CiSection({
  resource,
  now,
  index,
}: {
  resource: Resource<CiView>;
  now: number;
  index?: number;
}) {
  const view = resource.data;
  const badge = ciBadge(view);
  const runners = view?.runners.items ?? [];
  const online = runners.filter((r) => r.status === "online").length;
  const busy = runners.filter((r) => r.busy).length;
  const latest = view?.runs.reduce<CiView["runs"][number] | null>(
    (newest, run) => ((run.created_ms ?? 0) > (newest?.created_ms ?? 0) ? run : newest),
    null,
  );
  const items = view?.queue.items ?? [];
  const waiting = items.filter((job) => job.status !== "in_progress").length;
  const readable = view?.repos.filter((repo) => repo.runs.availability === "available").length ?? 0;
  const rows: [string, string][] = view
    ? [
        ["Runners", `${online} of ${runners.length} online · ${busy} busy`],
        ["Queue", `${waiting} queued · ${items.length - waiting} running`],
        [
          "Last run",
          latest
            ? `${latest.repo} · ${latest.workflow ?? "?"} · ${latest.conclusion ?? latest.status ?? "?"} · ${seen(latest.created_ms, now)}`
            : "—",
        ],
        ["Access", `${readable} of ${view.repos.length} repositories readable`],
      ]
    : [];
  return (
    <a href="/ci" className="panel-link ci-card" aria-label="CI runners, queue and runs">
      <Panel
        title="CI"
        subtitle="GitHub Actions · runners, queue and runs"
        icon={<Workflow />}
        index={index}
        tone={badge.tone === "fail" ? "fail" : undefined}
        action={
          <StatusChip
            tone={badge.tone}
            dot={badge.tone !== "neutral"}
            pulse={badge.tone === "fail"}
          >
            {badge.label}
          </StatusChip>
        }
      >
        <ResourceState resource={resource} />
        {view ? (
          <dl className="node-summary">
            {rows.map(([label, value]) => (
              <div key={label}>
                <dt>{label}</dt>
                <dd title={value}>{value}</dd>
              </div>
            ))}
          </dl>
        ) : null}
      </Panel>
    </a>
  );
}
