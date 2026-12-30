#!/usr/bin/env bash
set -Eeuo pipefail
umask 0077
root=$(dirname "$(dirname "$(realpath "${BASH_SOURCE[0]}")")")
# --source-checkout only names the clean checkout the artifact's build identity must match (MET-239);
# units and helpers always come from this script's own tree, never from the caller (MET-375).
checkout=$root
if [[ ${1:-} == --source-checkout ]]; then
    checkout=${2:?Supply a clean source checkout after --source-checkout.}
    shift 2
fi
# --plan prints one machine-readable meter-plan line and exits before staging,
# service changes, backup locks or snapshots. --no-db-change is the automatic
# deploy mode: it rechecks that plan before its first change and refuses any
# DB-generation change. Migration is Devon's explicit manual operation.
check_only=0 plan=0 no_db_change=0
binary=${1:-}
case "$binary" in
    --check-only) check_only=1; binary=${2:-} ;;
    --plan) plan=1; binary=${2:-} ;;
    --no-db-change) no_db_change=1; binary=${2:-} ;;
esac
destination=/usr/local/bin/meter
installed_unit=/etc/systemd/system/meter.service
db=/srv/factory/meter/meter.db
legacy=/srv/factory/meter/meter.v0.db
drop_in=/etc/systemd/system/ollama.service.d/override.conf
backup=/usr/local/lib/factory-backup
snapshot=
rollback_hint() {
    if [[ -n "$snapshot" ]]; then
        printf 'Recover with: sudo bash %q %q\n' "$root/deploy/rollback-meter-v1.sh" "$snapshot" >&2
    else
        printf 'No deployment changes made; no rollback snapshot exists.\n' >&2
    fi
}
fail() { printf 'ERROR: %s\n' "$*" >&2; rollback_hint; exit 1; }
# MET-239: refuse an artifact not built from this clean checkout. No override;
# a mismatch means rebuild. Runs before the root check and any change.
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
wait_ready() {
    local url=$1 deadline=$((SECONDS + 45)) remaining
    while (( SECONDS < deadline )); do
        remaining=$((deadline - SECONDS))
        (( remaining > 2 )) && remaining=2
        if sudo -u meter curl -fs --max-time "$remaining" -o /dev/null "$url" 2>/dev/null; then break; fi
        if (( SECONDS < deadline )); then sleep 1; fi
    done
    sudo -u meter curl -fsS --max-time 2 "$url"
}
meter_sqlite() {
    sudo -u meter sqlite3 -readonly "$@"
}
counts() {
    meter_sqlite "$1" 'SELECT COUNT(*) FROM requests; SELECT COUNT(*) FROM gpu_samples;'
}
# v1+ telemetry tables that the in-place upgrade must leave unchanged.
telemetry_counts() {
    meter_sqlite "$1" 'SELECT COUNT(*) FROM requests; SELECT COUNT(*) FROM gpu_samples; SELECT COUNT(*) FROM drop_episodes;'
}
# Every table of a v2 database, name|count: the v2 -> v3 upgrade adds tables only,
# so raw tables and checkpoints stay equal and rollup tables can only grow.
v2_counts() {
    local table
    for table in requests gpu_samples drop_episodes rollup_state request_hourly request_daily request_latency_hourly request_latency_daily gpu_hourly; do
        printf '%s|%s\n' "$table" "$(meter_sqlite "$1" "SELECT COUNT(*) FROM $table;")"
    done
}
check_v2_counts() {
    local table count now
    while IFS='|' read -r table count; do
        now=$(meter_sqlite "$2" "SELECT COUNT(*) FROM $table;")
        case "$table" in
            requests|gpu_samples|drop_episodes|rollup_state) [[ $now == "$count" ]] || return 1 ;;
            *) (( now >= count )) || return 1 ;;
        esac
    done < "$1"
}
rollup_state() {
    meter_sqlite "$1" "SELECT job||'|'||last_id||'|'||COALESCE(verified_at_ms,'unverified') FROM rollup_state UNION ALL SELECT job||'|'||last_id||'|'||COALESCE(verified_at_ms,'unverified') FROM gpu_detail_rollup_state ORDER BY 1;"
}
checkpoint_meter_db() {
    local path=$1 result sidecar
    local files=("$path")
    [[ -f "$path" ]] || fail "Meter DB missing: $path"
    for sidecar in "$path-wal" "$path-shm"; do
        if [[ -e "$sidecar" ]]; then files+=("$sidecar"); fi
    done
    if command -v fuser >/dev/null; then
        if fuser "${files[@]}"; then fail 'Meter DB is still open; leave meter stopped and investigate.'; fi
    else
        printf 'fuser unavailable; relying on stopped service and SQLite checkpoint locks.\n' >&2
    fi
    result=$(sudo -u meter sqlite3 -batch -noheader -separator '|' -cmd '.timeout 5000' "$path" 'PRAGMA wal_checkpoint(TRUNCATE);') || fail 'Meter checkpoint failed; leave meter stopped and investigate.'
    printf 'Meter WAL checkpoint (busy|log|checkpointed): %s\n' "$result"
    [[ "$result" =~ ^0\|(-?[0-9]+)\|(-?[0-9]+)$ && ${BASH_REMATCH[1]} == "${BASH_REMATCH[2]}" ]] || fail 'Meter checkpoint incomplete; leave meter stopped and investigate.'
    [[ ! -s "$path-wal" ]] || fail 'Meter WAL remains non-empty after checkpoint.'
}
assert_meter_owner() {
    local path
    for path; do
        [[ ! -L "$path" && -f "$path" && $(stat -c %U:%G "$path") == meter:meter ]] || fail "Expected meter:meter regular file: $path"
    done
}
assert_meter_ready() {
    local path
    [[ -f "$1" ]] || fail "Meter DB missing: $1"
    for path in "$1" "$1-wal" "$1-shm"; do
        if [[ -e "$path" || -L "$path" ]]; then
            assert_meter_owner "$path"
            [[ $(stat -c %a "$path") == 600 ]] || fail "Expected mode 0600: $path"
        fi
    done
}
# Read-only DB-generation classification shared by --plan, --no-db-change and
# the install. No DB and no sidecars is fresh; a regular DB is legacy, v1, v2 or
# v3 by its committed user_version. Anything else is unknown and callers fail
# closed: an unreadable DB, a hot rollback journal, a symlinked or non-regular
# DB or sidecar, a symlinked or non-directory parent, or no coherent capture.
# Only a v3 rerun leaves the DB generation unchanged. SQLite creates WAL/SHM
# files even for -readonly opens, so the live files are never opened: the
# committed generation (main file plus any WAL, which may hold a newer
# user_version) is read from a private scratch copy removed before returning.
classify_meter_db() {
    local scratch suffix parent wal
    mode=unknown
    version=
    parent=$(dirname "$db")
    while [[ "$parent" != / ]]; do
        [[ ! -L "$parent" && ( ! -e "$parent" || -d "$parent" ) ]] || { classified_plan; return 0; }
        parent=$(dirname "$parent")
    done
    for suffix in '' -wal -shm -journal; do
        [[ ! -L "$db$suffix" && ( ! -e "$db$suffix" || -f "$db$suffix" ) ]] || { classified_plan; return 0; }
    done
    if [[ ! -e "$db" ]]; then
        if [[ ! -e "$db-wal" && ! -e "$db-shm" && ! -e "$db-journal" ]]; then mode=fresh; fi
    elif [[ ! -e "$db-journal" ]] && scratch=$(mktemp -d); then
        # A checkpoint between the two copies would pair a stale main file with
        # a consumed WAL, and a commit before the read would make the scratch
        # generation stale. Accept a read only when the live main file and WAL
        # are byte-identical to the scratch copy before it, after it and after
        # the mode is chosen (a WAL that grew is a newer commit); otherwise
        # retry, then fail closed. Comparisons narrow the window but cannot
        # close it; --no-db-change binds its final read to the backup lock.
        for _ in 1 2 3 4 5; do
            rm -f -- "$scratch/meter.db" "$scratch/meter.db-wal" "$scratch/meter.db-shm"
            wal=
            if [[ -e "$db-wal" ]]; then wal=$scratch/wal-copy; fi
            if cp -- "$db" "$scratch/meter.db" \
                && { [[ -z "$wal" ]] || { cp -- "$db-wal" "$wal" && cp -- "$wal" "$scratch/meter.db-wal"; }; } \
                && capture_current "$scratch" "$wal" \
                && version=$(sqlite3 -readonly "$scratch/meter.db" 'PRAGMA user_version;' 2>/dev/null) \
                && capture_current "$scratch" "$wal"; then
                case "$version" in 0) mode=legacy ;; 1) mode=v1 ;; 2) mode=v2 ;; 3) mode=v3 ;; esac
                if capture_current "$scratch" "$wal"; then break; fi
            fi
            mode=unknown
            version=
            sleep 0.2
        done
        rm -rf -- "$scratch"
    fi
    classified_plan
}
# Are the live main file and WAL still exactly the copies: main file in $1,
# untouched WAL copy at $2 (empty when none was copied, then no live WAL bytes)?
capture_current() {
    cmp -s -- "$db" "$1/meter.db" || return 1
    if [[ -n "$2" ]]; then cmp -s -- "$db-wal" "$2"; else [[ ! -s "$db-wal" ]]; fi
}
classified_plan() {
    [[ "$version" =~ ^[0-9]+$ ]] || version=
    db_changing=yes
    if [[ "$mode" == v3 ]]; then db_changing=no; fi
    printf -v meter_plan 'meter-plan mode=%s user_version=%s db_changing=%s' "$mode" "${version:-none}" "$db_changing"
}
# Source only the DB helpers for non-root shell regression tests.
[[ ${BASH_SOURCE[0]} == "$0" ]] || return 0
flags=$((check_only + plan + no_db_change))
[[ $# -eq $((1 + flags)) ]] || fail 'Supply exactly one prebuilt binary path, optionally after --check-only, --plan or --no-db-change.'
[[ -f "$binary" && -x "$binary" ]] || fail 'Supply an executable prebuilt meter binary.'
info=$(sudo -u agent "$binary" --build-info) || fail "meter --build-info failed; rebuild from $root."
verify_artifact meter "$info" "$checkout"
[[ $EUID -eq 0 ]] || fail 'Run as root: bash deploy/install-meter.sh [--check-only|--plan|--no-db-change] <prebuilt-binary>.'
trap 'printf "ERROR: meter install failed at line %s.\n" "$LINENO" >&2; rollback_hint' ERR
if (( plan )); then
    classify_meter_db
    printf '%s\n' "$meter_plan"
    exit 0
fi

# Read-only preflight: no accounts, DBs or deployment files are created here.
for command in systemctl curl sudo tailscale nvidia-smi useradd getent id install cp touch date mktemp realpath ss sqlite3 mv flock stat df awk sha256sum zstd python3 cmp chmod chown hostname env cat rm dirname bash sleep; do
    command -v "$command" >/dev/null || fail "Required command missing: $command"
done
binary=$(realpath "$binary")
[[ "$binary" != "$destination" ]] || fail 'Use a separate prebuilt binary, not the installed destination.'
# The caller's artifact never runs as root.
sudo -u agent "$binary" --version
for path in "$root/deploy/meter.service" "$root/deploy/set_ollama_host.py" "$drop_in" "$backup/factory-backup.sh" "$backup/restore-check.sh" /etc/factory-backup/nodes.conf; do
    [[ -f "$path" && -r "$path" ]] || fail "Required artifact missing: $path"
done
[[ $(hostname -s) == factory-gpu ]] || fail 'Meter must be deployed on factory-gpu.'
[[ -d /run/systemd/system ]] || fail 'systemd is not running.'
[[ ! -d /etc/systemd/system/meter.service.d ]] || fail 'Review meter unit drop-ins first.'
[[ -z $(systemctl show meter.service --property=DropInPaths --value) ]] || fail 'Review meter unit drop-ins first.'
enabled=$(systemctl is-enabled meter.service 2>/dev/null || true)
active=$(systemctl is-active meter.service 2>/dev/null || true)
case "$enabled" in enabled|disabled|static|indirect|not-found) ;; *) fail "Unsupported enable state: $enabled" ;; esac
case "$active" in active|inactive|failed|unknown) ;; *) fail "Transitional service state: $active" ;; esac
if [[ "$active" != active && -n $(ss -H -ltn 'sport = :11434') ]]; then fail 'Port 11434 is already in use.'; fi
systemctl is-active --quiet ollama.service
systemctl is-active --quiet tailscaled.service
if id meter >/dev/null 2>&1; then
    [[ $(id -u meter) -ne 0 ]] || fail 'meter must not be root.'
    getent group meter >/dev/null || fail 'meter group is missing.'
    sudo -u meter nvidia-smi -L
    sudo -u meter tailscale status --json >/dev/null
