import { ReferenceLine } from "recharts";
import type { Marker } from "../../lib/markers";

/**
 * Vertical markers for a Recharts time chart (call it inside the chart, not as a component:
 * Recharts reads its children's props). Each is a thin dashed line, `--fail` for Down events
 * and `--muted-foreground` otherwise, with a wide invisible hit line. Its label shows on
 * hover, on keyboard focus and on tap (`open`), flipped left of the line near the right edge.
 */
export function markerLines(
  markers: Marker[],
  [start, end]: [number, number],
  open: number | null,
  setOpen: (index: number | null) => void,
) {
  const span = Math.max(1, end - start);
  return markers.flatMap((marker, index) => {
    if (marker.ts_ms < start || marker.ts_ms > end) return [];
    const flip = (marker.ts_ms - start) / span > 0.55;
    return [
      <ReferenceLine
        key={`${marker.ts_ms}-${index}`}
        x={marker.ts_ms}
        ifOverflow="hidden"
        shape={(props: { x1?: number; x2?: number; y1?: number; y2?: number }) => {
          const { x1 = 0, y1 = 0, y2 = 0 } = props;
          const top = Math.min(y1, y2);
          return (
            <g
              className="chart-marker"
              data-tone={marker.tone}
              data-open={open === index || undefined}
              role="button"
              tabIndex={0}
              aria-label={`${marker.label}, ${new Date(marker.ts_ms).toLocaleString()}`}
              aria-expanded={open === index}
              onClick={() => setOpen(open === index ? null : index)}
              onKeyDown={(event) => {
                if (event.key === "Enter" || event.key === " ") {
                  event.preventDefault();
                  setOpen(open === index ? null : index);
                }
              }}
            >
              <line className="chart-marker-hit" x1={x1} x2={x1} y1={y1} y2={y2} />
              <line className="chart-marker-line" x1={x1} x2={x1} y1={y1} y2={y2} />
              <text
                className="chart-marker-label"
                x={flip ? x1 - 5 : x1 + 5}
                y={top + 11}
                textAnchor={flip ? "end" : "start"}
              >
                {marker.label}
              </text>
            </g>
          );
        }}
      />,
    ];
  });
}
