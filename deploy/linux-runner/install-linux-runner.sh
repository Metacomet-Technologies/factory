#!/usr/bin/env bash
# Install factory-gpu's Linux runner files: the slot supervisor, its README, the
# factory-linux-runner@.service template, the egress firewall unit and its nft ruleset.
# Enabling slots and the GitHub App credential stay Devon's bootstrap. Running slots keep
# their old supervisor until each is restarted while idle (docs/linux-runner.md#deploy);
# this script never restarts a slot, so it never cancels a job.
#   install-linux-runner.sh              install, then reload units and the firewall
#   install-linux-runner.sh --preflight  verify that the installed files match this tree
set -Eeuo pipefail
umask 0022
(( EUID == 0 )) || { echo 'ERROR: Run as root.' >&2; exit 1; }
preflight=false
while (( $# )); do
    case $1 in
        --preflight) preflight=true; shift ;;
        *) echo 'ERROR: Usage: install-linux-runner.sh [--preflight]' >&2; exit 1 ;;
    esac
done
for command in systemctl hostname install cmp nft python3; do
    command -v "$command" >/dev/null || { echo "ERROR: Required command missing: $command" >&2; exit 1; }
done
[[ $(hostname -s) == factory-gpu ]] || { echo "ERROR: This host is $(hostname -s), not factory-gpu; nothing changed." >&2; exit 1; }
here=$(dirname "$(realpath "$0")")
lib=/usr/local/lib/factory-linux-runner
units=/etc/systemd/system
# artifact|installed path|mode
files=(
    "factory-linux-runner-supervisor|$lib/factory-linux-runner-supervisor|0755"
    "README|$lib/README|0644"
    "factory-linux-runner@.service|$units/factory-linux-runner@.service|0644"
    "factory-linux-runner-firewall.service|$units/factory-linux-runner-firewall.service|0644"
    "factory-linux-runner.nft|/etc/factory-linux-runner.nft|0644"
)
for entry in "${files[@]}"; do
    IFS='|' read -r name _ _ <<< "$entry"
    [[ -f $here/$name && -r $here/$name ]] || { echo "ERROR: missing artifact: $name" >&2; exit 1; }
done
nft -c -f "$here/factory-linux-runner.nft" || { echo 'ERROR: factory-linux-runner.nft does not parse; nothing changed.' >&2; exit 1; }
python3 -I -c 'import ast, sys; ast.parse(open(sys.argv[1]).read())' "$here/factory-linux-runner-supervisor" \
    || { echo 'ERROR: the supervisor does not parse; nothing changed.' >&2; exit 1; }

if $preflight; then
    for entry in "${files[@]}"; do
        IFS='|' read -r name path _ <<< "$entry"
        cmp -s "$here/$name" "$path" || { echo "ERROR: installed $path is missing or does not match this tree." >&2; exit 1; }
    done
    echo 'Installed Linux runner files match this tree.'
    exit 0
fi

mkdir -p /var/backups/factory-linux-runner
snapshot=$(mktemp -d "/var/backups/factory-linux-runner/$(date +%Y%m%d%H%M%S).XXXXXX")
trap 'printf "ERROR: install failed at line %s. Rollback: sudo bash %q %q\n" "$LINENO" "$here/rollback-linux-runner.sh" "$snapshot" >&2' ERR
changed=()
for entry in "${files[@]}"; do
    IFS='|' read -r name path _ <<< "$entry"
    if [[ -f $path ]]; then
        cp -a "$path" "$snapshot/$name"
    else
        : > "$snapshot/$name.absent"
    fi
    cmp -s "$here/$name" "$path" || changed+=("$name")
done
for entry in "${files[@]}"; do
    IFS='|' read -r name path mode <<< "$entry"
    install -D -o root -g root -m "$mode" "$here/$name" "$path"
done
systemctl daemon-reload
if [[ " ${changed[*]} " == *' factory-linux-runner.nft '* ]] && systemctl is-active --quiet factory-linux-runner-firewall.service; then
    systemctl reload factory-linux-runner-firewall.service
fi
# Every slot Requires= the firewall, so a missing firewall means no slot can run.
systemctl is-active --quiet factory-linux-runner-firewall.service || {
    echo 'ERROR: factory-linux-runner-firewall.service is not active. See: journalctl -u factory-linux-runner-firewall.service' >&2
    echo "Rollback: sudo bash $here/rollback-linux-runner.sh $snapshot" >&2
    exit 1
}
echo "Changed: ${changed[*]:-nothing}"
if [[ " ${changed[*]} " == *' factory-linux-runner-supervisor '* ]]; then
    echo 'Running slots keep the old supervisor. Restart each one while it is idle: sudo systemctl restart factory-linux-runner@N'
fi
echo "Installed Linux runner files. Rollback: sudo bash $here/rollback-linux-runner.sh $snapshot"