else
    ! getent group meter >/dev/null || fail 'meter group exists without its account.'
fi
# The automatic recheck comes before the path-safety checks so an unsafe DB
# path is reported as a machine-readable refusal; only read-only checks remain
# between it and the first change (staging).
classify_meter_db
if (( no_db_change )) && [[ "$db_changing" != no ]]; then
    printf '%s\n' "$meter_plan"
    fail "Refusing automatic meter install: mode $mode changes the DB generation; migration is Devon's explicit manual operation."
fi
for path in "$destination" /usr/local/bin/meter.new "$installed_unit" "$db" "$db-wal" "$db-shm" "$legacy" "$legacy-wal" "$legacy-shm" "$drop_in" /var/backups/factory-db/.backup.lock; do
    [[ ! -L "$path" && ( ! -e "$path" || -f "$path" ) ]] || fail "Unsafe file: $path"
    parent=$(dirname "$path")
    while [[ "$parent" != / ]]; do
        [[ ! -L "$parent" && ( ! -e "$parent" || -d "$parent" ) ]] || fail "Unsafe directory: $parent"
        parent=$(dirname "$parent")
    done
done
[[ ! -L /var/backups/meter && ( ! -e /var/backups/meter || -d /var/backups/meter ) ]] || fail 'Unsafe meter snapshot directory.'
if [[ "$mode" == unknown ]]; then
    [[ -e "$db" || -L "$db" ]] || fail 'Orphan meter sidecars; recover first.'
    fail "Unsupported meter user_version: ${version:-unreadable}"
