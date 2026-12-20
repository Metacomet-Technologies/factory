#!/usr/bin/env bash
# Operator helper: create the age keypair for R2 backups. Idempotent and never
# overwrites: an existing recipient is only validated, an existing identity is reused.
# Only the public recipient stays on this host; the identity goes to 1Password.
set -Eeuo pipefail
umask 0077
here=$(dirname "$(realpath "$0")")
fail() { printf 'ERROR: %s\n' "$*" >&2; exit 1; }
[[ $EUID -eq 0 ]] || fail "Run as root: sudo bash $here/init-offsite-keys.sh"
[[ $# -eq 0 ]] || fail 'Usage: init-offsite-keys.sh'
trap 'printf "ERROR: init-offsite-keys.sh failed at line %s; nothing was overwritten.\n" "$LINENO" >&2' ERR
recipient="/etc/factory-backup/age-recipient.txt"
identity="/root/factory-backup-age-identity.txt"
python="/opt/factory-backup-r2/bin/python"
[[ -x $python ]] || fail "Missing off-site runtime $python; fix: sudo bash $here/install-offsite-runtime.sh"
for path in "$recipient" "$identity"; do
    [[ ! -L $path && ( ! -e $path || -f $path ) ]] || fail "Refusing non-regular file or symlink: $path"
done
if [[ -e $recipient ]]; then
    python3 -I -c 'import sys; sys.path.insert(0, sys.argv[1]); import offsite
from pathlib import Path
sys.exit(0 if offsite.valid_recipient(Path(sys.argv[2]).read_text().strip()) else 1)' "$here" "$recipient" ||
        fail "$recipient is not one age X25519 recipient; fix: sudo mv $recipient $recipient.invalid && sudo bash $here/init-offsite-keys.sh"
    printf 'Recipient already present; nothing changed: %s\n' "$recipient"
    if [[ -e $identity ]]; then
        printf 'The private identity is still on this host: %s. Save it in 1Password, then delete it: sudo shred -u %s\n' "$identity" "$identity"
    fi
    exit 0
fi
install -d -o root -g root -m 0755 "$(dirname "$recipient")"
# The identity is written (O_EXCL, 0600) before the recipient, so a failed run
# reuses it next time instead of creating a second key. It is never printed.
public=$("$python" -I -c '
import datetime, os, sys
import pyrage
recipient, identity = sys.argv[1:]
if os.path.exists(identity):
    with open(identity) as source:
        lines = [line.strip() for line in source if line.strip() and not line.startswith("#")]
    if len(lines) != 1:
        sys.exit(f"{identity} must hold exactly one AGE-SECRET-KEY line")
    key = pyrage.x25519.Identity.from_str(lines[0])
else:
    key = pyrage.x25519.Identity.generate()
    created = datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="seconds")
    with os.fdopen(os.open(identity, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600), "w") as out:
        out.write(f"# created: {created}\n# public key: {key.to_public()}\n{key}\n")
public = str(key.to_public())
with os.fdopen(os.open(recipient, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o644), "w") as out:
    os.fchmod(out.fileno(), 0o644)
    out.write(public + "\n")
print(public)
' "$recipient" "$identity")
printf 'Wrote the public recipient %s to %s (0644).\n' "$public" "$recipient"
printf 'The private identity is in %s (root-only, 0600) and was not printed.\n' "$identity"
printf 'Save it now in 1Password (Factory vault, "Factory SQLite backup age identity": credential and recipient fields). You can view it with: sudo cat %s\n' "$identity"
printf 'Then delete it from this host: sudo shred -u %s\n' "$identity"
printf 'Without that identity no R2 backup encrypted to this recipient can be restored.\n'
