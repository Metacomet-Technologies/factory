#!/usr/bin/env bash
# Install the factory-mac devices agent as a root launchd daemon (docs/devices-ingest.md,
# "macOS agent"). Usage, from a clean checkout on factory-mac:
#   cargo build --release --locked -p factory-devices-agent
#   cp target/release/factory-devices-agent /tmp/factory-devices-agent
#   <token on stdin> | sudo bash deploy/devices-agent-mac/install-devices-agent-mac.sh /tmp/factory-devices-agent
#   sudo bash deploy/devices-agent-mac/install-devices-agent-mac.sh BINARY --check-only
# The token is read from stdin only, never echoed or passed as an argument, and is
# written root:wheel 0600. A reinstall without stdin keeps the existing token.
# Installs only: the binary, the token, the LaunchDaemon plist, a newsyslog rule and
# the queue directory. Never touches Xcode, the GitHub runner, Time Machine, updates,
# Tailscale or factory-api.
set -Eeuo pipefail
umask 0077
here=$(dirname "$(realpath "$0")")
fail() { printf 'ERROR: %s\n' "$*" >&2; exit 1; }
# MET-239: refuse an artifact not built from this clean checkout. No override;
# a mismatch means rebuild. Runs before any change.
verify_artifact() {
    local name=$1 info=$2 checkout=$3 sha dirty head status
    sha=$(python3 -c 'import json, sys; v = json.loads(sys.argv[1]).get("git_sha"); print(v if isinstance(v, str) else "")' "$info" 2>/dev/null) \
        || fail "Artifact $name build info is not a JSON object; rebuild from $checkout."
    dirty=$(python3 -c 'import json, sys; print(json.dumps(json.loads(sys.argv[1]).get("git_dirty")))' "$info")
    head=$(sudo -u "$ci_user" git -C "$checkout" rev-parse --short=7 HEAD) || fail "Cannot read the checkout commit: $checkout"
    status=$(sudo -u "$ci_user" git -C "$checkout" status --porcelain) || fail "Cannot read the checkout status: $checkout"
    [[ -n $sha && $sha != unknown ]] || fail "Artifact $name has no build SHA (missing or unknown); rebuild from $checkout."
    [[ $dirty == false ]] || fail "Artifact $name was built from a dirty tree (git_dirty: $dirty); rebuild from a clean checkout."
    [[ -z $status ]] || fail "Checkout $checkout is dirty; commit or discard changes, then rebuild."
    [[ $sha == "$head" ]] || fail "Artifact $name built at $sha but checkout $checkout is at $head; rebuild at $head."
    printf 'Artifact %s built at %s matches checkout\n' "$name" "$sha"
}
usage='Usage: install-devices-agent-mac.sh BINARY [--check-only]'
root=
if (( EUID != 0 )); then
    # Unprivileged fixture tests only: a fake root and PATH shims, no real changes.
    [[ -n ${DEVICES_AGENT_TEST_ROOT:-} && -d $DEVICES_AGENT_TEST_ROOT && $DEVICES_AGENT_TEST_ROOT == /* && $DEVICES_AGENT_TEST_ROOT != / ]] \
        || fail "Run as root: sudo bash $here/install-devices-agent-mac.sh BINARY [--check-only]"
    root=$DEVICES_AGENT_TEST_ROOT
else
    unset DEVICES_AGENT_TEST_ROOT
    export PATH=/usr/sbin:/usr/bin:/sbin:/bin
fi
node=factory-mac
ci_user=agent
label=com.metacomet.factory-devices-agent
check_only=false
binary=
while (( $# )); do
    case $1 in
        --check-only) check_only=true; shift ;;
        -*) fail "$usage" ;;
        *) [[ -z $binary ]] || fail "$usage"; binary=$1; shift ;;
    esac
done
[[ -n $binary ]] || fail "$usage"
for tool in uname launchctl plutil scutil hostname install cmp mktemp mv cp python3 sha256sum od realpath sudo git id; do
    command -v "$tool" >/dev/null || fail "Required command missing: $tool"
done
[[ $(uname -s) == Darwin ]] || fail 'This installer is for macOS (factory-mac); nothing changed.'
host=$(scutil --get LocalHostName 2>/dev/null || hostname -s)
[[ $host == "$node" || $(hostname -s) == "$node" ]] || fail "This host is $host, not $node; nothing changed."
id -u "$ci_user" >/dev/null 2>&1 || fail "The CI user $ci_user does not exist; nothing changed."

bin=$root/usr/local/bin/factory-devices-agent
plist=$root/Library/LaunchDaemons/$label.plist
rotation=$root/etc/newsyslog.d/factory-devices-agent.conf
config=$root/usr/local/etc/factory-devices-agent
token_file=$config/token
queue_dir=$root/usr/local/var/factory-devices-agent
log=$root/Library/Logs/factory-devices-agent.log
# source|destination|mode
artifacts=(
    "$binary|$bin|0755"
    "$here/$label.plist|$plist|0644"
    "$here/factory-devices-agent.newsyslog.conf|$rotation|0644"
)
for entry in "${artifacts[@]}"; do
    IFS='|' read -r source destination _ <<<"$entry"
    [[ -f $source && -r $source ]] || fail "Missing artifact: $source"
    parent=$destination
    while [[ $parent != "${root:-/}" && $parent != / ]]; do
        # macOS ships /etc and /var as SIP-protected links into /private.
        [[ ! -L $parent || $parent == "$root/etc" || $parent == "$root/var" ]] || fail "Refusing symlink destination: $parent"
        parent=$(dirname "$parent")
    done
done
for path in "$config" "$token_file" "$queue_dir"; do
    [[ ! -L $path ]] || fail "Refusing symlink destination: $path"
done
plutil -lint "$here/$label.plist" >/dev/null || fail "Invalid plist: $here/$label.plist"
# Identify the prebuilt binary without running agent-built code as root.
[[ -f $binary && -x $binary ]] || fail "Prebuilt binary missing or not executable: $binary"
binary=$(realpath "$binary")
[[ $binary != "$(realpath "$(dirname "$bin")" 2>/dev/null)/factory-devices-agent" ]] || fail 'Use a separate prebuilt binary, not the installed destination.'
[[ $(head -c 4 "$binary" | od -An -tx1 | tr -d ' \n') == cffaedfe ]] || fail "Not a 64-bit Mach-O binary: $binary"
grep -qaF factory_devices_agent "$binary" || fail "Not the devices agent: $binary"
# Run agent-built code as the CI user, never as root.
checkout=$(dirname "$(dirname "$here")")
info=$(sudo -u "$ci_user" "$binary" --build-info) || fail "factory-devices-agent --build-info failed; rebuild from $checkout."
verify_artifact factory-devices-agent "$info" "$checkout"
version="sha256 $(sha256sum "$binary" | cut -c1-64)"
artifacts[0]="$binary|$bin|0755"

# Root-owned files; skipped in fixture tests, which cannot chown.
own() { [[ -n $root ]] || chown "$@"; }
# The CI runner's launchd jobs, as "domain/label pid N" lines: factory-mac's
# supervisor daemon, GitHub's actions.runner.* daemons, and the CI user's
# actions.runner.* agents. The installer only ever loads and unloads its own label;
# this proves every runner kept its process. Read only (launchctl print).
runners() {
    local plist name target uid
    uid=$(id -u "$ci_user")
    for plist in "$root"/Library/LaunchDaemons/tech.metacomet.factory-mac-runner.plist \
        "$root"/Library/LaunchDaemons/actions.runner.*.plist \
        "$root/Users/$ci_user"/Library/LaunchAgents/actions.runner.*.plist; do
        [[ -f $plist ]] || continue
        name=$(basename "$plist" .plist)
        case $plist in
            */LaunchAgents/*) target=gui/$uid/$name ;;
            *) target=system/$name ;;
        esac
        # An unloaded job makes launchctl fail; that is "no pid", not an error.
        printf '%s pid %s\n' "$target" "$({ launchctl print "$target" 2>/dev/null || true; } | awk '$1 == "pid" { print $3; exit }')"
    done
}
runners_before=$(runners)

if $check_only; then
    echo "Host $host, binary $version, CI user $ci_user."
    for entry in "${artifacts[@]}"; do
        IFS='|' read -r source destination _ <<<"$entry"
        if cmp -s "$source" "$destination"; then
            echo "Up to date: ${destination#"$root"}"
        else
            echo "Will install: ${destination#"$root"}"
        fi
    done
    if [[ -f $token_file ]]; then
        echo "Token file exists: ${token_file#"$root"} (contents not read)."
    else
        echo 'Token file is missing; the install must receive the token on stdin.'
    fi
    if launchctl print "system/$label" >/dev/null 2>&1; then
        echo "Daemon $label is loaded; the install restarts it."
    else
        echo "Daemon $label is not loaded; the install loads it."
    fi
    if [[ -n $runners_before ]]; then
        printf 'CI runner jobs, never touched (no pid: not running):\n%s\n' "$runners_before"
    else
        echo 'No CI runner launchd job is installed.'
    fi
    command -v powermetrics >/dev/null && echo 'powermetrics is installed (thermal pressure).' \
        || echo 'powermetrics is missing: thermal pressure will be reported as an error.'
    echo 'Check only: nothing changed, stdin not read.'
    exit 0
fi

# Token: stdin only, never echoed or passed as an argument.
token=
if [[ ! -t 0 ]]; then
    IFS= read -r token || true
fi
if [[ -z $token ]]; then
    [[ -f $token_file ]] || fail "No token on stdin and ${token_file#"$root"} is missing. Pipe it: <token> | sudo bash $0 BINARY"
elif [[ ! $token =~ ^fdv1_[A-Za-z0-9_-]{43}$ ]]; then
    token=
    fail 'The token on stdin is not an fdv1_ token; nothing changed.'
fi

stamp=$(date -u +%Y%m%dT%H%M%SZ)
install -d -m 0700 "$root/var/backups/factory-devices-agent-mac"
snapshot=$(mktemp -d "$root/var/backups/factory-devices-agent-mac/$stamp.XXXXXX")
trap 'printf "ERROR: install failed at line %s. Rollback: sudo bash %q %q\n" "$LINENO" "$here/rollback-devices-agent-mac.sh" "$snapshot" >&2' ERR
for entry in "${artifacts[@]}"; do
    IFS='|' read -r _ destination _ <<<"$entry"
    name=$(basename "$destination")
    if [[ -f $destination ]]; then
        cp -p "$destination" "$snapshot/$name"
    else
        : > "$snapshot/$name.absent"
    fi
done
if launchctl print "system/$label" >/dev/null 2>&1; then
    : > "$snapshot/loaded"
fi

# Shared parents stay world-readable; umask 0077 would create them 0700.
for parent in "$(dirname "$config")" "$(dirname "$queue_dir")"; do
    [[ -d $parent ]] || install -d -m 0755 "$parent"
done
install -d -m 0700 "$config"
own root:wheel "$config"
if [[ -n $token ]]; then
    if [[ -f $token_file ]] && [[ $(<"$token_file") == "$token" ]]; then
        echo 'Token unchanged.'
    else
        temporary=$(mktemp "$config/.token.XXXXXX")
        printf '%s\n' "$token" > "$temporary"
        chmod 0600 "$temporary"
        own root:wheel "$temporary"
        mv -f "$temporary" "$token_file"
        echo 'Token written.'
    fi
fi
token=
chmod 0600 "$token_file"
own root:wheel "$token_file"
install -d -m 0700 "$queue_dir"
own root:wheel "$queue_dir"

for entry in "${artifacts[@]}"; do
    IFS='|' read -r source destination mode <<<"$entry"
    install -d -m 0755 "$(dirname "$destination")"
    install -m "$mode" "$source" "$destination"
    own root:wheel "$destination"
done

# Reload: bootout waits for the old process to exit (ExitTimeOut 15 s).
logged=0
if [[ -f $log ]]; then logged=$(wc -c < "$log" | tr -d ' '); fi
launchctl bootout "system/$label" 2>/dev/null || true
launchctl enable "system/$label"
launchctl bootstrap system "$plist"

# Health: the daemon is running and its log says it started, within 30 s.
started=false
for _ in $(seq 1 30); do
    if launchctl print "system/$label" 2>/dev/null | grep -q 'state = running' \
        && [[ -f $log ]] && tail -c +"$((logged + 1))" "$log" | grep -q 'agent started'; then
        started=true
        break
    fi
    sleep 1
done
$started || fail "$label is not running or never logged 'agent started'; see ${log#"$root"}. Rollback: sudo bash $here/rollback-devices-agent-mac.sh $snapshot"
runners_after=$(runners)
if [[ $runners_after != "$runners_before" ]]; then
    printf 'WARNING: a CI runner changed during the install (this installer never touches it).\nBefore:\n%s\nAfter:\n%s\n' "$runners_before" "$runners_after" >&2
elif [[ -n $runners_after ]]; then
    printf 'CI runner jobs untouched:\n%s\n' "$runners_after"
fi
echo "Installed factory-devices-agent ($version) as launchd daemon $label."
echo "Log: ${log#"$root"}"
echo "Backup: $snapshot"
echo "Rollback: sudo bash $here/rollback-devices-agent-mac.sh $snapshot"