fi
# Every DB-generation writer (this installer and rollback-meter-v1.sh) holds
# the backup lock, and meter serve never writes user_version. The automatic
# path therefore takes the lock on the existing lock file (no write) and
# classifies again under it, so the generation it accepts cannot change
# before staging, the snapshot or the post-stop recheck. The lock, not the
# file comparisons, is the exclusion: no comparison can see a writer that
# bypasses it (a manual sqlite3 or meter migrate outside these scripts). The
# post-stop recheck is the last check; it fails such a change before the
# backup, migration or binary swap, leaving a binaries-only v3 snapshot.
lock=/var/backups/factory-db/.backup.lock
locked=0
if (( no_db_change )); then
    [[ -f "$lock" && ! -L "$lock" ]] || fail 'Install MET-74 backups first.'
    exec 9>>"$lock"
    flock -n 9 || fail 'Backup or deployment is running; retry later.'
    locked=1
    classify_meter_db
    if [[ "$db_changing" != no ]]; then
        printf '%s\n' "$meter_plan"
        fail "Refusing automatic meter install: mode $mode under the backup lock changes the DB generation; migration is Devon's explicit manual operation."
    fi
fi
# Temporary executable staging lets meter run preflight without traversing the
# agent's private checkout. No installed binary or service is changed here.
stage=$(mktemp -d /usr/local/bin/.meter-stage.XXXXXX)
migration_dir=
verification_dir=
trap 'rm -rf -- "$stage"; if [[ -n "$migration_dir" ]]; then rm -rf -- "$migration_dir"; fi; if [[ -n "$verification_dir" ]]; then rm -rf -- "$verification_dir"; fi' EXIT
chmod 0755 "$stage"
install -m 0755 "$binary" "$stage/meter"
case "$mode" in
    legacy) sudo -u meter "$stage/meter" migrate --legacy "$db" --check-only ;;
    # v1 and v2 upgrade in place to v3 (MET-205 rollups, extended GPU
    # telemetry); v3 is a rerun.
    v1|v2|v3) sudo -u meter "$stage/meter" migrate --check-only --db "$db" ;;
