import { useState, type ReactNode } from "react";
import { ChevronDown } from "lucide-react";
import { cn } from "@/lib/utils";

/** Drill-downs open in this page's URL hash, comma separated: `/ci#runners,access`. */
function openIds() {
  return decodeURIComponent(window.location.hash.slice(1)).split(",").filter(Boolean);
}

function keepOpen(id: string, open: boolean) {
  const ids = openIds().filter((item) => item !== id);
  if (open) ids.push(id);
  const { pathname, search } = window.location;
  // Replace, never push: opening a section is not a page, so Back still leaves the page.
  history.replaceState(
    history.state,
    "",
    `${pathname}${search}${ids.length ? `#${ids.join(",")}` : ""}`,
  );
}

/**
 * Drilldown: power-user detail behind a "Show details" bar, collapsed by default. A native
 * <details>, so the summary is a button with its expanded state, operated by Enter and Space.
 * Its content mounts on first open and stays mounted (charts and tables do no work while
 * nobody looks), and the URL hash keeps it open across a reload. The panels inside are the
 * page's existing ones, unchanged.
 */
export function Drilldown({
  id,
  title,
  description,
  className,
  children,
}: {
  /** Also the hash key: lower case, no commas. */
  id: string;
  title: string;
  description?: ReactNode | undefined;
  className?: string | undefined;
  children: ReactNode;
}) {
  const [open, setOpen] = useState(() => openIds().includes(id));
  const [mounted, setMounted] = useState(open);
  return (
    <details
      id={id}
      data-slot="drilldown"
      className={cn("drilldown", className)}
      open={open}
      onToggle={(event) => {
        const next = event.currentTarget.open;
        if (next === open) return;
        setOpen(next);
        if (next) setMounted(true);
        keepOpen(id, next);
      }}
    >
      <summary className="drilldown-summary">
        <span className="drilldown-text">
          <span className="drilldown-title">
            {open ? "Hide details" : "Show details"}: {title}
          </span>
          {description && <span className="drilldown-description">{description}</span>}
        </span>
        <ChevronDown aria-hidden="true" size={16} className="drilldown-chevron" />
      </summary>
      <div className="drilldown-body">{mounted && children}</div>
    </details>
  );
}
