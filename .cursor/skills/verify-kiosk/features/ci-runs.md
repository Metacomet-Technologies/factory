# CI runs per day

/ci's Runs per day chart shows passed, failed and skipped or cancelled runs for each local day: today and the 6 days before it, or the last 30 days.

## Sub-features

- `ci-runs-7d` is the default: exactly 7 bars, each labelled with its short weekday and date (`Fri 1`).
- `ci-runs-30d` requests 30 days: 30 bars, each labelled upright with its day of the month (`27`), with the month on the first bar and on each 1st (`Jan 1`).
- Every bar ends on the same baseline, and no two labels overlap, at desktop and at 390 px.
- Hovering, tapping or focusing a bar opens its tooltip: full date, total runs, passed / failed / skipped / cancelled, pass rate, busiest repositories and where its jobs ran. The bars are one tab stop; the arrow keys, Home and End move between days and Escape closes the tooltip.

## How to get to it (user POV)

- Open `/ci` and scroll to the panel titled `Runs per day`; choose `7d` or `30d` in the control labeled `Runs per day range`.

## Driving it with verify.mjs

Preconditions:

- `verify.mjs doctor` succeeds for this `VERIFY_ROOT`.
- The mock's `/v1/ci/daily?range=7d` has 8 calendar days, like the API's 168-hour window.

- **Week.** At 1280 and 390 px wide, load `http://127.0.0.1:4181/ci`. The group named `CI runs per day over 7 days: …` has 7 bars, every one labelled, with no labels overlapping or leaving the chart, and stacks whose bottoms differ by at most 0.5 px. Hover (1280) or tap (390) the last bar: the tooltip names its runs and each result and stays on screen.
- **Month.** Choose `30d` inside `Runs per day range`. The browser requests `GET /v1/ci/daily?range=30d…`, and the group for 30 days passes the same checks.
- **Run it.** `node .cursor/skills/verify-kiosk/verify.mjs drive ci-runs` does every step above.
- **Proof.** `$VERIFY_ROOT/evidence/ci-runs/` holds `<width>-<range>.png` for both widths and ranges, and `bars.txt` with each one's bar count, baseline spread, labels and tooltip text.

## Gotchas

- A label row only as tall as its text lifts the labelled bars off the baseline; the row has a fixed height so empty labels keep it.
- At 390 px a 30-day bar is about 9 px wide: the dates stand upright to fit.