esac
if [[ "$mode" == legacy ]]; then
    [[ -f "$destination" && -f "$installed_unit" ]] || fail 'Legacy conversion requires a previous binary and unit.'
    for suffix in '' -wal -shm; do [[ ! -e "$legacy$suffix" ]] || fail "Preserved v0 collision: $legacy$suffix"; done
fi
[[ -d /var/backups/factory-db ]] || fail 'Install MET-74 backups first.'
bytes=$(stat -c %s "$binary")
for path in "$destination" "$db" "$db-wal" "$db-shm"; do
    if [[ -f "$path" ]]; then bytes=$((bytes + $(stat -c %s "$path"))); fi
done
required=$((3 * bytes + 16777216))
for path in /srv/factory /var/backups /usr/local/bin; do
    available=$(df -Pk "$path" | awk 'NR==2 {print $4}')
    (( available * 1024 >= required )) || fail "Insufficient disk space at $path: need $required bytes."
done
if (( check_only )); then
    printf 'Check only: mode=%s user_version=%s; no service, DB or deployment file changed.\n' "$mode" "${version:-none}"
    if [[ "$mode" == v1 || "$mode" == v2 || "$mode" == v3 ]]; then
        printf 'Telemetry rows (requests, gpu_samples, drop_episodes):\n%s\n' "$(telemetry_counts "$db")"
    fi
    trap - ERR
    exit 0
