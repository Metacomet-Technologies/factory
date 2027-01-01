#!/usr/bin/env bash
# Local and CI share this entrypoint. No args: fast Linux engineering checks;
# --all: every group, including kiosk/browser checks. Named groups shard CI.
set -euo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
if (($# == 0)); then set -- rust shell deploy compat units workers; fi
exec "$root/scripts/check" --all "$@"
