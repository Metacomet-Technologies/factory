import { ArrowUpRight, GitBranch, Server } from "lucide-react";
import type { CiDaily, CiRepo, CiSlot, CiUnit, CiView } from "../api/types";
import {
  ciInsight,
  fallbackChips,
  NO_FLEET,
  placementDetail,
  runResult,
  runnerWord,
  runsOnLabel,
  slotWord,
} from "../lib/ci";
import { ms, seen } from "../lib/format";
import { Panel, Tile } from "./ui/panel";
import { StatusBadge, StatusChip, type Tone } from "./ui/status-chip";

/**
 * Under the page header: the safety net's chip (standing by, ACTIVE since when, or its check
 * failing) and the runs sentence (pass rate, queue).
 */
export function FleetStrip({
  view,
  daily,
  now,
}: {
  view: CiView;
  daily: CiDaily | null | undefined;
  now: number;
}) {
  return (
    <div className="ci-strip" role="status" aria-label="CI safety net">
      {fallbackChips(view.fallback, now).map((chip) => (
        <span key={chip.label} className="ci-strip-item">
          <StatusChip tone={chip.tone} dot={chip.tone !== "fail"}>
            {chip.label}
          </StatusChip>
          {chip.detail ? <span className="muted">{chip.detail}</span> : null}
        </span>
      ))}
      <span className="muted ci-strip-runs">{ciInsight(view, daily)}</span>
    </div>
  );
}

/** "3 CPU · 6 GB each" from a slot unit's RUNNER_CPUS and RUNNER_MEMORY. */
function limits(units: CiUnit[]) {
  const unit = units.find((u) => u.unit.startsWith("factory-linux-runner@") && u.cpus);
  if (!unit) return null;
  const memory = unit.memory?.replace(/^(\d+)g$/i, "$1 GB").replace(/^(\d+)m$/i, "$1 MB");
  return `${unit.cpus} CPU${memory ? ` · ${memory}` : ""} each`;
}

function SlotRow({ slot, label, now }: { slot: CiSlot; label: string; now: number }) {
  const job = slot.current_job;
  const words =
    slot.state === "busy" && job
      ? null
      : slot.state === "offline"
        ? (slot.detail ?? "")
        : slot.state === "standby"
          ? "not registered, as usual"
          : "";
  return (
    <li className="ci-slot" data-state={slot.state}>
      <span className="ci-slot-dot" data-state={slot.state} aria-hidden="true" />
      <span className="ci-slot-name">{label}</span>
      <span className="ci-slot-state">
        <span className="ci-slot-word">{slotWord[slot.state] ?? slot.state}</span>
        {job ? (
          <>
            {" · "}
            {job.url ? (
              <a href={job.url} target="_blank" rel="noreferrer">
                {job.repo ?? "?"} · {job.job ?? "?"}
              </a>
            ) : (
              `${job.repo ?? "?"} · ${job.job ?? "?"}`
            )}
            {job.started_ms ? <span className="muted"> · {ms(now - job.started_ms)}</span> : null}
          </>
        ) : words ? (
          <span className="muted"> · {words}</span>
        ) : null}
      </span>
    </li>
  );
}

function MachineTile({
  name,
  href,
  note,
  chip,
  slots,
  label,
  now,
}: {
  name: string;
  href: string | null;
  note: string;
  chip: { tone: Tone; text: string };
  slots: CiSlot[];
  label: (slot: CiSlot) => string;
  now: number;
}) {
  return (
    <Tile
      className="ci-machine"
      tone={chip.tone === "fail" ? "fail" : chip.tone === "warn" ? "warn" : undefined}
    >
      <div className="row">
        <h3 className="ci-machine-name">
          {href ? (
            <a href={href}>
              {name}
              <ArrowUpRight aria-hidden="true" size={14} className="tile-link-hint" />
            </a>
          ) : (
            name
          )}
        </h3>
        <StatusChip tone={chip.tone} icon={chip.tone === "fail"}>
          {chip.text}
        </StatusChip>
      </div>
      <p className="muted ci-machine-note">{note}</p>
      {slots.length ? (
        <ul className="ci-slots" aria-label={`${name} runners`}>
          {slots.map((slot) => (
            <SlotRow key={slot.slot} slot={slot} label={label(slot)} now={now} />
          ))}
        </ul>
      ) : (
        <p className="empty">No runner registered.</p>
      )}
    </Tile>
  );
}

/** ok when every slot is up, warn when some are, fail when none are. */
function readiness(slots: CiSlot[]): { tone: Tone; text: string } {
  const ready = slots.filter((slot) => slot.state !== "offline").length;
  return {
    tone: !slots.length || ready === 0 ? "fail" : ready < slots.length ? "warn" : "ok",
    text: `${ready} of ${slots.length} ready`,
  };
}

/**
 * One tile per machine: factory-gpu's Linux slots, the Mac minis and the black-Mac overflow,
 * each slot idle, busy (with the job and for how long) or offline. GitHub's old offline
 * registrations are folded away and counted once underneath.
 */
