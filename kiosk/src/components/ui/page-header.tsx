import type { ReactNode } from "react";
import { cn } from "@/lib/utils";

/**
 * PageHeader: eyebrow + title on the left, an optional aside (links, refresh note) on the right.
 * Every routed page starts with one so the rhythm under the top bar is identical. Details pages
 * pass `status` (a StatusBadge beside the title) and `insight`, the one sentence that says
 * what the page found, so status and insight come before anything else.
 */
export function PageHeader({
  eyebrow,
  title,
  status,
  insight,
  aside,
  className,
}: {
  eyebrow?: ReactNode | undefined;
  title: ReactNode;
  status?: ReactNode | undefined;
  insight?: ReactNode | undefined;
  aside?: ReactNode | undefined;
  className?: string | undefined;
}) {
  return (
    <div data-slot="page-header" className={cn("page-header", className)}>
      <div className="page-heading">
        {eyebrow && <p className="eyebrow">{eyebrow}</p>}
        <div className="page-title-row">
          <h2 className="page-title">{title}</h2>
          {status}
        </div>
        {insight != null && <p className="page-insight">{insight}</p>}
      </div>
      {aside && <div className="page-aside muted">{aside}</div>}
    </div>
  );
}