fi

# --snapshot and restore-check local do not acquire the lock again. FD 9 stays
# open in this parent through verification; never invoke the locking backup job.
if (( ! locked )); then
    exec 9>>"$lock"
    flock -n 9 || fail 'Backup or deployment is running; retry later.'
fi
install -d -m 0700 /var/backups/meter
snapshot=$(mktemp -d "/var/backups/meter/$(date -u +%Y%m%dT%H%M%S.%NZ).XXXXXX")
printf '%s\n' "$enabled" > "$snapshot/enabled"
printf '%s\n' "$active" > "$snapshot/active"
printf '%s\n' "$mode" > "$snapshot/mode"
printf '%s\n' "${version:-none}" > "$snapshot/version"
for entry in binary unit; do
    path=$destination
    [[ "$entry" != unit ]] || path=$installed_unit
    if [[ -f "$path" ]]; then cp -p -- "$path" "$snapshot/$entry"; else touch "$snapshot/$entry.missing"; fi
done
cp -p -- "$drop_in" "$snapshot/ollama-drop-in"
touch "$snapshot/complete"
printf 'Rollback snapshot: %s\n' "$snapshot"
if [[ $(systemctl show meter.service --property=LoadState --value) != not-found ]]; then
    systemctl stop meter.service
    [[ $(systemctl show meter.service --property=MainPID --value) == 0 ]] || fail 'Meter PID remains after stop.'
fi
if [[ "$mode" == fresh ]]; then
    [[ ! -e "$db" && ! -e "$db-wal" && ! -e "$db-shm" ]] || fail 'DB appeared since preflight; review before retrying.'
