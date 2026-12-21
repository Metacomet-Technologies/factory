#!/usr/bin/env bash
# Devon runs once on factory-gpu. Never grants access on factory-console.
set -Eeuo pipefail
umask 0077
here=$(dirname "$(realpath "$0")")
snapshot=
fail() { printf 'ERROR: %s\n' "$*" >&2; exit 1; }
[[ $EUID -eq 0 ]] || fail 'Run as root on factory-gpu.'
[[ $# -eq 0 && $(hostname -s) == factory-gpu ]] || fail 'No arguments; factory-gpu only.'
getent passwd agent >/dev/null
getent group adm >/dev/null
getent group systemd-journal >/dev/null
visudo -c
[[ ! -L /etc/sudoers.d/factory-agent-admin ]] || fail 'Refusing symlink sudo rule.'
trap 'printf "ERROR: agent sudo install failed. Rollback: bash %q %q\n" "$here/rollback-agent-sudo.sh" "${snapshot:-NO_SNAPSHOT}" >&2' ERR
install -d -o root -g root -m 0700 /var/backups/factory-agent-sudo
snapshot=$(mktemp -d "/var/backups/factory-agent-sudo/$(date -u +%Y%m%dT%H%M%S).XXXXXX")
if [[ -f /etc/sudoers.d/factory-agent-admin ]]; then
    cp -p /etc/sudoers.d/factory-agent-admin "$snapshot/rule"
else
    touch "$snapshot/absent"
fi
id -nG agent > "$snapshot/groups"
printf 'Rollback snapshot: %s\n' "$snapshot"
printf '%s\n' 'agent ALL=(ALL) NOPASSWD: ALL' > "$snapshot/candidate"
visudo -cf "$snapshot/candidate"
install -o root -g root -m 0440 "$snapshot/candidate" /etc/sudoers.d/factory-agent-admin
if ! visudo -c; then
    bash "$here/rollback-agent-sudo.sh" "$snapshot"
    fail 'Global sudo validation failed; restored previous rule and groups.'
fi
if ! usermod -aG adm,systemd-journal agent; then
    bash "$here/rollback-agent-sudo.sh" "$snapshot"
    fail 'Group update failed; restored previous rule and groups.'
fi
timeout 10 runuser -u agent -- sudo -n true
groups=$(id -nG agent)
[[ " $groups " == *' adm '* && " $groups " == *' systemd-journal '* ]]
printf 'Agent admin enabled on factory-gpu. New group membership needs a new login. Rollback: bash %q %q\n' "$here/rollback-agent-sudo.sh" "$snapshot"
