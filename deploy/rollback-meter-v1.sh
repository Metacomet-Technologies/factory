#!/usr/bin/env bash
set -Eeuo pipefail
umask 0077
fail() { printf 'ERROR: %s\n' "$*" >&2; exit 1; }
check_preserved_v0() {
    local snapshot_db=$1 legacy_db=$2 suffix
    cmp -s "$snapshot_db" "$legacy_db" || fail "Preserved v0 main file differs from its stopped snapshot: $legacy_db"
    for suffix in -wal -shm; do
        [[ ! -s "$legacy_db$suffix" ]] || cmp -s "$snapshot_db$suffix" "$legacy_db$suffix" || fail "Preserved v0 sidecar differs from its stopped snapshot: $legacy_db$suffix"
    done
}
[[ ${BASH_SOURCE[0]} == "$0" ]] || return 0
[[ $EUID -eq 0 ]] || fail 'Run as root: bash deploy/rollback-meter-v1.sh <snapshot-directory>.'
[[ $# -eq 1 ]] || fail 'Supply the exact installer snapshot directory.'
# MET-375: the snapshot's binary, unit and DB files are restored as root, so accept only an installer
# snapshot: a root-owned directory directly inside root-owned /var/backups/meter, never a caller-chosen path.
snapshot=$(realpath -e -- "$1") || fail "No snapshot directory: $1"
[[ -d $snapshot && $(dirname "$snapshot") == /var/backups/meter && $(stat -c %u "$snapshot") == 0 &&
    $(stat -c %u /var/backups/meter) == 0 && $(( 8#$(stat -c %a /var/backups/meter) & 8#022 )) == 0 ]] ||
    fail "Not an installer snapshot in /var/backups/meter: $1"
db=/srv/factory/meter/meter.db
legacy=/srv/factory/meter/meter.v0.db
trap 'printf "ERROR: rollback failed at line %s; snapshot retained at %s. Meter may remain stopped.\n" "$LINENO" "$snapshot" >&2' ERR
for command in systemctl cp rm cat mv mktemp date sudo curl touch sqlite3 flock realpath chmod chown cmp dirname sleep stat; do
    command -v "$command" >/dev/null || fail "Required command missing: $command"
done
[[ -f "$snapshot/complete" && -f "$snapshot/enabled" && -f "$snapshot/active" && -f "$snapshot/mode" ]] || fail 'Snapshot is incomplete.'
for name in binary unit; do
    if [[ -f "$snapshot/$name" && ! -e "$snapshot/$name.missing" ]]; then :
    elif [[ -f "$snapshot/$name.missing" && ! -e "$snapshot/$name" ]]; then :
    else fail "Invalid snapshot entry: $name"; fi
done
mode=$(cat "$snapshot/mode")
enabled=$(cat "$snapshot/enabled")
active=$(cat "$snapshot/active")
# v1/v2: the stopped v1/v2 generation is restored (the installer upgrades it in
# place to v3). v3: an install over v3 changed no schema, so the DB is kept.
# Snapshots of earlier installs over v2 (before v3) record mode v2 without
# db-changing; those also kept the DB.
case "$mode" in legacy|fresh|v1|v2|v3) ;; *) fail "Invalid DB mode: $mode" ;; esac
if [[ "$mode" == v3 && -f "$snapshot/db-changing" ]]; then fail 'A v3 snapshot never changes the DB.'; fi
if [[ ! -f "$snapshot/db-changing" && "$mode" =~ ^v[0-9]+$ ]]; then
    # A binary-only rollback restores the binary that ran on this generation. If
    # the DB has since been migrated, that binary would refuse to start: use the
    # migration's snapshot instead.
    [[ -f "$snapshot/version" ]] || fail 'Snapshot records no DB version.'
    current=$(sudo -u meter sqlite3 -readonly "$db" 'PRAGMA user_version;') || fail "Cannot read the current DB version: $db"
    [[ "$current" == "$(cat "$snapshot/version")" ]] || fail "Snapshot predates a DB migration (it ran on user_version $(cat "$snapshot/version"), the DB is now $current); roll back with the migration's snapshot."
fi
case "$enabled" in enabled|disabled|static|indirect|not-found) ;; *) fail "Invalid enable state: $enabled" ;; esac
case "$active" in active|inactive|failed|unknown) ;; *) fail "Invalid active state: $active" ;; esac
[[ ! -d /etc/systemd/system/meter.service.d ]] || fail 'Review meter unit drop-ins first.'
[[ -z $(systemctl show meter.service --property=DropInPaths --value) ]] || fail 'Review meter unit drop-ins first.'
for path in /usr/local/bin/meter /etc/systemd/system/meter.service "$db" "$db-wal" "$db-shm" "$legacy" "$legacy-wal" "$legacy-shm" /var/backups/factory-db/.backup.lock; do
    [[ ! -L "$path" && ( ! -e "$path" || -f "$path" ) ]] || fail "Unsafe destination: $path"
    parent=$(dirname "$path")
    while [[ "$parent" != / ]]; do
        [[ ! -L "$parent" && ( ! -e "$parent" || -d "$parent" ) ]] || fail "Unsafe directory: $parent"
        parent=$(dirname "$parent")
    done
