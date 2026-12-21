#!/usr/bin/env bash
# Usage: sudo bash install-relay-dispatch.sh PREBUILT_BINARY [--check-only]
#        op read ... | sudo bash install-relay-dispatch.sh [PREBUILT_BINARY] --route NAME --stdin
# Snapshot and rollback include config and keys, root-only. No build as root.
set -Eeuo pipefail
umask 0077
here=$(dirname "$(realpath "$0")")
# shellcheck source=deploy/relay-dispatch/relay-dispatch-state.sh
source "$here/relay-dispatch-state.sh"
binary='' route='' use_stdin=false check_only=false
while (($#)); do
    case $1 in
        --check-only) check_only=true; shift ;;
        --route) (($# >= 2)) || fail 'Missing route name'; route=$2; shift 2 ;;
        --stdin) use_stdin=true; shift ;;
        -*) fail 'Unknown option' ;;
        *) [[ -z $binary ]] || fail 'Only one prebuilt binary allowed'; binary=$1; shift ;;
    esac
done
[[ -n $binary || ( -n $route && $use_stdin == true ) ]] || fail 'Prebuilt binary or --route NAME --stdin required'
[[ ( -n $route && $use_stdin == true ) || ( -z $route && $use_stdin == false ) ]] || fail '--route NAME and --stdin must be used together'
for command in systemctl hostname getent useradd groupadd install cmp mktemp curl python3 runuser stat sudo git ss realpath; do
    command -v "$command" >/dev/null || fail "Missing command: $command"
done
[[ -n $root || -d /run/systemd/system ]] || fail 'systemd required.'
[[ $(hostname -s) == factory-gpu ]] || fail 'Not factory-gpu; nothing changed.'
checkout=$(dirname "$(dirname "$here")")
if [[ -n $binary ]]; then
    [[ -f $binary && -x $binary ]] || fail 'Prebuilt executable required'
    binary=$(realpath "$binary")
    [[ $binary != "$root/usr/local/bin/factory-relay-dispatch" ]] || fail 'Use a separate prebuilt binary'
    [[ $(head -c 4 "$binary" | od -An -tx1 | tr -d ' \n') == 7f454c46 ]] || fail 'Not an ELF binary'
    grep -qaF factory_relay_dispatch "$binary" || fail 'Not factory-relay-dispatch'
    info=$(sudo -u agent "$binary" --build-info) || fail 'Cannot read artifact build info'
    head=$(sudo -u agent git -C "$checkout" rev-parse HEAD)
    status=$(sudo -u agent git -C "$checkout" status --porcelain)
    [[ -z $status ]] || fail 'Checkout is dirty; rebuild from clean main'
    python3 -c 'import json,sys; d=json.loads(sys.argv[1]); s=d.get("git_sha"); sys.exit(not (isinstance(s,str) and len(s)>=7 and sys.argv[2].startswith(s) and d.get("git_dirty") is False))' "$info" "$head" \
        || fail 'Artifact must match the clean checkout; rebuild'
else
    [[ -x $root/usr/local/bin/factory-relay-dispatch ]] || fail 'Install a prebuilt binary first'
fi
for path in "${files[@]}" var/backups/factory-relay-dispatch; do safe "$root/$path"; done
if getent passwd factory-relay-dispatch >/dev/null; then
    account=$(getent passwd factory-relay-dispatch)
    uid=$(cut -d: -f3 <<< "$account")
    [[ $uid =~ ^[0-9]+$ && $uid -gt 0 && $uid -lt 1000 && $(cut -d: -f6 <<< "$account") == /var/lib/factory-relay-dispatch && $(cut -d: -f7 <<< "$account") == */nologin ]] || fail 'Review existing service account'
fi
check_state
snapshot=
stage=$(mktemp -d)
trap 'rm -rf -- "$stage"' EXIT
trap 'printf "ERROR: install failed at line %s. Rollback: sudo bash %q %q\n" "$LINENO" "$here/rollback-relay-dispatch.sh" "${snapshot:-<no snapshot; nothing installed>}" >&2' ERR
port=$(python3 "$here/prepare-config.py" "${root:-/}" "$stage" "$route" "$use_stdin")
if [[ $(systemctl is-active "$unit" 2>/dev/null || true) != active && -n $(ss -H -ltn "sport = :$port") ]]; then
    fail 'Health port is in use by another process'
fi
if $check_only; then echo 'Read-only check passed; nothing installed.'; exit 0; fi
snapshot_files
stop_unit
if ! getent group factory-agents >/dev/null; then groupadd --system factory-agents; fi
if ! getent passwd factory-relay-dispatch >/dev/null; then
    useradd --system --user-group --no-create-home --home-dir /var/lib/factory-relay-dispatch --shell /usr/sbin/nologin --comment 'factory relay dispatch' factory-relay-dispatch
fi
install -d -o root -g factory-relay-dispatch -m 0750 "$root/etc/factory-relay-dispatch"
install -d -o root -g root -m 0700 "$root/etc/factory-relay-dispatch/credentials"
install -d -m 0755 "$root/usr/local/bin" "$root/etc/systemd/system"
if [[ -n $binary ]]; then install -o root -g root -m 0755 "$binary" "$root/usr/local/bin/factory-relay-dispatch"; fi
install -o root -g factory-relay-dispatch -m 0640 "$stage/routes.toml" "$root/etc/factory-relay-dispatch/routes.toml"
if $use_stdin; then install -o root -g root -m 0600 "$stage/key" "$root/etc/factory-relay-dispatch/credentials/$route"; fi
install -o root -g root -m 0644 "$stage/unit" "$root/etc/systemd/system/$unit"
systemctl daemon-reload
systemctl enable "$unit"
systemctl restart "$unit"
wait_healthy
echo "Installed factory-relay-dispatch; health on loopback port $port (check routes_configured)."
echo "Backup: $snapshot"
echo "Rollback: sudo bash $here/rollback-relay-dispatch.sh $snapshot"
