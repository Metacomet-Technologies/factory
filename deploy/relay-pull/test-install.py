#!/usr/bin/env python3
"""Unprivileged installer and rollback contracts: real files and SQLite,
fake host, accounts, systemd, sudo, git and HTTP. The key is never read."""
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile
import unittest

HERE = Path(__file__).resolve().parent
UNIT = 'factory-relay-pull.service'
STUB = r'''#!/usr/bin/env python3
import json, os, pathlib, subprocess, sys
base = pathlib.Path(os.environ['FIXTURE'])
root = base / 'root'
name = pathlib.Path(sys.argv[0]).name
args = sys.argv[1:]
with (base / 'calls').open('a') as out:
    out.write(name + ' ' + ' '.join(args) + '\n')
statefile = base / 'state'
state = json.loads(statefile.read_text())
if name == 'hostname':
    print(os.environ.get('FAKE_HOSTNAME', 'factory-gpu'))
elif name == 'getent':
    if args[0] == 'group':
        assert args[1:] == ['factory-agents'], args
        if not (base / 'group').exists(): sys.exit(2)
        print('factory-agents:x:991:')
        sys.exit(0)
    if not (base / 'account').exists(): sys.exit(2)
    print('factory-relay-pull:x:990:990::/var/lib/factory-relay-pull:/usr/sbin/nologin')
elif name == 'useradd':
    (base / 'account').touch()
elif name == 'groupadd':
    assert args == ['--system', 'factory-agents'], args
    assert not (base / 'group').exists(), 'group created twice'
    (base / 'group').touch()
elif name == 'chown':
    pass
elif name == 'ss':
    print(os.environ.get('FAKE_SS', ''), end='')
elif name == 'sudo':
    assert args[:2] == ['-u', 'agent'], args
    if args[-1] == '--build-info':
        print(os.environ['FAKE_BUILD_INFO'])
    elif args[2] == 'git':
        print('abc1234def' if 'rev-parse' in args else os.environ.get('FAKE_STATUS', ''), end='')
    else: sys.exit(99)
elif name == 'runuser':
    assert args[:3] == ['-u', 'factory-relay-pull', '--'], args
    sys.exit(subprocess.call(args[3:]))
elif name == 'curl':
    assert 'http://127.0.0.1:8091/healthz' in args and '--max-time' in args, args
    if state.get(os.environ['UNIT'], ['', ''])[1] != 'active' or os.environ.get('HEALTH') == 'down': sys.exit(7)
    if '-o' not in args: print(json.dumps({'status': 'ok', 'cursor': 0}))
elif name == 'install':
    filtered = []
    while args:
        arg = args.pop(0)
        if arg in ('-o', '-g'): args.pop(0)
        else: filtered.append(arg)
    sys.exit(subprocess.call(['/usr/bin/install', *filtered]))
elif name == 'systemctl':
    op = args.pop(0)
    units = root / 'etc/systemd/system'
    if op == 'show':
        if 'DropInPaths' in args: print('')
        else: print('loaded' if (units / args[0]).exists() else 'not-found')
    elif op in ('is-enabled', 'is-active'):
        unit = args[-1]
        value = state.get(unit, ['not-found', 'inactive'])[op == 'is-active']
        if '--quiet' in args: sys.exit(0 if value == 'active' else 3)
        print(value)
        sys.exit(0 if value in ('enabled', 'active') else 1)
    elif op == 'daemon-reload':
        for unit in list(state):
            if not (units / unit).exists(): del state[unit]
    elif op in ('enable', 'disable', 'start', 'stop', 'restart'):
        unit = args[-1]
        entry = state.setdefault(unit, ['disabled', 'inactive'])
        if op in ('enable', 'disable'): entry[0] = op + 'd'
        else:
            if op != 'stop':
                assert (units / unit).exists(), 'unit not installed'
                db = root / 'var/lib/factory-relay-pull/relay-pull.db'
                if db.exists():
                    assert list((root / 'var/backups/factory-relay-pull').glob('*/relay-pull.db')), 'start before DB snapshot'
            entry[1] = 'inactive' if op == 'stop' else 'active'
    else: raise AssertionError(op)
    if op not in ('show', 'is-enabled', 'is-active'): statefile.write_text(json.dumps(state))
else: raise AssertionError(name)
'''


def tree(path):
    return {str(p.relative_to(path)): (p.read_bytes(), p.stat().st_mode & 0o777)
            for p in path.rglob('*') if p.is_file()}


