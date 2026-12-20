#!/usr/bin/env bash
# Restore the factory-relay-pull binary, unit and enabled/running state recorded
# in an install snapshot (removed when that install added them). The key, the
# database, the media directory and the account stay; a newer database schema is
# never downgraded automatically (docs/relay-pull.md).
# Usage: sudo bash deploy/relay-pull/rollback-relay-pull.sh SNAPSHOT
set -Eeuo pipefail
umask 0077
here=$(dirname "$(realpath "$0")")
# shellcheck source=deploy/relay-pull/relay-pull-state.sh
source "$here/relay-pull-state.sh"
[[ $# == 1 && -d $1 && -f $1/complete ]] || fail 'Usage: rollback-relay-pull.sh COMPLETE_SNAPSHOT'
original=$(realpath "$1")
safe "$original"
for path in "${files[@]}"; do safe "$root/$path"; done
[[ -f $original/$unit.enabled && -f $original/$unit.active ]] || fail 'Incomplete state snapshot.'
case $(cat "$original/$unit.enabled") in enabled|disabled|static|indirect|not-found|'') ;; *) fail 'Invalid saved enabled state.' ;; esac
case $(cat "$original/$unit.active") in active|inactive|unknown|failed|'') ;; *) fail 'Invalid saved active state.' ;; esac
trap 'printf "ERROR: rollback failed at line %s; the displaced files are in %q\n" "$LINENO" "${snapshot:-$original}" >&2' ERR
# Keep the displaced deployment too.
snapshot_files
displaced=$snapshot
snapshot=$original
stop_unit
if [[ $(systemctl is-enabled "$unit" 2>/dev/null || true) == enabled ]]; then systemctl disable "$unit"; fi
for path in "${files[@]}"; do
    if [[ -f $snapshot/$path ]]; then
        cp -a -- "$snapshot/$path" "$root/$path"
    else
        rm -f -- "$root/$path"
    fi
done
systemctl daemon-reload
if [[ $(cat "$snapshot/$unit.enabled") == enabled ]]; then systemctl enable "$unit"; fi
if [[ $(cat "$snapshot/$unit.active") == active ]]; then
    systemctl start "$unit"
    wait_healthy
else
    ! systemctl is-active --quiet "$unit" || fail "$unit is still active"
fi
echo "Restored the files and state from $snapshot; the displaced deployment is in $displaced."
echo 'Key, database, media and the factory-relay-pull account were not touched.'
