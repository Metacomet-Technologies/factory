const compact = new Intl.NumberFormat("en-US", { notation: "compact", maximumFractionDigits: 1 });
const dollars = new Intl.NumberFormat("en-US", { style: "currency", currency: "USD" });
export const count = (value: number | null | undefined) =>
  value == null ? "—" : compact.format(value);
export const usd = (value: number | null | undefined) =>
  value == null ? "—" : dollars.format(value);
export const number = (value: number | null | undefined, unit = "") =>
  value == null
    ? "—"
    : `${new Intl.NumberFormat("en-US", { maximumFractionDigits: 1 }).format(value)}${unit ? ` ${unit}` : ""}`;
export const ms = (value: number | null | undefined) =>
  value == null
    ? "—"
    : value < 1000
      ? `${Math.round(value)} ms`
      : value < 60_000
        ? `${number(value / 1000)} s`
        : value < 3_600_000
          ? `${number(value / 60_000)} min`
          : value < 86_400_000
            ? `${number(value / 3_600_000)} h`
            : `${number(value / 86_400_000)} d`;
/** Bits per second as Mb/s: whole numbers from 100 Mb/s, one decimal below. */
export const mbps = (bps: number | null | undefined) =>
  bps == null
    ? "—"
    : `${new Intl.NumberFormat("en-US", { maximumFractionDigits: bps >= 100e6 ? 0 : 1 }).format(bps / 1e6)} Mb/s`;
export const seen = (value: number | null | undefined, now = Date.now()) =>
  value == null ? "—" : now - value < 1000 ? "just now" : `${ms(now - value)} ago`;
export const time = (value: number) =>
  new Date(value).toLocaleTimeString("en-US", {
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
    hour12: false,
  });
/** Decimal bytes, as podman and GitHub report sizes: 6.4 GB, 210 MB. */
export const bytes = (value: number | null | undefined) => {
  if (value == null) return "—";
  const units = ["B", "kB", "MB", "GB", "TB"];
  let scaled = value;
  let unit = 0;
  while (Math.abs(scaled) >= 1000 && unit < units.length - 1) {
    scaled /= 1000;
    unit += 1;
  }
  return `${new Intl.NumberFormat("en-US", { maximumFractionDigits: unit ? 1 : 0 }).format(scaled)} ${units[unit]}`;
};
/** Job time as whole minutes (GitHub bills Actions in minutes). */
export const minutes = (value: number | null | undefined) =>
  value == null ? "—" : `${new Intl.NumberFormat("en-US").format(Math.round(value / 60_000))} min`;

/** The window a history range covers, for chart subtitles. */
export const rangeWindow = (range: string) =>
  range === "1h"
    ? "last hour"
    : range === "24h"
      ? "last 24 h"
      : range === "7d"
        ? "last 7 days"
        : range === "30d"
          ? "last 30 days"
          : range;
/**
 * A chart's range options, with 30d only once its stored history reaches back more than a
 * week, or while 30d is selected elsewhere on the page, so the toggle always shows the range.
 */
export const withMonth = <R extends string>(
  ranges: readonly R[],
  sinceMs: number | null | undefined,
  now: number,
  current?: string,
): readonly (R | "30d")[] =>
  (sinceMs != null && now - sinceMs > 7 * 86_400_000) || current === "30d"
    ? [...ranges, "30d"]
    : ranges;
