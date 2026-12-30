#!/usr/bin/env bash
# Stop the factory-mac devices agent and restore the binary, LaunchDaemon plist and
# newsyslog rule recorded in an install snapshot (removed if that install added them).
# The daemon is loaded again only when the snapshot recorded it loaded. The token file
# stays unless --remove-token is given; the sample queue and log stay.
# Usage: sudo bash rollback-devices-agent-mac.sh SNAPSHOT [--remove-token]
set -Eeuo pipefail
umask 0077
fail() { printf 'ERROR: %s\n' "$*" >&2; exit 1; }
usage='Usage: rollback-devices-agent-mac.sh SNAPSHOT [--remove-token]'
root=
if (( EUID != 0 )); then
    [[ -n ${DEVICES_AGENT_TEST_ROOT:-} && -d $DEVICES_AGENT_TEST_ROOT && $DEVICES_AGENT_TEST_ROOT == /* && $DEVICES_AGENT_TEST_ROOT != / ]] \
        || fail "Run as root. $usage"
    root=$DEVICES_AGENT_TEST_ROOT
else
    unset DEVICES_AGENT_TEST_ROOT
    export PATH=/usr/sbin:/usr/bin:/sbin:/bin
fi
snapshot=
remove_token=false
while (( $# )); do
    case $1 in
        --remove-token) remove_token=true; shift ;;
        -*) fail "$usage" ;;
        *) [[ -z $snapshot ]] || fail "$usage"; snapshot=$1; shift ;;
    esac
done
[[ -n $snapshot && -d $snapshot ]] || fail "Snapshot not found. $usage"
for name in factory-devices-agent com.metacomet.factory-devices-agent.plist factory-devices-agent.conf; do
    [[ -f $snapshot/$name || -f $snapshot/$name.absent ]] || fail "Snapshot $snapshot has no record of $name; nothing changed."
done
trap 'printf "ERROR: rollback failed at line %s; rerun it with the same snapshot.\n" "$LINENO" >&2' ERR
[[ $(uname -s) == Darwin ]] || fail 'This rollback is for macOS (factory-mac); nothing changed.'
label=com.metacomet.factory-devices-agent
plist=$root/Library/LaunchDaemons/$label.plist

launchctl bootout "system/$label" 2>/dev/null || true
echo "Stopped $label."
restore() {
    local name=$1 destination=$2
    if [[ -f $snapshot/$name.absent ]]; then
        rm -f "$destination"
    else
        cp -p "$snapshot/$name" "$destination"
    fi
}
restore factory-devices-agent "$root/usr/local/bin/factory-devices-agent"
restore "$label.plist" "$plist"
restore factory-devices-agent.conf "$root/etc/newsyslog.d/factory-devices-agent.conf"
echo "Restored the binary, plist and log rotation from $snapshot"

if $remove_token; then
    rm -f "$root/usr/local/etc/factory-devices-agent/token"
    rmdir "$root/usr/local/etc/factory-devices-agent" 2>/dev/null || true
    echo 'Removed the token file.'
else
    echo 'Kept /usr/local/etc/factory-devices-agent/token (pass --remove-token to delete it).'
fi
if [[ -f $snapshot/loaded && -f $plist ]]; then
    launchctl bootstrap system "$plist"
    for _ in $(seq 1 30); do
        if launchctl print "system/$label" 2>/dev/null | grep -q 'state = running'; then
            echo "Restarted the previous $label."
            exit 0
        fi
        sleep 1
    done
    fail "The restored $label is not running; see /Library/Logs/factory-devices-agent.log."
fi
echo "$label stays unloaded (it was not loaded before the install)."
