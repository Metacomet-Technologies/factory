#!/usr/bin/env bash
set -Eeuo pipefail
here=$(dirname "$(realpath "$0")")
[[ $EUID -eq 0 ]] || { echo 'Run as root.' >&2; exit 1; }
[[ $# == 1 && -d $1 && -f $1/groups && ( -f $1/rule || -f $1/absent ) ]] || { echo 'Expected complete snapshot.' >&2; exit 1; }
[[ $(hostname -s) == factory-gpu ]]
snapshot=$(realpath "$1")
trap 'printf "ERROR: rollback failed; retry bash %q %q\n" "$here/rollback-agent-sudo.sh" "$snapshot" >&2' ERR
if [[ -f $snapshot/rule ]]; then
    visudo -cf "$snapshot/rule"
    install -o root -g root -m 0440 "$snapshot/rule" /etc/sudoers.d/factory-agent-admin
else
    rm -f /etc/sudoers.d/factory-agent-admin
fi
# Restore supplementary groups, excluding agent's primary group.
primary=$(id -gn agent)
groups=()
read -ra saved_groups < "$snapshot/groups"
for group in "${saved_groups[@]}"; do
    [[ $group == "$primary" ]] || groups+=("$group")
done
usermod -G "$(IFS=,; echo "${groups[*]}")" agent
timeout 10 visudo -c
echo 'Previous sudo rule and supplementary groups restored; reconnect sessions.'
