#!/usr/bin/env python3
"""Read-only preflight plus staging, never writes to the installed tree.

With --stdin, exactly two lines: URL then key. Values never enter argv/errors.
"""
import ipaddress
import json
import os
from pathlib import Path
import re
import sys
import tomllib
from urllib.parse import urlsplit


def name_ok(name):
    return isinstance(name, str) and re.fullmatch(r'[A-Za-z0-9_-]{1,64}', name)


def prepare(root, stage, route, use_stdin):
    here = Path(__file__).resolve().parent
    config_dir = root / 'etc/factory-relay-dispatch'
    config = config_dir / 'routes.toml'
    # Refuse symlinks and special files anywhere copied into a root snapshot.
    if config_dir.exists():
        for path in [config_dir, *config_dir.rglob('*')]:
            if path.is_symlink() or not (path.is_file() or path.is_dir()):
                raise ValueError('unsafe config tree')
    text = (config if config.exists() else here / 'routes.toml.example').read_text()
    data = tomllib.loads(text)
    key = None
    if use_stdin:
        if not name_ok(route):
            raise ValueError('invalid route name')
        lines = sys.stdin.buffer.read(16385)
        if len(lines) > 16384:
            raise ValueError('stdin too large')
        lines = lines.decode().splitlines()
        if len(lines) != 2:
            raise ValueError('expected URL and key as two lines')
        url, key = lines
        parsed = urlsplit(url)
        if (parsed.scheme != 'https' or not parsed.hostname or parsed.username or parsed.password
                or parsed.fragment or any(c.isspace() for c in url)):
            raise ValueError('route URL must use HTTPS without user info or whitespace')
        if not key or not key.isascii() or any(ord(c) < 33 or ord(c) > 126 for c in key):
            raise ValueError('key must be nonempty printable ASCII without whitespace')
        block = f'[routes.{route}]\nurl = {json.dumps(url)}\ncredential = {json.dumps(route)}\n'
        # Route names are restricted. Preserve all other config and comments.
        pattern = rf'(?m)^\[routes\.{re.escape(route)}\][^\n]*\n(?:(?!^\[)[\s\S])*'
        if route in data.get('routes', {}):
            if not re.search(pattern, text):
                raise ValueError('route table must use [routes.NAME] syntax')
            text = re.sub(pattern, lambda _: block, text, count=1)
        else:
            text += '\n' + block
        data = tomllib.loads(text)
    dispatch = data.get('dispatch', {})
    addr = dispatch.get('healthz_addr', '127.0.0.1:8092')
    host, port = addr.rsplit(':', 1)
    if not ipaddress.ip_address(host.strip('[]')).is_loopback or not 1 <= int(port) <= 65535:
        raise ValueError('invalid loopback health address')
    credentials = []
    for name, entry in data.get('routes', {}).items():
        credential = entry.get('credential')
        if not name_ok(name) or (credential is not None and not name_ok(credential)):
            raise ValueError('invalid route or credential name')
        if not credential:
            continue
        path = config_dir / 'credentials' / credential
        if use_stdin and credential == route:
            credentials.append(credential)
        elif path.exists():
            if (not path.is_file() or path.stat().st_mode & 0o777 != 0o600
                    or (os.geteuid() == 0 and (path.stat().st_uid != 0 or path.stat().st_gid != 0))):
                raise ValueError('credential must be root:root 0600')
            credentials.append(credential)
    unit = (here / 'factory-relay-dispatch.service').read_text()
    unit = re.sub(r'^LoadCredential=.*\n', '', unit, flags=re.M)
    loads = ''.join(f'LoadCredential={c}:/etc/factory-relay-dispatch/credentials/{c}\n' for c in sorted(set(credentials)))
    unit = unit.replace('UMask=0077\n', 'UMask=0077\n' + loads)
    (stage / 'routes.toml').write_text(text)
    (stage / 'unit').write_text(unit)
    if key is not None:
        (stage / 'key').write_text(key + '\n')
    print(port)


if __name__ == '__main__':
    try:
        prepare(Path(sys.argv[1]), Path(sys.argv[2]), sys.argv[3], sys.argv[4] == 'true')
    except Exception:
        # Parsers and OS errors can quote stdin or config; never print them.
        sys.exit('Invalid dispatch configuration, credential permissions or stdin (expected HTTPS URL and key on two lines). Nothing installed.')
