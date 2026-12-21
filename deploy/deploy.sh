#!/usr/bin/env bash
# Deploy origin/main to factory-gpu: sudo factory-deploy [--now] [--at SHA] COMPONENT...
# --at deploys that exact commit of origin/main (the auto-deployer passes the
# commit whose CI passed); without it, the current origin/main.
# Self-updating root-owned copy at /usr/local/sbin/factory-deploy; GPU agent
# administration is bootstrapped by install-agent-sudo.sh. Fast-forwards main, builds
# as agent, runs the component's installer, then requires three health probes at
# the new SHA (for the kiosk, also that every page renders in headless Chromium:
# kiosk/scripts/render-check.ts) and rolls back to the installer's snapshot otherwise.
# The installers come from the agent-writable checkout, so this rule trusts agent
# with root on factory-gpu by design.
set -Eeuo pipefail
checkout=/home/agent/work/factory
fail() { printf 'ERROR: %s\n' "$*" >&2; exit 1; }
as_agent() { runuser -u agent -- env -i HOME=/home/agent USER=agent \
    PATH=/home/agent/.local/share/vite-plus/bin:/home/agent/.cargo/bin:/usr/local/bin:/usr/bin:/bin "$@"; }

[[ $EUID -eq 0 ]] || fail 'Run with sudo: sudo factory-deploy [--now] COMPONENT...'
[[ $(hostname -s) == factory-gpu ]] || fail 'Deploy only on factory-gpu.'
target=origin/main
probe_delay=20
while [[ ${1:-} == --* ]]; do
    case $1 in
        --now) probe_delay=1; shift ;;
        --at)
            [[ ${2:-} =~ ^[0-9a-f]{40}$ ]] || fail '--at needs a full 40-character commit SHA.'
            target=$2; shift 2 ;;
        *) fail "Unknown option: $1" ;;
    esac
done
(( $# > 0 )) || fail 'Usage: factory-deploy [--now] [--at SHA] COMPONENT...'
exec 9>/run/factory-deploy.lock
flock -n 9 || fail 'Another deploy is running.'

cd "$checkout"
[[ -z $(as_agent git status --porcelain --untracked-files=no) ]] || fail "$checkout has local changes."
as_agent git fetch --quiet origin main
as_agent git merge-base --is-ancestor "$target" origin/main || fail "$target is not on origin/main."
as_agent git checkout --quiet main
as_agent git merge --quiet --ff-only "$target"
sha=$(as_agent git rev-parse HEAD)
# ff-only succeeds without moving when the checkout is already past the target.
[[ $sha == $(as_agent git rev-parse "$target") ]] || fail "The checkout is at $sha, past $target; refusing to deploy a different commit."
printf 'Deploying %s at %s\n' "$*" "$sha"

# Load the worker from the selected main commit, including on the first invocation
# of an older installed launcher. Keep the root-owned launcher current atomically.
if ! cmp -s deploy/deploy.sh /usr/local/sbin/factory-deploy; then
    bash -n deploy/deploy.sh
    install -o root -g root -m 0755 deploy/deploy.sh /usr/local/sbin/.factory-deploy.new
    mv -f /usr/local/sbin/.factory-deploy.new /usr/local/sbin/factory-deploy
fi
# shellcheck source=deploy/deploy-components.sh
source "$checkout/deploy/deploy-components.sh"
