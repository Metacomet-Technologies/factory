#!/usr/bin/env bash
# Snapshot binary, rendered unit and root-only config/credentials for rollback.
state_dir=$(dirname "$(realpath "${BASH_SOURCE[0]}")")
unit=factory-relay-dispatch.service
files=(usr/local/bin/factory-relay-dispatch "etc/systemd/system/$unit" etc/factory-relay-dispatch)
health_url=http://127.0.0.1:8092/healthz
root=
if (( EUID != 0 )); then
    # Unprivileged fixture tests only: a fake root and PATH shims, no real changes.
    [[ -n ${RELAY_DISPATCH_TEST_ROOT:-} && -d $RELAY_DISPATCH_TEST_ROOT && $RELAY_DISPATCH_TEST_ROOT == /* && $RELAY_DISPATCH_TEST_ROOT != / ]] || { echo 'ERROR: Run as root.' >&2; exit 1; }
    root=$RELAY_DISPATCH_TEST_ROOT
else
    unset RELAY_DISPATCH_TEST_ROOT
    export PATH=/usr/sbin:/usr/bin:/sbin:/bin
fi
# After a snapshot exists, every failure also names the rollback command.
fail() {
    echo "ERROR: $*" >&2
    if [[ -n ${snapshot:-} ]]; then printf 'Rollback: sudo bash %q %q\n' "$state_dir/rollback-relay-dispatch.sh" "$snapshot" >&2; fi
    exit 1
}
safe() {
    local path=$1
    while [[ $path != / && -n $path ]]; do
        [[ ! -L $path ]] || fail "Unsafe symlink: $path"
        path=$(dirname "$path")
    done
}
check_state() {
    local enabled active
    [[ -z $(systemctl show "$unit" -p DropInPaths --value) ]] || fail "Review drop-ins: $unit"
    enabled=$(systemctl is-enabled "$unit" 2>/dev/null || true)
    case $enabled in enabled|disabled|static|indirect|not-found) ;; *) fail "Unsupported enabled state: $unit" ;; esac
    active=$(systemctl is-active "$unit" 2>/dev/null || true)
    case $active in active|inactive|unknown|failed) ;; *) fail "Transitional state; retry when settled: $unit" ;; esac
}
snapshot_files() {
    local path
    mkdir -p "$root/var/backups/factory-relay-dispatch"
    snapshot=$(mktemp -d "$root/var/backups/factory-relay-dispatch/$(date -u +%Y%m%dT%H%M%SZ).XXXXXX")
    for path in "${files[@]}"; do
        if [[ -e $root/$path ]]; then
            mkdir -p "$snapshot/$(dirname "$path")"
            cp -a -- "$root/$path" "$snapshot/$path"
        fi
    done
    systemctl is-enabled "$unit" > "$snapshot/$unit.enabled" 2>/dev/null || true
    systemctl is-active "$unit" > "$snapshot/$unit.active" 2>/dev/null || true
    touch "$snapshot/complete"
    echo "Rollback snapshot: $snapshot"
}
stop_unit() {
    if [[ $(systemctl show "$unit" -p LoadState --value) != not-found ]]; then
        systemctl stop "$unit"
    fi
}
# Bounded: 45 s of quiet 2 s probes as the service user, then one reported probe.
wait_healthy() {
    local seconds=45 deadline body
    if [[ -f $root/etc/factory-relay-dispatch/routes.toml ]]; then
        health_url=$(python3 - "$root/etc/factory-relay-dispatch/routes.toml" <<'PY'
import sys, tomllib
with open(sys.argv[1], 'rb') as f:
    addr = tomllib.load(f).get('dispatch', {}).get('healthz_addr', '127.0.0.1:8092')
print('http://' + addr + '/healthz')
PY
)
    fi
    [[ -z $root ]] || seconds=${RELAY_DISPATCH_TEST_HEALTH_SECONDS:-45}
    deadline=$((SECONDS + seconds))
    while (( SECONDS < deadline )); do
        if runuser -u factory-relay-dispatch -- curl -fs --max-time 2 --noproxy '*' -o /dev/null "$health_url"; then break; fi
        sleep 1
    done
    body=$(runuser -u factory-relay-dispatch -- curl -fsS --max-time 2 --noproxy '*' "$health_url") \
        || fail "factory-relay-dispatch health is not reachable: $health_url"
    # An unconfigured route is an observable gap, not an install/start failure.
    python3 -c 'import json, sys; sys.exit(json.loads(sys.argv[1]).get("status") not in ("ok", "degraded"))' "$body" 2>/dev/null \
        || fail "factory-relay-dispatch health is not valid: $health_url"
    systemctl is-active --quiet "$unit" || fail "$unit is not active"
}
