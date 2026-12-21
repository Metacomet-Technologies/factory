#!/usr/bin/env bash
# Restore binary, rendered unit, config/keys and enabled/running state.
# Usage: sudo bash deploy/relay-dispatch/rollback-relay-dispatch.sh SNAPSHOT
set -Eeuo pipefail
umask 0077
here=$(dirname "$(realpath "$0")")
# shellcheck source=deploy/relay-dispatch/relay-dispatch-state.sh
source "$here/relay-dispatch-state.sh"
[[ $# == 1 && -d $1 && -f $1/complete ]] || fail 'Usage: rollback-relay-dispatch.sh COMPLETE_SNAPSHOT'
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
    if [[ -d $root/$path ]]; then rm -rf -- "$root/${path:?}"; fi
    if [[ -e $snapshot/$path ]]; then
        mkdir -p "$(dirname "$root/$path")"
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
echo 'Config and credentials restored; the service account and relay-pull data were not touched.'
