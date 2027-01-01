import { describe, expect, it } from "vite-plus/test";
import { breakGaps, type SeriesPoint } from "./series";

const minute = 60_000;
const at = (...minutes: number[]): SeriesPoint[] =>
  minutes.map((m, i) => ({ ts_ms: m * minute, temp: 40 + i }));
const gaps = (data: SeriesPoint[]) =>
  breakGaps(data, ["temp"]).filter((point) => point.temp === null);

describe("breakGaps", () => {
  it("keeps a line whose first readings are closer than the rest", () => {
    // PiKVM's live history: a read, another 1 min later, then one every 4 min.
    expect(gaps(at(0, 1, 5, 9, 13, 17, 21))).toEqual([]);
  });

  it("breaks the line once across an outage longer than two intervals", () => {
    expect(gaps(at(0, 4, 8, 12, 40, 44, 48))).toEqual([{ ts_ms: 16 * minute, temp: null }]);
  });
});
