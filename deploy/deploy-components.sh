#!/usr/bin/env bash
# Sourced by the locked, root-owned launcher after selecting the exact main SHA.
# shellcheck disable=SC2154 # checkout, sha, probe_delay, as_agent and fail belong to deploy.sh
set -Eeuo pipefail
declare -A hosts kinds units urls
while IFS='|' read -r name host kind unit url _; do
    [[ -n $name && $name != \#* ]] || continue
    hosts[$name]=$host kinds[$name]=$kind units[$name]=$unit urls[$name]=$url
done < deploy/components.conf
for component in "$@"; do
    [[ ${hosts[$component]:-} == factory-gpu ]] || fail "Unknown or console component (factory-deploy covers factory-gpu only; agent deploys console components on factory-console with sudo): $component"
    # Bootstrap credentials/accounts stay human. An update never enrolls a node.
    [[ $(systemctl show "${units[$component]}" -p LoadState --value) == loaded ]] || fail "$component needs Devon's one-time bootstrap first."
done

# One JSON line per healthy component deploy, newest last, for factory-api's deploy
# markers (/v1/deploys). World-readable; keeps the newest 1000 lines.
deploys=/var/lib/factory-deploy/deploys.jsonl
record_deploy() {
    printf '{"component":"%s","sha":"%s","deployed_at_ms":%s}\n' "$1" "$sha" "$(date +%s%3N)" >> "$deploys"
    chmod 0644 "$deploys"
    if (( $(wc -l < "$deploys") > 1000 )); then
        tail -n 1000 "$deploys" > "$deploys.new"
        chmod 0644 "$deploys.new"
        mv -f "$deploys.new" "$deploys"
    fi
}

healthy_at() {
    local component=$1 probe pid
    for _ in 1 2 3; do
        sleep "$probe_delay"
        systemctl is-active --quiet "${units[$component]}" || return 1
        if [[ ${urls[$component]} != - ]]; then
            probe=$(curl -fsS -m 5 "${urls[$component]}" 2>/dev/null) || return 1
            if [[ ${kinds[$component]} != config ]]; then
                python3 -c 'import json,sys; d=json.loads(sys.argv[1]); g=d.get("git_sha") or ""; sys.exit(not (len(g)>=7 and sys.argv[2].startswith(g) and d.get("git_dirty") is False))' "$probe" "$sha" || return 1
            fi
        elif [[ $component == ups-control ]]; then
            # No unauthenticated health bypass. Check the executing inode's SHA
            # and that a forged allowed identity from the service user still
            # receives 403. ups-control audits that denial without a Slack alert.
            pid=$(systemctl show factory-ups-control.service -p MainPID --value)
            [[ $pid =~ ^[1-9][0-9]*$ ]] || return 1
            cmp -s "/proc/$pid/exe" target/release/factory-ups-control || return 1
            [[ $(runuser -u factory-ups-control -- curl -sS -m 5 -o /dev/null -w '%{http_code}' -H "Tailscale-User-Login: ${logins%%,*}" http://127.0.0.1:8090/control) == 403 ]] || return 1
        fi
    done
    if [[ $component == kiosk ]]; then
        (cd kiosk && as_agent timeout 180 node scripts/render-check.ts) || return 1
    fi
}

for component in "$@"; do
    installer=() rollback=()
    case $component in
        meter)
            as_agent cargo build --release --locked -p meter
            installer=(bash deploy/install-meter.sh --no-db-change target/release/meter)
            rollback=(bash deploy/rollback-meter-v1.sh) ;;
        factory-api)
            as_agent cargo build --release --locked -p factory-api
            installer=(bash deploy/install-factory-api.sh target/release/factory-api)
            rollback=(bash deploy/rollback-factory-api.sh) ;;
        kiosk)
            (cd kiosk && as_agent rm -rf node_modules && as_agent vp install --frozen-lockfile &&
                as_agent vp exec playwright install --only-shell chromium && as_agent vp build)
            installer=(bash deploy/install-kiosk.sh kiosk/dist)
            rollback=(bash deploy/install-kiosk.sh --rollback) ;;
        ups-control)
            as_agent cargo build --release --locked -p factory-ups-control
            # Preserve the bootstrap's identity allowlist, never invent defaults.
            args=$(systemctl cat factory-ups-control.service)
            peer=$(sed -nE 's/.*--trusted-peer-uid ([0-9]+).*/\1/p' <<< "$args")
            logins=$(sed -nE 's/.*--allowed-logins ([A-Za-z0-9@._+,-]+).*/\1/p' <<< "$args")
            [[ -n $peer && -n $logins ]] || fail 'Cannot read existing UPS identity policy.'
            installer=(bash deploy/ups/install-ups-control.sh target/release/factory-ups-control "$peer" "$logins")
            rollback=(bash deploy/ups/rollback-ups-control.sh) ;;
        backup|alerts|reboot|devices)
            installer=(python3 -I deploy/update-config.py "$component")
            rollback=(python3 -I deploy/update-config.py --rollback) ;;
    esac
    log=$(mktemp)
    if "${installer[@]}" 2>&1 | tee "$log"; then
        if healthy_at "$component"; then
            want=$(as_agent bash scripts/build-fingerprint.sh "$component")
            install -d -o root -g root -m 0755 /var/lib/factory-deploy
            printf '%s\n' "$want" > "/var/lib/factory-deploy/.$component.new"
            chmod 0644 "/var/lib/factory-deploy/.$component.new"
            mv -f "/var/lib/factory-deploy/.$component.new" "/var/lib/factory-deploy/$component.fingerprint"
            record_deploy "$component"
            printf '%s healthy at %s\n' "$component" "$sha"
            rm -f "$log"
            continue
        fi
        printf '%s failed its health probes at %s\n' "$component" "$sha" >&2
    fi
    snapshot=$(grep -oE '/var/backups/[A-Za-z0-9_./-]+' "$log" | tail -1 || true)
    rm -f "$log"
    [[ -n $snapshot ]] || fail "$component install failed before taking a snapshot; nothing to roll back."
    printf 'Rolling back %s to %s\n' "$component" "$snapshot" >&2
    "${rollback[@]}" "$snapshot"
    fail "$component rolled back; later components were not deployed."
done

# Unit changes travel with main too; restarting the timer never starts a deploy
# or cancels the current service. Preserve operator-installed drop-ins.
units_changed=false
for unit in factory-autodeploy.service factory-autodeploy.timer; do
    if ! cmp -s "deploy/$unit" "/etc/systemd/system/$unit"; then
        install -o root -g root -m 0644 "deploy/$unit" "/etc/systemd/system/$unit"
        units_changed=true
    fi
done
if $units_changed; then
    systemctl daemon-reload
    systemctl try-restart factory-autodeploy.timer
fi
