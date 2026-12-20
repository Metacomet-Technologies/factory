#!/usr/bin/env bash
set -Eeuo pipefail
umask 0077
here=$(dirname "$(realpath "$0")")
fail() { printf 'ERROR: %s\n' "$*" >&2; exit 1; }
[[ $EUID -eq 0 ]] || fail "Run as root: sudo bash $here/install-backup.sh [--check-only|--prepare-only]"
mode=install
case "$*" in
    '') ;;
    --check-only) mode=check ;;
    --prepare-only) mode=prepare ;;
    *) fail 'Expected --check-only, --prepare-only or no arguments.' ;;
esac
timer_was_active=0 units_installed=0
on_error() {
    printf 'ERROR: backup installation failed at line %s. Fix the error and rerun; no automatic rollback.\n' "$1" >&2
    # Never leave the daily backup off because the install failed part way.
    if (( units_installed )) && [[ $mode == install ]]; then
        systemctl enable --now factory-backup.timer >&2 && printf 'factory-backup.timer is enabled and started with the installed units.\n' >&2
    elif (( timer_was_active )); then
        systemctl start factory-backup.timer >&2 && printf 'factory-backup.timer restarted with its previous units.\n' >&2
    fi
}
trap 'on_error $LINENO' ERR
# Ignore development overrides during installation; r2.conf still applies.
unset BACKUP_CONFIG BACKUP_HOST BACKUP_HOME LOCAL_ROOT STATUS_FILE PUBLISHED_STATUS REPLICA_ROOT PEER_REPLICA_ROOT METER_DB REQUESTS_DB PRICING_DB UPS_CONTROL_DB ATUIN_DB RELAY_PULL_DB RELAY_PULL_MEDIA BACKUP_TRANSPORT \
    R2_ENABLED R2_ENDPOINT R2_BUCKET R2_PYTHON R2_RECIPIENT_FILE PEER_PUSH_ENABLED
# shellcheck source=deploy/backup/nodes.conf
source "$here/nodes.conf"
# shellcheck source=deploy/backup/account.sh
source "$here/account.sh"
peer=0 r2=0
[[ $PEER_PUSH_ENABLED != 1 ]] || peer=1
[[ $R2_ENABLED != 1 ]] || r2=1

# Read-only preflight. Every problem is listed with its fix before anything changes.
problems=()
artifacts=(account.sh nodes.conf backup-state.py offsite.py factory-backup.sh restore-check.sh factory-backup.service factory-backup.timer rollback-backup-config.sh)
if (( r2 )); then artifacts+=(install-offsite-runtime.sh offsite-requirements.txt); fi
for file in "${artifacts[@]}"; do
    [[ -f "$here/$file" && -r "$here/$file" ]] || fail "Missing artifact: $here/$file"
done
packages='sqlite3 zstd rsync python3 python3-venv'
commands=(sqlite3 zstd sha256sum python3 flock runuser systemctl useradd usermod getent id install \
    realpath sed stat chmod chown ln dirname hostname bash date mktemp mv rm rmdir find sort tail chgrp cp mkdir touch)