fi
if [[ "$mode" != fresh ]]; then
    checkpoint_meter_db "$db"
    [[ $(meter_sqlite "$db" 'PRAGMA user_version;') == "$version" ]] || fail 'DB version changed since preflight.'
    STAMP=$(date -u +%Y%m%dT%H%M%S.%NZ)
    archive=/var/backups/factory-db/factory-gpu/meter/$STAMP.db.zst
    [[ ! -e "$archive" && ! -e "$archive.sha256" ]] || fail 'Backup stamp collision.'
    # Force installed configuration, not inherited developer overrides.
    env -u LOCAL_ROOT -u METER_DB -u BACKUP_TRANSPORT BACKUP_CONFIG=/etc/factory-backup/nodes.conf BACKUP_HOST=factory-gpu STAMP="$STAMP" bash "$backup/factory-backup.sh" --snapshot meter "$db"
    assert_meter_owner "$db"*
    [[ -f "$archive" && -f "$archive.sha256" ]] || fail 'Exact fresh MET-74 archive is missing.'
    (cd "$(dirname "$archive")" && sha256sum --strict -c "$STAMP.db.zst.sha256")
    verification_dir=$(mktemp -d /srv/factory/meter/.verify.XXXXXX)
    chown meter:meter "$verification_dir"
    zstd -q -d "$archive" -o "$verification_dir/meter.db"
    chown meter:meter "$verification_dir/meter.db"
    [[ $(meter_sqlite "$verification_dir/meter.db" 'PRAGMA integrity_check;') == ok ]] || fail 'Fresh archive integrity failed.'
    counts "$db" > "$snapshot/counts"
    [[ $(counts "$verification_dir/meter.db") == "$(cat "$snapshot/counts")" ]] || fail 'Fresh archive row counts differ.'
    env -u LOCAL_ROOT -u METER_DB BACKUP_CONFIG=/etc/factory-backup/nodes.conf BACKUP_HOST=factory-gpu bash "$backup/restore-check.sh" local
    # Capture the stopped generation after all WAL-aware inspections. Conversion
    # below is immutable and leaves these exact bytes and file set untouched.
    source_name=meter.db
    [[ "$mode" != legacy ]] || source_name=meter.v0.db
    for suffix in '' -wal -shm; do
        if [[ -f "$db$suffix" ]]; then cp -p -- "$db$suffix" "$snapshot/$source_name$suffix"; fi
    done
fi
touch "$snapshot/db-ready"
if ! id meter >/dev/null 2>&1; then
    useradd --system --user-group --no-create-home --home-dir /nonexistent --shell /usr/sbin/nologin meter
fi
install -d -o meter -g meter -m 0750 /srv/factory/meter
started=$(date +%s%3N)
if [[ "$mode" == fresh || "$mode" == legacy ]]; then
    migration_dir=$(mktemp -d /srv/factory/meter/.migrate.XXXXXX)
    chown meter:meter "$migration_dir"
    if [[ "$mode" == legacy ]]; then
        sudo -u meter "$stage/meter" migrate --legacy "$db" --db "$migration_dir/meter.db"
        [[ $(counts "$migration_dir/meter.db") == "$(cat "$snapshot/counts")" ]] || fail 'Migration row counts differ.'
    else
        sudo -u meter "$stage/meter" migrate --db "$migration_dir/meter.db"
    fi
fi
# A v3 rerun changes no schema; the runtime job resumes any rollup work.
[[ "$mode" == v3 ]] || touch "$snapshot/db-changing"
if [[ "$mode" == v1 || "$mode" == v2 ]]; then
    # In place on the stopped, backed-up file: add the missing tables, then
    # the batched backfill and raw comparisons. The file is never replaced.
    # meter migrate also checks every existing table's count inside the
    # migration transaction and prints before/after counts.
    telemetry_counts "$db" > "$snapshot/telemetry-counts"
    if [[ "$mode" == v2 ]]; then v2_counts "$db" > "$snapshot/v2-counts"; fi
    sudo -u meter "$stage/meter" migrate --db "$db" | tee "$snapshot/upgrade.json"
    [[ $(telemetry_counts "$db") == "$(cat "$snapshot/telemetry-counts")" ]] || fail 'Upgrade changed telemetry row counts.'
    if [[ "$mode" == v2 ]]; then
        check_v2_counts "$snapshot/v2-counts" "$db" || fail 'Upgrade changed existing v2 table row counts.'
        printf 'v2 table rows before upgrade (table|count):\n%s\n' "$(cat "$snapshot/v2-counts")"
    fi
fi
printf 'Migration elapsed ms: %s (mode: %s)\n' "$(( $(date +%s%3N) - started ))" "$mode"
if [[ "$mode" == legacy ]]; then
    for suffix in -wal -shm ''; do
        [[ ! -e "$legacy$suffix" ]] || fail "Preserved v0 collision: $legacy$suffix"
        if [[ -e "$db$suffix" ]]; then mv -- "$db$suffix" "$legacy$suffix"; fi
    done
    touch "$snapshot/legacy-preserved"
