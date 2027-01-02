# CI runs per day

/ci's Runs per day chart shows passed, failed and skipped or cancelled runs for each local day: today and the 6 days before it, or the last 30 days.

## Sub-features

- `ci-runs-7d` is the default: exactly 7 bars, each labelled with its short weekday.
- `ci-runs-30d` requests 30 days: 30 bars, a date such as `Dec 27` under every fifth.
- Every bar ends on the same baseline, labelled or not.
- Hovering or focusing a bar shows its day's total and parts under the chart.

## How to get to it (user POV)

- Open `/ci` and scroll to the panel titled `Runs per day`; choose `7d` or `30d` in the control labeled `Runs per day range`.

## Driving it with verify.mjs

Preconditions:

- `verify.mjs doctor` succeeds for this `VERIFY_ROOT`.
- The mock's `/v1/ci/daily?range=7d` has 8 calendar days, like the API's 168-hour window.

- **Week.** Load `http://127.0.0.1:4181/ci`. The group named `CI runs per day over 7 days: …` has 7 bars whose stacks' bottoms differ by at most 0.5 px. Hovering the last bar shows `<day>: N runs (…)` under the chart.
- **Month.** Choose `30d` inside `Runs per day range`. The browser requests `GET /v1/ci/daily?range=30d…`, and the group for 30 days has 30 bars on one baseline, with the same hover readout.
- **Run it.** `node .cursor/skills/verify-kiosk/verify.mjs drive ci-runs` does every step above.
- **Proof.** `$VERIFY_ROOT/evidence/ci-runs/` holds `7d.png`, `30d.png` and `bars.txt` with each range's bar count, baseline spread, labels and hover text.

## Gotchas

- A label row only as tall as its text lifts the labelled bars off the baseline; the row has a fixed height so empty labels keep it.
