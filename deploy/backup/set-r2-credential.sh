#!/usr/bin/env bash
# Operator helper: write the R2 key that LoadCredential=factory-r2 loads from
# /etc/credstore. Both values are read with hidden prompts, so they never reach
# argv, the environment, shell history or the terminal. Never overwrites
# without --replace.
set -Eeuo pipefail
umask 0077
here=$(dirname "$(realpath "$0")")
fail() { printf 'ERROR: %s\n' "$*" >&2; exit 1; }
[[ $EUID -eq 0 ]] || fail "Run as root: sudo bash $here/set-r2-credential.sh [--replace]"
replace=0
case "$*" in
    '') ;;
    --replace) replace=1 ;;
    *) fail 'Usage: set-r2-credential.sh [--replace]' ;;
esac
credstore=/etc/credstore
credential=$credstore/factory-r2
for path in "$credstore" "$credential"; do
    [[ ! -L $path ]] || fail "Refusing symlink: $path"
done
if [[ -e $credential ]] && (( ! replace )); then
    printf '%s already exists; nothing changed. To rotate the key: sudo bash %s/set-r2-credential.sh --replace\n' "$credential" "$here"
    exit 0
fi
temp=
trap 'if [[ -n $temp ]]; then rm -f -- "$temp"; fi' EXIT
trap 'printf "ERROR: set-r2-credential.sh failed at line %s; %s is unchanged.\n" "$LINENO" "$credential" >&2' ERR
read -rsp 'R2 access key id (hidden): ' access
echo
read -rsp 'R2 secret access key (hidden): ' secret
echo
[[ -n $access && -n $secret && $access =~ ^[[:graph:]]+$ && $secret =~ ^[[:graph:]]+$ ]] ||
    fail 'Both values are required, without spaces; nothing was written.'
[[ $access =~ ^[0-9a-f]{32}$ ]] || echo 'Warning: R2 access key ids are 32 lowercase hex characters; check you pasted the access key id.'
[[ $secret =~ ^[0-9a-f]{64}$ ]] || echo 'Warning: R2 secret access keys are 64 lowercase hex characters; check you pasted the secret access key.'
install -d -o root -g root -m 0700 "$credstore"
temp=$(mktemp "$credstore/.factory-r2.XXXXXX")
# printf is a builtin, so the values travel over a pipe, not argv.
printf '%s\n%s\n' "$access" "$secret" | python3 -I -c '
import json, sys
sys.path.insert(0, sys.argv[1])
import offsite
access, secret = sys.stdin.read().split("\n")[:2]
text = json.dumps({"access_key_id": access, "secret_access_key": secret}) + "\n"
offsite.parse_credentials(text)
with open(sys.argv[2], "w") as out:
    out.write(text)
' "$here" "$temp"
unset access secret
chown root:root "$temp"
chmod 0600 "$temp"
mv -f -- "$temp" "$credential"
temp=
printf 'Wrote %s (root:root 0600); values not shown. Check it: sudo bash %s/install-backup.sh --check-only\n' "$credential" "$here"
