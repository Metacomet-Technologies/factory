import type { ReactNode } from "react";
import { STATUS_TONE, type Assessment, type Status } from "@/lib/status";
import { StatusBadge, StatusIcon } from "./status-chip";

export type VerdictProblem = { name: string; href: string; assessment: Assessment };

/**
 * Verdict: the overview's status banner, the answer to "is everything OK?". The worst
 * status's icon, a headline ("All systems healthy", "2 things need attention"), the insight
 * sentence, and one chip per problem, worst first, each linking to the page that explains
 * it. The chip row always keeps its reserved height (one row, two on phones), so problems
 * arriving or clearing never move the page. The banner points; the pages explain.
 */
export function Verdict({
  status,
  headline,
  insight,
  problems,
  updated,
  now,
}: {
  status: Status;
  headline: string;
  insight: string;
  problems: VerdictProblem[];
  updated?: ReactNode | undefined;
  now: number;
}) {
  return (
    <section
      data-slot="verdict"
      data-tone={STATUS_TONE[status]}
      data-status={status}
      className="panel verdict"
      aria-label="Status"
      role="status"
      aria-live="polite"
    >
      <span className="verdict-icon" aria-hidden="true">
        <StatusIcon status={status} size={20} />
      </span>
      <div className="verdict-body">
        <p className="verdict-title">{headline}</p>
        <p className="verdict-insight">{insight}</p>
        <ul
          className="verdict-items"
          aria-label="Attention items"
          tabIndex={problems.length ? 0 : undefined}
        >
          {problems.map((problem) => (
            <li key={problem.name}>
              <a href={problem.href} className="verdict-link">
                <StatusBadge
                  assessment={problem.assessment}
                  now={now}
                  subject={problem.name}
                  named
                />
              </a>
            </li>
          ))}
        </ul>
      </div>
      {updated != null && <p className="verdict-rest">{updated}</p>}
    </section>
  );
}