fi
if [[ "$mode" == fresh || "$mode" == legacy ]]; then
    [[ ! -e "$db" && ! -e "$db-wal" && ! -e "$db-shm" ]] || fail 'DB appeared before swap.'
    for suffix in -wal -shm ''; do
        if [[ -e "$migration_dir/meter.db$suffix" ]]; then mv -- "$migration_dir/meter.db$suffix" "$db$suffix"; fi
    done
fi
[[ $(meter_sqlite "$db" 'PRAGMA user_version;') == 3 ]] || fail 'Expected meter schema v3.'
[[ $(meter_sqlite "$db" 'PRAGMA integrity_check;') == ok ]] || fail 'Meter DB integrity failed.'
if [[ "$mode" == legacy ]]; then
    [[ $(counts "$db") == "$(cat "$snapshot/counts")" ]] || fail 'Migration row counts differ.'
fi
for path in "$db" "$db-wal" "$db-shm"; do
    if [[ -e "$path" ]]; then assert_meter_owner "$path"; chmod 0600 "$path"; fi
done
install -m 0755 "$stage/meter" /usr/local/bin/meter.new
mv -f -- /usr/local/bin/meter.new "$destination"
install -m 0644 "$root/deploy/meter.service" "$installed_unit"
python3 "$root/deploy/set_ollama_host.py" "$drop_in" 127.0.0.1:11435
systemctl daemon-reload
if cmp -s "$drop_in" "$snapshot/ollama-drop-in"; then
    printf 'Ollama unchanged, not restarted\n'
else
    systemctl restart ollama.service
    wait_ready http://127.0.0.1:11435/api/version
fi
systemctl enable meter.service
assert_meter_ready "$db"
systemctl start meter.service
wait_ready http://127.0.0.1:11434/meter/health
wait_ready http://127.0.0.1:11434/api/version
sudo -u meter nvidia-smi -L
tailscale_status=$(sudo -u meter tailscale status --json)
[[ -n "$tailscale_status" ]] || fail 'Tailscale returned empty status for meter.'
printf '%s\n' "${tailscale_status:0:1}"
sudo -u meter curl -fsS --max-time 10 http://127.0.0.1:11434/meter/gpu | python3 -c '
import json, sys
data = json.load(sys.stdin)
fields = ("memory_used_mib", "memory_total_mib", "utilization_percent", "temperature_c", "power_w")
if not data.get("gpus") or any(gpu.get(field) is None for gpu in data["gpus"] for field in fields):
    sys.exit("ERROR: /meter/gpu contains missing or null GPU fields")
print(json.dumps(data, indent=2))
'
systemctl is-active --quiet meter.service
printf 'Rollup state (job|last_id|verified_at_ms):\n%s\n' "$(rollup_state "$db")"
if [[ "$mode" == v1 || "$mode" == v2 || "$mode" == v3 ]]; then
    [[ $(meter_sqlite "$db" 'SELECT COUNT(*) FROM rollup_state WHERE verified_at_ms IS NOT NULL;') == 2 ]] || fail 'Meter rollups are not verified.'
    [[ $(meter_sqlite "$db" 'SELECT COUNT(*) FROM gpu_detail_rollup_state WHERE verified_at_ms IS NOT NULL;') == 2 ]] || fail 'Extended GPU rollups are not verified.'
fi
# Extended GPU readings persist: the running service has stored at least one.
deadline=$((SECONDS + 45))
until [[ $(meter_sqlite "$db" 'SELECT COUNT(*) FROM gpu_details;') -gt 0 ]]; do
    (( SECONDS < deadline )) || fail 'Meter stored no extended GPU reading within 45 seconds.'
    sleep 1
done
sudo -u meter curl -fsS --max-time 10 'http://127.0.0.1:11434/meter/gpu/details/history?range=1h' | python3 -c '
import json, sys
rows = json.load(sys.stdin)
if not rows or any(row.get("pstate") is None and row.get("power_limit_w") is None for row in rows):
    sys.exit("ERROR: /meter/gpu/details/history returned no stored extended readings")
print(f"Stored extended GPU readings in the last hour: {len(rows)}")
'
printf '\nMeter v3 installed; service-user NVIDIA/Tailscale, live GPU and stored extended GPU checks passed.\n'
