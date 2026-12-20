#!/usr/bin/env bash
# Install factory-relay-pull on factory-gpu (docs/relay-pull.md).
# Usage: sudo bash deploy/relay-pull/install-relay-pull.sh PREBUILT_BINARY [--check-only]
# The Ed25519 key must already be /etc/factory-relay-pull/relay-pull-ed25519.pem,
# root:root 0600; this script never reads, prints or copies it. It snapshots the
# binary, unit and database, creates the factory-agents group (dispatch socket
# access) if missing, installs, then enables and starts the service and
# requires a healthy /healthz. The database and media are never deleted.
set -Eeuo pipefail
umask 0077
here=$(dirname "$(realpath "$0")")
# shellcheck source=deploy/relay-pull/relay-pull-state.sh
source "$here/relay-pull-state.sh"
usage='Usage: install-relay-pull.sh PREBUILT_BINARY [--check-only]'
# MET-239: refuse an artifact not built from this clean checkout. No override;
# a mismatch means rebuild. Runs before any change.
verify_artifact() {
    local name=$1 info=$2 checkout=$3 sha dirty head status
    sha=$(python3 -c 'import json, sys; v = json.loads(sys.argv[1]).get("git_sha"); print(v if isinstance(v, str) else "")' "$info" 2>/dev/null) \
        || fail "Artifact $name build info is not a JSON object; rebuild from $checkout."
    dirty=$(python3 -c 'import json, sys; print(json.dumps(json.loads(sys.argv[1]).get("git_dirty")))' "$info")
    head=$(sudo -u agent git -C "$checkout" rev-parse HEAD) || fail "Cannot read the checkout commit: $checkout"
    status=$(sudo -u agent git -C "$checkout" status --porcelain) || fail "Cannot read the checkout status: $checkout"
    [[ -n $sha && $sha != unknown ]] || fail "Artifact $name has no build SHA (missing or unknown); rebuild from $checkout."
    [[ $dirty == false ]] || fail "Artifact $name was built from a dirty tree (git_dirty: $dirty); rebuild from a clean checkout."
    [[ -z $status ]] || fail "Checkout $checkout is dirty; commit or discard changes, then rebuild."
    # Local builds embed the 7-char SHA, release artifacts the full one: accept either prefix of HEAD.
    [[ ${#sha} -ge 7 && $head == "$sha"* ]] || fail "Artifact $name built at $sha but checkout $checkout is at $head; rebuild at $head."
    printf 'Artifact %s built at %s matches checkout\n' "$name" "$sha"
}
[[ $# -eq 1 || ( $# -eq 2 && $2 == --check-only ) ]] || fail "$usage"
check_only=false
[[ ${2:-} == --check-only ]] && check_only=true
for command in systemctl hostname getent useradd groupadd install cmp mktemp curl python3 runuser id stat cut od head grep sudo git ss realpath date sha256sum; do
    command -v "$command" >/dev/null || fail "Missing command: $command"
done
[[ -n $root || -d /run/systemd/system ]] || fail 'systemd required.'
[[ $(hostname -s) == factory-gpu ]] || fail "This host is $(hostname -s), not factory-gpu; nothing changed."
[[ -f $1 && -x $1 ]] || fail "Prebuilt executable required: $1"
binary=$(realpath "$1")
[[ $binary != "$(realpath -m "$root/usr/local/bin/factory-relay-pull")" ]] || fail 'Use a separate prebuilt binary, not the installed destination.'
[[ $(head -c 4 "$binary" | od -An -tx1 | tr -d ' \n') == 7f454c46 ]] || fail "Not an ELF binary: $binary"
grep -qaF factory_relay_pull "$binary" || fail "Not factory-relay-pull: $binary"
# Run agent-built code as agent, never as root.
checkout=$(dirname "$(dirname "$here")")
info=$(sudo -u agent "$binary" --build-info) || fail "factory-relay-pull --build-info failed; rebuild from $checkout."
verify_artifact factory-relay-pull "$info" "$checkout"
key=etc/factory-relay-pull/relay-pull-ed25519.pem
db=var/lib/factory-relay-pull/relay-pull.db
for path in "${files[@]}" "$key" "$db" var/lib/factory-relay-pull/media var/backups/factory-relay-pull; do
    safe "$root/$path"
done
for path in "${files[@]}" "$db"; do
    [[ ! -e $root/$path || -f $root/$path ]] || fail "Regular file required: /$path"
done
[[ ! -e $root/var/lib/factory-relay-pull || -d $root/var/lib/factory-relay-pull ]] || fail 'Directory required: /var/lib/factory-relay-pull'
# Contents are never read: mode and owner only.
[[ -f $root/$key && -s $root/$key && $(stat -c %a "$root/$key") == 600 ]] || fail "Root-only 0600 key required: /$key (Devon installs it first)."
[[ -n $root || $(stat -c %u:%g "$root/$key") == 0:0 ]] || fail "Key must be owned by root:root: /$key"
if getent passwd factory-relay-pull >/dev/null; then
    account=$(getent passwd factory-relay-pull)
    uid=$(cut -d: -f3 <<< "$account")
    [[ $uid =~ ^[0-9]+$ && $uid -gt 0 && $uid -lt 1000 ]] || fail 'factory-relay-pull exists but is not a system user.'
    [[ $(cut -d: -f6 <<< "$account") == /var/lib/factory-relay-pull && $(cut -d: -f7 <<< "$account") == */nologin ]] || fail 'Review the existing factory-relay-pull account.'
fi
check_state
if [[ $(systemctl is-active "$unit" 2>/dev/null || true) != active && -n $(ss -H -ltn 'sport = :8091') ]]; then
    fail 'Port 127.0.0.1:8091 is in use by another process; see docs/relay-pull.md.'
fi
if $check_only; then
    echo "Read-only check passed. Key /$key: present, 0600 (contents not read)."
    getent group factory-agents >/dev/null || echo 'Will create group: factory-agents'

    for path in "${files[@]}"; do
        if [[ ! -f $root/$path ]]; then echo "Will install: /$path"
        elif [[ $path == usr/local/bin/* ]] && cmp -s "$binary" "$root/$path"; then echo "Up to date: /$path"
        elif [[ $path == etc/* ]] && cmp -s "$here/$unit" "$root/$path"; then echo "Up to date: /$path"
        else echo "Will replace: /$path"; fi
    done
    echo 'Check only: nothing changed.'
    exit 0
fi
snapshot=
trap 'printf "ERROR: install failed at line %s. Rollback: sudo bash %q %q\n" "$LINENO" "$here/rollback-relay-pull.sh" "${snapshot:-<no snapshot taken; nothing changed>}" >&2' ERR
snapshot_files
# Quiesce the only writer before the database snapshot and any migration.
stop_unit
if [[ -f $root/$db ]]; then
    python3 - "$root/$db" "$snapshot/relay-pull.db" <<'PY'
import pathlib, sqlite3, sys
with sqlite3.connect(pathlib.Path(sys.argv[1]).as_uri() + '?mode=ro', uri=True) as source:
    with sqlite3.connect(sys.argv[2]) as target:
        source.backup(target)
        assert target.execute('PRAGMA integrity_check').fetchall() == [('ok',)]
        for (name,) in source.execute("SELECT name FROM sqlite_schema WHERE type='table'"):
            quoted = '"' + name.replace('"', '""') + '"'
            assert source.execute(f'SELECT count(*) FROM {quoted}').fetchone() == target.execute(f'SELECT count(*) FROM {quoted}').fetchone()
PY
fi
if ! getent group factory-agents >/dev/null; then
    groupadd --system factory-agents
fi
if ! getent passwd factory-relay-pull >/dev/null; then
    useradd --system --user-group --no-create-home --home-dir /var/lib/factory-relay-pull --shell /usr/sbin/nologin --comment 'factory relay pull' factory-relay-pull
fi
install -d -o factory-relay-pull -g factory-relay-pull -m 0700 "$root/var/lib/factory-relay-pull"
install -d -m 0755 "$root/usr/local/bin" "$root/etc/systemd/system"
if ! cmp -s "$binary" "$root/usr/local/bin/factory-relay-pull"; then
    install -o root -g root -m 0755 "$binary" "$root/usr/local/bin/factory-relay-pull"
fi
if ! cmp -s "$here/$unit" "$root/etc/systemd/system/$unit"; then
    install -o root -g root -m 0644 "$here/$unit" "$root/etc/systemd/system/$unit"
fi
systemctl daemon-reload
systemctl enable "$unit"
systemctl restart "$unit"
wait_healthy
echo "Installed factory-relay-pull ($(sha256sum "$binary" | cut -c1-12)); local API on 127.0.0.1:8091, dispatch socket /run/factory-relay-pull/dispatch.sock (group factory-agents)."
echo "Backup: $snapshot"
echo "Rollback: sudo bash $here/rollback-relay-pull.sh $snapshot"