export function Machines({ view, now }: { view: CiView; now: number }) {
  const fleet = view.fleet ?? NO_FLEET;
  const black = fleet.overflow[0];
  const gpu = readiness(fleet.linux);
  const mac = readiness(fleet.mac);
  return (
    <Panel
      title="Machines"
      subtitle="Where CI jobs run: one row per runner, with the job it is running"
      icon={<Server />}
      tone={gpu.tone === "fail" || mac.tone === "fail" ? "warn" : undefined}
    >
      {fleet.known ? (
        <div className="ci-machines">
          <MachineTile
            name="factory-gpu"
            href="/devices/factory-gpu"
            note={`Linux slots${limits(view.local.units) ? ` · ${limits(view.local.units)}` : ""}`}
            chip={gpu}
            slots={fleet.linux}
            label={(slot) => `Slot ${slot.slot}`}
            now={now}
          />
          <MachineTile
            name="Mac mini"
            href="/devices/factory-mac"
            note="iPhone and other Mac jobs"
            chip={mac}
            slots={fleet.mac}
            label={(slot) => slot.slot}
            now={now}
          />
          <MachineTile
            name="black Mac"
            href={null}
            note="Overflow: joins only while both Mac minis are busy or offline, and the laptop is awake"
            chip={
              black?.state === "busy" || black?.state === "idle"
                ? { tone: "ok", text: black.state === "busy" ? "Helping" : "Ready" }
                : { tone: "neutral", text: "Standby (overflow)" }
            }
            slots={fleet.overflow}
            label={() => "black-mac"}
            now={now}
          />
        </div>
      ) : (
        <p className="status-warn">
          The runner list could not be read this poll
          {view.runners.detail ? `: ${view.runners.detail}` : "."}
        </p>
      )}
      {fleet.stale_registrations ? (
        <p className="muted">
          {fleet.stale_registrations} old runner registration
          {fleet.stale_registrations === 1 ? "" : "s"} GitHub still lists as offline{" "}
          {fleet.stale_registrations === 1 ? "is" : "are"} not counted; GitHub removes them on its
          own.
        </p>
      ) : null}
    </Panel>
  );
}

const ORDER = ["ours", "our_linux", "our_mac", "mixed", "github", "unknown"];

function LastRun({ repo, now }: { repo: CiRepo; now: number }) {
  const placement = repo.placement;
  if (placement.last_run_id == null) return <span className="muted">No runs seen</span>;
  const result = runResult({
    status: placement.last_run_status ?? null,
    conclusion: placement.last_run_conclusion ?? null,
  });
  const runners = [...new Set(placement.last_run_runners.map(runnerWord))];
  return (
    <>
      <StatusBadge
        assessment={{ status: result.status }}
        now={now}
        label={result.word}
        className="ci-run-result"
      />
      <span className="ci-where-last">
        {placement.last_run_url ? (
          <a href={placement.last_run_url} target="_blank" rel="noreferrer">
            {runners.join(", ") || "no runner yet"}
          </a>
        ) : (
          runners.join(", ") || "no runner yet"
        )}
        <span className="muted">
          {" "}
          · {placement.last_run_workflow ?? "?"} · {seen(placement.last_run_created_ms, now)}
        </span>
      </span>
    </>
  );
}

/**
 * Every repository with runs: where its jobs run now (the latest run of each workflow), the
 * runner its last run used and that run's result. A repository the fallback moved to GitHub
 * says so.
 */
export function WhereReposRun({ view, now }: { view: CiView; now: number }) {
  const repos = view.repos
    .filter((repo) => repo.placement.last_run_id != null || repo.variables.linux_runner)
    .sort(
      (a, b) =>
        ORDER.indexOf(a.placement.runs_on) - ORDER.indexOf(b.placement.runs_on) ||
        a.name.localeCompare(b.name),
    );
  const moved = repos.filter((repo) => repo.placement.fallback_switched).length;
  return (
    <Panel
      title="Where each repo runs"
      subtitle="From each workflow's latest run · Our Linux is factory-gpu, Our Mac the Mac minis or black Mac"
      icon={<GitBranch />}
      tone={moved ? "warn" : undefined}
      action={
        moved ? (
          <StatusChip tone="warn" dot>
            {moved} moved to GitHub by the fallback
          </StatusChip>
        ) : undefined
      }
    >
      {repos.length ? (
        <ul className="ci-where" aria-label="Repositories">
          {repos.map((repo) => {
            const detail = placementDetail(repo.placement);
            return (
              <li key={repo.name} className="ci-where-row">
                <span className="ci-where-name">
                  <span className="font-medium">{repo.name}</span>
                  {repo.variables.linux_runner ? (
                    <span className="muted">LINUX_RUNNER {repo.variables.linux_runner}</span>
                  ) : null}
                </span>
                <span className="ci-where-on">
                  {repo.placement.fallback_switched ? (
                    <span className="status-warn">GitHub · moved by the fallback</span>
                  ) : (
                    <span data-runs-on={repo.placement.runs_on}>
                      {runsOnLabel[repo.placement.runs_on] ?? repo.placement.runs_on}
                    </span>
                  )}
                  {detail ? <span className="muted">{detail}</span> : null}
                </span>
                <span className="ci-where-run">
                  <LastRun repo={repo} now={now} />
                </span>
              </li>
            );
          })}
        </ul>
      ) : (
        <p className="empty">No repository's runs are readable yet.</p>
      )}
    </Panel>
  );
}