done
source_name=meter.db
[[ "$mode" != legacy ]] || source_name=meter.v0.db
if [[ -f "$snapshot/db-changing" ]]; then
    [[ -f "$snapshot/db-ready" ]] || fail 'DB snapshot is incomplete.'
    if [[ "$mode" != fresh ]]; then
        [[ -f "$snapshot/$source_name" ]] || fail 'Previous DB generation is missing.'
        # Use a disposable copy: SQLite must not modify preserved sidecars.
        check=$(mktemp -d)
        trap 'rm -rf -- "$check"' EXIT
        chown meter:meter "$check"
        for suffix in '' -wal -shm; do
            if [[ -f "$snapshot/$source_name$suffix" ]]; then
                cp -p -- "$snapshot/$source_name$suffix" "$check/meter.db$suffix"
                chown meter:meter "$check/meter.db$suffix"
                chmod 0600 "$check/meter.db$suffix"
            fi
        done
        case "$mode" in legacy) expected=0 ;; v1) expected=1 ;; v2) expected=2 ;; *) fail "No DB generation to restore for mode $mode" ;; esac
        [[ $(sudo -u meter sqlite3 -readonly "$check/meter.db" 'PRAGMA user_version;') == "$expected" ]] || fail 'Snapshot schema version does not match previous binary generation.'
        [[ $(sudo -u meter sqlite3 -readonly "$check/meter.db" 'PRAGMA integrity_check;') == ok ]] || fail 'Snapshot integrity failed.'
    fi
fi
[[ -d /var/backups/factory-db ]] || fail 'MET-74 backup lock is unavailable.'
exec 9>>/var/backups/factory-db/.backup.lock
flock -n 9 || fail 'Backup or deployment is running; retry later.'
if [[ "$mode" == legacy && -f "$snapshot/legacy-preserved" && ! -f "$snapshot/db-restored" ]]; then
    check_preserved_v0 "$snapshot/meter.v0.db" "$legacy"
fi
if [[ $(systemctl show meter.service --property=LoadState --value) != not-found ]]; then
    systemctl stop meter.service
    systemctl disable meter.service
fi
if [[ -f "$snapshot/db-changing" && ! -f "$snapshot/db-restored" ]]; then
    recovery=$(mktemp -d "$snapshot/recovery-$(date -u +%Y%m%dT%H%M%S.%NZ).XXXXXX")
    # Remove the entire current generation before restoring any old sidecars.
    for suffix in -wal -shm ''; do
        if [[ -e "$db$suffix" ]]; then mv -- "$db$suffix" "$recovery/meter.db$suffix"; fi
    done
    if [[ "$mode" == legacy && -f "$snapshot/legacy-preserved" ]]; then
        [[ -f "$legacy" ]] || fail 'Preserved meter.v0.db is missing; use the verified snapshot for manual recovery.'
        for suffix in -wal -shm ''; do
            if [[ -f "$legacy$suffix" ]]; then
                mv -- "$legacy$suffix" "$db$suffix"
                chown meter:meter "$db$suffix"
                chmod 0600 "$db$suffix"
            fi
        done
    elif [[ "$mode" != fresh ]]; then
        # A failed partial swap has no complete v0 generation. Preserve its
        # fragments and recover the matching stopped generation from the snapshot.
        if [[ "$mode" == legacy ]]; then
            for suffix in -wal -shm ''; do
                if [[ -f "$legacy$suffix" ]]; then mv -- "$legacy$suffix" "$recovery/meter.v0.db$suffix"; fi
            done
        fi
        for suffix in -wal -shm ''; do
            if [[ -f "$snapshot/$source_name$suffix" ]]; then
                cp -p -- "$snapshot/$source_name$suffix" "$db$suffix"
                chown meter:meter "$db$suffix"
                chmod 0600 "$db$suffix"
            fi
        done
    fi
    touch "$snapshot/db-restored"
    printf 'Current DB+WAL/SHM retained at: %s\nPost-migration rows remain in recovery; they are NOT restored.\n' "$recovery"
fi
for name in binary unit; do
    path=/usr/local/bin/meter
    [[ "$name" != unit ]] || path=/etc/systemd/system/meter.service
    if [[ -f "$snapshot/$name.missing" ]]; then rm -f -- "$path"
    else cp -p -- "$snapshot/$name" "$path"; fi
done
systemctl daemon-reload
if [[ "$enabled" == enabled ]]; then systemctl enable meter.service; fi
if [[ "$active" == active ]]; then
    [[ -f /usr/local/bin/meter && -f /etc/systemd/system/meter.service ]] || fail 'Cannot restart: prior binary/unit missing.'
    [[ -f "$db" ]] || fail "Cannot restart: meter DB missing: $db"
    for path in "$db" "$db-wal" "$db-shm"; do
        if [[ -e "$path" ]]; then
            [[ ! -L "$path" && -f "$path" && $(stat -c %U:%G:%a "$path") == meter:meter:600 ]] || fail "Expected meter:meter 0600 file: $path"
        fi
    done
    systemctl start meter.service
    deadline=$((SECONDS + 45))
    while (( SECONDS < deadline )); do
        remaining=$((deadline - SECONDS))
        (( remaining > 2 )) && remaining=2
        if sudo -u meter curl -fs --max-time "$remaining" -o /dev/null http://127.0.0.1:11434/meter/health 2>/dev/null; then break; fi
        if (( SECONDS < deadline )); then sleep 1; fi
    done
    sudo -u meter curl -fsS --max-time 2 http://127.0.0.1:11434/meter/health
    systemctl is-active --quiet meter.service
fi
printf '\nMeter snapshot restored: %s\nPrior enabled: %s; active: %s (failed/unknown restored as stopped).\nOllama was not changed. Original migration snapshot remains available.\n' "$snapshot" "$enabled" "$active"
