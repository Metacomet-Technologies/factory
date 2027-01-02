#!/usr/bin/env bash
# Restore the Linux runner files from an install-linux-runner.sh snapshot. Like the
# installer, it never restarts a slot: restart each one while it is idle afterwards.
set -Eeuo pipefail
umask 0022
(( EUID == 0 )) || { echo 'ERROR: Run as root.' >&2; exit 1; }
(( $# == 1 )) || { echo 'Usage: rollback-linux-runner.sh SNAPSHOT' >&2; exit 1; }
snapshot=$1
lib=/usr/local/lib/factory-linux-runner
units=/etc/systemd/system
# artifact|installed path
files=(
    "factory-linux-runner-supervisor|$lib/factory-linux-runner-supervisor"
    "README|$lib/README"
    "factory-linux-runner@.service|$units/factory-linux-runner@.service"
    "factory-linux-runner-firewall.service|$units/factory-linux-runner-firewall.service"
    "factory-linux-runner.nft|/etc/factory-linux-runner.nft"
)
[[ -d $snapshot ]] || { echo "ERROR: snapshot not found: $snapshot" >&2; exit 1; }
for entry in "${files[@]}"; do
    IFS='|' read -r name _ <<< "$entry"
    [[ -f $snapshot/$name || -f $snapshot/$name.absent ]] || { echo "ERROR: $snapshot has no $name; not an install-linux-runner.sh snapshot." >&2; exit 1; }
done
trap 'printf "ERROR: rollback failed at line %s; files may be partly restored from %q\n" "$LINENO" "$snapshot" >&2' ERR
for entry in "${files[@]}"; do
    IFS='|' read -r name path <<< "$entry"
    if [[ -f $snapshot/$name.absent ]]; then
        rm -f "$path"
    else
        cp -a "$snapshot/$name" "$path"
    fi
done
systemctl daemon-reload
if [[ -f /etc/factory-linux-runner.nft ]] && systemctl is-active --quiet factory-linux-runner-firewall.service; then
    systemctl reload factory-linux-runner-firewall.service
    systemctl is-active --quiet factory-linux-runner-firewall.service
fi
echo "Restored Linux runner files from $snapshot. Restart each slot while it is idle: sudo systemctl restart factory-linux-runner@N"