if (( ${#MEDIA_DIRS[@]} )); then commands+=(rsync); fi
if (( r2 )); then commands+=(timeout cmp); fi
if (( peer )); then commands+=(rsync ssh tailscale); packages+=' openssh-client'; fi
for command in "${commands[@]}"; do
    command -v "$command" >/dev/null || problems+=("Missing command $command; fix: sudo apt-get install -y $packages")
done
python3 -c 'import sys; assert sys.version_info >= (3, 11)' 2>/dev/null || problems+=('Python 3.11+ is required as python3.')
[[ -d /run/systemd/system ]] || problems+=('systemd is not running.')
if (( peer )); then
    systemctl is-active --quiet tailscaled.service ||
        problems+=('tailscaled.service is not active (PEER_PUSH_ENABLED=1); fix: sudo systemctl enable --now tailscaled.service, or set PEER_PUSH_ENABLED=0 in /etc/factory-backup/r2.conf')
fi
for entry in "${DBS[@]}"; do
    if [[ ${entry%%:*} == atuin && ! -e ${entry#*:} && ! -L ${entry#*:} ]]; then
        printf 'Skipping atuin: database not created yet: %s\n' "${entry#*:}"
        continue
    fi
    [[ -f ${entry#*:} ]] || problems+=("Database missing: ${entry#*:}; deploy its service first.")
done
failed_units=()
for unit in factory-backup.service factory-backup.timer; do
    [[ -z $(systemctl show "$unit" --property=DropInPaths --value) ]] || problems+=("Review existing $unit drop-ins first (systemctl cat $unit).")
    enabled=$(systemctl is-enabled "$unit" 2>/dev/null || true)
    case "$enabled" in
        enabled|disabled|static|indirect|linked|not-found|'') ;;
        masked) problems+=("$unit is masked; fix: sudo systemctl unmask $unit") ;;
        *) problems+=("Unsupported $unit state: $enabled") ;;
    esac
    active=$(systemctl is-active "$unit" 2>/dev/null || true)
    case "$active" in
        active|inactive|unknown) ;;
        failed) failed_units+=("$unit") ;;
        *) problems+=("$unit is $active; wait for the running backup to finish (journalctl -fu $unit), then rerun.") ;;
    esac
done
if systemctl is-active --quiet factory-backup.timer; then timer_was_active=1; fi
paths=(/usr/local/lib/factory-backup /etc/factory-backup "$BACKUP_HOME" "$LOCAL_ROOT" "$LOCAL_ROOT/$BACKUP_HOST" \
    /etc/systemd/system/factory-backup.service /etc/systemd/system/factory-backup.timer \
    /etc/factory-backup/nodes.conf /usr/local/lib/factory-backup/backup-state.py \
    /usr/local/lib/factory-backup/offsite.py \
    /usr/local/lib/factory-backup/factory-backup.sh /usr/local/lib/factory-backup/restore-check.sh)
if (( peer )); then paths+=("$REPLICA_ROOT" "$REPLICA_ROOT/.ssh"); fi
for path in "${paths[@]}"; do
    parent=$path
    while [[ "$parent" != / ]]; do
        [[ ! -L "$parent" ]] || fail "Refusing symlink destination: $parent"
        parent=$(dirname "$parent")
    done
done
published_directory=
if [[ -n "$PUBLISHED_STATUS" ]]; then
    if getent group factory-api >/dev/null; then
        published_directory=$(dirname "$PUBLISHED_STATUS")
        parent=$PUBLISHED_STATUS
        while [[ "$parent" != / ]]; do
            [[ ! -L "$parent" ]] || fail "Refusing symlink destination: $parent"
            parent=$(dirname "$parent")
        done
        [[ ! -e "$published_directory" || -d "$published_directory" ]] || fail "Not a directory: $published_directory"
    else
        echo 'Skipping published backup status: factory-api group is missing.'
    fi
fi
preflight_backup_account
install_runtime=0
credential=
if (( r2 )); then
    if [[ $R2_PYTHON == /opt/factory-backup-r2/bin/python ]]; then
        if ! bash "$here/install-offsite-runtime.sh" --check >/dev/null 2>&1; then
            if [[ $mode == check ]]; then
                problems+=("runtime: /opt/factory-backup-r2 is missing or does not match offsite-requirements.txt (boto3==1.43.118, pyrage==1.4.0); fix: sudo bash $here/install-offsite-runtime.sh")
            else
                install_runtime=1
            fi
        fi
    elif [[ ! -x $R2_PYTHON ]]; then
        problems+=("runtime: R2_PYTHON=$R2_PYTHON is not executable; fix: correct or remove R2_PYTHON in /etc/factory-backup/r2.conf")
    fi
    # LoadCredential=factory-r2 takes the first match in systemd's credstore search path.
    for directory in /etc/credstore /run/credstore /usr/local/lib/credstore /usr/lib/credstore; do
        if [[ -e $directory/factory-r2 || -L $directory/factory-r2 ]]; then credential=$directory/factory-r2; break; fi
    done
    if ! output=$(python3 -I "$here/offsite.py" --endpoint "$R2_ENDPOINT" --bucket "$R2_BUCKET" preflight \
        --credential "${credential:-/etc/credstore/factory-r2}" --recipient "$R2_RECIPIENT_FILE" --helpers "$here"); then
        mapfile -t found <<< "${output:-offsite.py preflight did not run; check python3 and $here/offsite.py}"
        problems+=("${found[@]}")
    fi
fi
if (( ${#problems[@]} )); then
    printf 'Preflight found %s problem(s); nothing was changed:\n' "${#problems[@]}" >&2
    printf '  - %s\n' "${problems[@]}" >&2
    exit 1
fi
summary="host=$BACKUP_HOST R2=$( (( r2 )) && echo "on ($R2_BUCKET at $R2_ENDPOINT, credential $credential, recipient $R2_RECIPIENT_FILE)" || echo off) peer=$( (( peer )) && echo "on ($PEER)" || echo off)"
if [[ $mode == check ]]; then
    printf 'Preflight passed; nothing was changed. %s\n' "$summary"
    if (( ${#failed_units[@]} )); then printf 'The installer will reset-failed: %s\n' "${failed_units[*]}"; fi
    printf 'Next: sudo bash %s/install-backup.sh\n' "$here"
    exit 0
fi

# Configuration-only rollback: accounts, archive trees, trust files, credentials
# and live DBs are deliberately outside this snapshot and are never deleted.
PUBLISHED_STATUS=${published_directory:+$PUBLISHED_STATUS} bash "$here/rollback-backup-config.sh" --snapshot
for unit in "${failed_units[@]}"; do
    systemctl reset-failed "$unit"
done
if (( install_runtime )); then
    bash "$here/install-offsite-runtime.sh"
    bash "$here/install-offsite-runtime.sh" --check
fi
# Stop, never disable: a failure from here on restores the timer (on_error).
if [[ $(systemctl show factory-backup.timer --property=LoadState --value) != not-found ]]; then
    systemctl stop factory-backup.timer
fi
if [[ $(systemctl show factory-backup.service --property=LoadState --value) != not-found ]]; then
    systemctl stop factory-backup.service
fi
prepare_backup_account
if [[ -n "$published_directory" ]]; then
    install -d -o root -g factory-api -m 0750 "$published_directory"
    PUBLISHED_STATUS=$PUBLISHED_STATUS python3 "$here/backup-state.py" publish "$STATUS_FILE"
fi
install -d -o root -g root -m 0755 /usr/local/lib/factory-backup /etc/factory-backup
for file in factory-backup.sh restore-check.sh; do
    install -o root -g root -m 0755 "$here/$file" "/usr/local/lib/factory-backup/$file"
done
for file in backup-state.py offsite.py; do
    install -o root -g root -m 0644 "$here/$file" "/usr/local/lib/factory-backup/$file"
done
# Keep a single root-owned configuration; the installed scripts source its link.
install -o root -g root -m 0644 "$here/nodes.conf" /etc/factory-backup/nodes.conf
ln -sfn /etc/factory-backup/nodes.conf /usr/local/lib/factory-backup/nodes.conf
if (( peer )); then
    sed 's/^After=network-online.target$/& tailscaled.service/' "$here/factory-backup.service" > /etc/systemd/system/factory-backup.service
else
    cp "$here/factory-backup.service" /etc/systemd/system/factory-backup.service
fi
sed "s/03:15:00/$BACKUP_TIME/" "$here/factory-backup.timer" > /etc/systemd/system/factory-backup.timer
chmod 0644 /etc/systemd/system/factory-backup.service /etc/systemd/system/factory-backup.timer
systemctl daemon-reload
units_installed=1
runuser -u "$BACKUP_USER" -- /usr/local/lib/factory-backup/factory-backup.sh --check-access
if [[ $mode == prepare ]]; then
    if (( timer_was_active )); then systemctl start factory-backup.timer; fi
    printf 'Prepared factory-backup, installed config/units and verified filesystem access; no backup ran. %s\n' "$summary"
    printf 'factory-backup.timer is %s, as before. Next: sudo bash %s/install-backup.sh\n' "$( (( timer_was_active )) && echo started || echo stopped)" "$here"
    exit 0
fi
if (( peer )); then
    # accept-new records first-use host keys over the trusted tailnet; changed keys
    # still fail. The peer account and artifacts must already exist.
    runuser -u "$BACKUP_USER" -- ssh "${SSH_OPTIONS[@]}" \
        "$BACKUP_USER@$PEER" test -x /usr/local/lib/factory-backup/factory-backup.sh
fi
systemctl start factory-backup.service
/usr/local/lib/factory-backup/restore-check.sh local
systemctl enable --now factory-backup.timer
systemctl is-active --quiet factory-backup.timer
systemctl list-timers factory-backup.timer --no-pager
printf 'Immediate backup and local restore-check passed; factory-backup.timer is enabled and started. %s\n' "$summary"