class InstallTest(unittest.TestCase):
    def setUp(self):
        self.assertNotEqual(os.geteuid(), 0, 'Run fixture tests unprivileged')
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.base = Path(self.tmp.name)
        self.root = self.base / 'root'
        self.root.mkdir()
        (self.base / 'state').write_text('{}')
        shims = self.base / 'bin'
        shims.mkdir()
        for name in ('hostname', 'getent', 'useradd', 'groupadd', 'chown', 'ss', 'sudo', 'runuser', 'curl', 'install', 'systemctl'):
            path = shims / name
            path.write_text(STUB)
            path.chmod(0o755)
        self.env = dict(os.environ, FIXTURE=str(self.base), RELAY_PULL_TEST_ROOT=str(self.root), UNIT=UNIT,
                        FAKE_BUILD_INFO=json.dumps({'git_sha': 'abc1234', 'git_dirty': False}),
                        RELAY_PULL_TEST_HEALTH_SECONDS='2', PATH=f'{shims}:/usr/bin:/bin')
        # Never executed by the installer: an ELF header and the crate's name.
        self.binary = self.base / 'factory-relay-pull'
        self.binary.write_bytes(b'\x7fELF' + b'\0' * 60 + b'factory_relay_pull\n')
        self.binary.chmod(0o755)
        self.key = self.root / 'etc/factory-relay-pull/relay-pull-ed25519.pem'
        self.key.parent.mkdir(parents=True)
        self.key.write_text('secret-fixture-key\n')
        self.key.chmod(0o600)

    def run_script(self, script='install-relay-pull.sh', args=None, success=True):
        if args is None: args = [str(self.binary)]
        result = subprocess.run(['bash', str(HERE / script), *args], env=self.env,
                                text=True, capture_output=True, timeout=120)
        output = result.stdout + result.stderr
        self.assertEqual(result.returncode == 0, success, output)
        self.assertNotIn('secret-fixture', output)
        return output

    def state(self):
        return json.loads((self.base / 'state').read_text())

    def snapshots(self):
        return sorted((self.root / 'var/backups/factory-relay-pull').glob('*.*'))

    def test_fresh_install_rerun_and_rollback_keep_data(self):
        before = tree(self.root)
        output = self.run_script(args=[str(self.binary), '--check-only'])
        self.assertIn('Will install: /usr/local/bin/factory-relay-pull', output)
        self.assertIn('Will create group: factory-agents', output)
        self.assertEqual(before, tree(self.root))
        self.assertFalse((self.base / 'group').exists())
        output = self.run_script()
        self.assertTrue((self.base / 'group').exists())
        self.assertIn('dispatch socket /run/factory-relay-pull/dispatch.sock', output)
        self.assertIn('Rollback: sudo bash', output)
        self.assertEqual(self.state(), {UNIT: ['enabled', 'active']})
        self.assertEqual((self.root / 'usr/local/bin/factory-relay-pull').read_bytes(), self.binary.read_bytes())
        self.assertEqual((self.root / 'etc/systemd/system' / UNIT).read_text(), (HERE / UNIT).read_text())
        self.assertEqual((self.root / 'var/lib/factory-relay-pull').stat().st_mode & 0o777, 0o700)
        first = self.snapshots()[0]
        # The service writes its DB and media; a rerun snapshots the DB, WAL included.
        db = self.root / 'var/lib/factory-relay-pull/relay-pull.db'
        media = self.root / 'var/lib/factory-relay-pull/media/telegram/1/a.jpg'
        media.parent.mkdir(parents=True)
        media.write_bytes(b'jpeg')
        with sqlite3.connect(db) as conn:
            conn.execute('PRAGMA journal_mode=WAL')
            conn.execute('PRAGMA wal_autocheckpoint=0')
            conn.execute('CREATE TABLE events(relay_id INTEGER PRIMARY KEY)')
            conn.execute('INSERT INTO events VALUES (3)')
            conn.commit()
            self.run_script()
        second = [s for s in self.snapshots() if s != first][0]
        with sqlite3.connect(second / 'relay-pull.db') as conn:
            self.assertEqual(conn.execute('SELECT * FROM events').fetchall(), [(3,)])
        db_bytes = db.read_bytes()
        output = self.run_script('rollback-relay-pull.sh', [str(first)])
        self.assertIn('not touched', output)
        self.assertFalse((self.root / 'usr/local/bin/factory-relay-pull').exists())
        self.assertFalse((self.root / 'etc/systemd/system' / UNIT).exists())
        self.assertEqual(self.state(), {})
        self.assertEqual(db.read_bytes(), db_bytes)
        self.assertEqual(media.read_bytes(), b'jpeg')
        self.assertEqual(self.key.read_text(), 'secret-fixture-key\n')
        calls = (self.base / 'calls').read_text()
        self.assertNotIn(str(self.key), calls)

    def test_rollback_restores_prior_files_and_running_state(self):
        unit = self.root / 'etc/systemd/system' / UNIT
        unit.parent.mkdir(parents=True)
        unit.write_text('prior unit')
        binary = self.root / 'usr/local/bin/factory-relay-pull'
        binary.parent.mkdir(parents=True)
        binary.write_text('prior binary')
        (self.base / 'account').touch()
        (self.base / 'state').write_text(json.dumps({UNIT: ['enabled', 'active']}))
        self.run_script()
        self.assertEqual(binary.read_bytes(), self.binary.read_bytes())
        self.run_script('rollback-relay-pull.sh', [str(self.snapshots()[0])])
        self.assertEqual(binary.read_text(), 'prior binary')
        self.assertEqual(unit.read_text(), 'prior unit')
        self.assertEqual(self.state(), {UNIT: ['enabled', 'active']})

    def test_unhealthy_service_fails_with_a_rollback_hint(self):
        self.env['HEALTH'] = 'down'
        output = self.run_script(success=False)
        self.assertIn('health is not OK', output)
        self.assertIn('rollback-relay-pull.sh', output)
        self.assertIn(str(self.snapshots()[0]), output)

    def test_refusals_change_nothing(self):
        before = tree(self.root)
        cases = [
            ({'FAKE_HOSTNAME': 'factory-console'}, 'not factory-gpu'),
            ({'FAKE_BUILD_INFO': json.dumps({'git_sha': 'abc1234', 'git_dirty': True})}, 'dirty tree'),
            ({'FAKE_BUILD_INFO': json.dumps({'git_sha': 'fff0000', 'git_dirty': False})}, 'rebuild at'),
            ({'FAKE_STATUS': ' M relay-pull/src/lib.rs'}, 'Checkout'),
            ({'FAKE_SS': 'LISTEN 0 128 127.0.0.1:8091 0.0.0.0:*'}, 'in use'),
        ]
        for env, message in cases:
            saved = dict(self.env)
            self.env.update(env)
            self.assertIn(message, self.run_script(success=False))
            self.env = saved
        self.key.chmod(0o644)
        self.assertIn('0600 key required', self.run_script(success=False))
        self.key.chmod(0o600)
        not_elf = self.base / 'script'
        not_elf.write_text('#!/bin/sh\n')
        not_elf.chmod(0o755)
        self.assertIn('Not an ELF', self.run_script(args=[str(not_elf)], success=False))
        self.key.unlink()
        self.assertIn('0600 key required', self.run_script(success=False))
        self.assertEqual({k: v for k, v in before.items() if 'relay-pull-ed25519' not in k},
                         tree(self.root))
        self.assertFalse((self.base / 'account').exists())
        self.assertFalse((self.base / 'group').exists())

    def test_existing_group_is_kept(self):
        (self.base / 'group').touch()
        output = self.run_script(args=[str(self.binary), '--check-only'])
        self.assertNotIn('Will create group', output)
        self.run_script()
        self.assertNotIn('groupadd', (self.base / 'calls').read_text())

    def test_unit_contract(self):
        text = (HERE / UNIT).read_text()
        self.assertIn('LoadCredential=relay-pull-ed25519:/etc/factory-relay-pull/relay-pull-ed25519.pem', text)
        self.assertIn('--listen 127.0.0.1:8091', text)
        self.assertIn('ExecStartPre=/usr/local/bin/factory-relay-pull --db-path /var/lib/factory-relay-pull/relay-pull.db migrate', text)
        self.assertIn('--dispatch-socket /run/factory-relay-pull/dispatch.sock', text)
        for line in ('User=factory-relay-pull', 'StateDirectory=factory-relay-pull', 'NoNewPrivileges=yes',
                     'ProtectSystem=strict', 'CapabilityBoundingSet=', 'PrivateTmp=yes',
                     'RuntimeDirectory=factory-relay-pull', 'SupplementaryGroups=factory-agents',
                     'Environment=RELAY_PULL_SOCKET_GROUP=factory-agents'):
            self.assertIn(line + '\n', text)
        self.assertNotIn('Environment=RELAY_PULL_KEY_FILE', text)
        self.assertNotIn('--key-file', text)


if __name__ == '__main__':
    unittest.main()
