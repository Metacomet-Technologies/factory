/** One chart row: a time and a value per series, null where nothing was read. */
export type SeriesPoint = { ts_ms: number } & Record<string, number | null>;

/**
 * Inserts a null row wherever consecutive points are more than two sample intervals apart,
 * so a chart breaks its line there instead of bridging the outage. The interval is the median
 * step: one pair of readings closer than usual (PiKVM's first two, 60 s apart, then every
 * 4 min) must not turn every regular step into a gap.
 */
export function breakGaps(data: SeriesPoint[], keys: string[]): SeriesPoint[] {
  const steps = data
    .slice(1)
    .map((point, i) => point.ts_ms - data[i]!.ts_ms)
    .filter((step) => step > 0)
    .sort((a, b) => a - b);
  if (!steps.length) return data;
  const interval = steps[Math.floor(steps.length / 2)]!;
  const out: SeriesPoint[] = [];
  data.forEach((point, i) => {
    const previous = data[i - 1];
    if (previous && point.ts_ms - previous.ts_ms > 2 * interval) {
      const gap: SeriesPoint = { ts_ms: previous.ts_ms + interval };
      for (const key of keys) gap[key] = null;
      out.push(gap);
    }
    out.push(point);
  });
  return out;
}
