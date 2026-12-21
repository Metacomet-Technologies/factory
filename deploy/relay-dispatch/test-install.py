#!/usr/bin/env python3
"""Real installer/rollback on fake root; no root, services or network."""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import tomllib
import unittest

HERE = Path(__file__).resolve().parent
UNIT = 'factory-relay-dispatch.service'
STUB = r'''#!/usr/bin/env python3
import json, os, pathlib, subprocess, sys
base = pathlib.Path(os.environ['FIXTURE'])
root = base / 'root'
name, args = pathlib.Path(sys.argv[0]).name, sys.argv[1:]
with (base / 'calls').open('a') as f: f.write(name + ' ' + ' '.join(args) + '\n')
statefile = base / 'state'
state = json.loads(statefile.read_text())
unit = 'factory-relay-dispatch.service'
if name == 'hostname': print(os.environ.get('FAKE_HOSTNAME', 'factory-gpu'))
elif name == 'getent':
    file = base / ('group' if args[0] == 'group' else 'account')
    if not file.exists(): sys.exit(2)
    print('factory-agents:x:991:' if args[0] == 'group' else 'factory-relay-dispatch:x:990:990::/var/lib/factory-relay-dispatch:/usr/sbin/nologin')
elif name in ('useradd','groupadd'): (base / ('account' if name == 'useradd' else 'group')).touch()
elif name == 'ss': print(os.environ.get('FAKE_SS', ''), end='')
elif name == 'sudo':
    assert args[:2] == ['-u','agent'], args
    if args[-1] == '--build-info': print(os.environ['FAKE_BUILD_INFO'])
    else: print('abc1234def' if 'rev-parse' in args else os.environ.get('FAKE_STATUS',''), end='')
elif name == 'runuser':
    assert args[:3] == ['-u','factory-relay-dispatch','--'], args
    sys.exit(subprocess.call(args[3:]))
elif name == 'curl':
    assert '--max-time' in args and args[-1].endswith(':8092/healthz'), args
    if state.get(unit,['',''])[1] != 'active' or os.environ.get('HEALTH') == 'down': sys.exit(7)
    if '-o' not in args: print(json.dumps({'status':'degraded','routes_configured':{'inbox_scout':False}}))
elif name == 'install':
    filtered=[]
    while args:
        a=args.pop(0)
        if a in ('-o','-g'): args.pop(0)
        else: filtered.append(a)
    sys.exit(subprocess.call(['/usr/bin/install',*filtered]))
elif name == 'systemctl':
    op=args[0]
    installed=(root / 'etc/systemd/system' / unit).exists()
    if op == 'show': print('' if 'DropInPaths' in args else ('loaded' if installed else 'not-found'))
    elif op in ('is-active','is-enabled'):
        value=state.get(unit,['not-found','inactive'])[op == 'is-active']
        if '--quiet' not in args: print(value)
        sys.exit(0 if value in ('active','enabled') else 3)
    elif op == 'daemon-reload':
        if not installed: state.pop(unit,None)
    elif op in ('start','restart','stop','enable','disable'):
        assert list((root / 'var/backups/factory-relay-dispatch').glob('*/complete')), 'write before snapshot'
        entry=state.setdefault(unit,['disabled','inactive'])
        if op in ('enable','disable'): entry[0]=op+'d'
        else: entry[1]='inactive' if op == 'stop' else 'active'
    else: raise AssertionError(args)
    statefile.write_text(json.dumps(state))
else: raise AssertionError(name)
'''


def tree(root):
    return {str(p.relative_to(root)): (p.read_bytes(), p.stat().st_mode & 0o777)
            for p in root.rglob('*') if p.is_file()}


class InstallTest(unittest.TestCase):
    def setUp(self):
        self.assertNotEqual(os.geteuid(), 0, 'Run unprivileged')
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.base = Path(self.temp.name)
        self.root = self.base / 'root'
        self.root.mkdir()
        shims = self.base / 'bin'
        shims.mkdir()
        for name in ('hostname','getent','useradd','groupadd','ss','sudo','runuser','curl','install','systemctl'):
            (shims / name).write_text(STUB)
            (shims / name).chmod(0o755)
        (self.base / 'state').write_text('{}')
        self.env = {**os.environ, 'FIXTURE': str(self.base), 'RELAY_DISPATCH_TEST_ROOT': str(self.root),
                    'RELAY_DISPATCH_TEST_HEALTH_SECONDS': '1', 'PATH': f'{shims}:/usr/bin:/bin',
                    'FAKE_BUILD_INFO': json.dumps({'git_sha':'abc1234','git_dirty':False})}
        self.binary = self.base / 'binary'
        self.binary.write_bytes(b'\x7fELF' + b'\0'*60 + b'factory_relay_dispatch')
        self.binary.chmod(0o755)

    def run_script(self, args=None, stdin=None, success=True, script='install-relay-dispatch.sh'):
        if args is None: args = [str(self.binary)]
        result = subprocess.run(['bash', str(HERE / script), *args], input=stdin, env=self.env,
                                capture_output=True, text=True, timeout=30)
        output = result.stdout + result.stderr
        self.assertEqual(result.returncode == 0, success, output)
        self.assertNotIn('secret-fixture', output)
        self.assertNotIn('secret-fixture', (self.base / 'calls').read_text())
        return output

    def snapshots(self):
        return set((self.root / 'var/backups/factory-relay-dispatch').glob('*.*'))

    def route(self, name, key='secret-fixture'):
        return self.run_script(['--route',name,'--stdin'], f'https://api2.cursor.sh/automations/webhook/{name}\n{key}\n')

    def test_install_routes_rotation_idempotence_and_rollback(self):
        self.run_script([str(self.binary),'--check-only'])
        self.assertEqual(tree(self.root), {})
        self.run_script()
        first = next(iter(self.snapshots()))
        self.assertEqual((self.root / 'usr/local/bin/factory-relay-dispatch').read_bytes(), self.binary.read_bytes())
        self.assertNotIn('LoadCredential=', (self.root / 'etc/systemd/system' / UNIT).read_text())
        self.route('inbox_scout')
        self.route('chief_of_staff')
        config_dir = self.root / 'etc/factory-relay-dispatch'
        config = tomllib.loads((config_dir / 'routes.toml').read_text())
        self.assertEqual(config['routes']['inbox_scout']['url'], 'https://api2.cursor.sh/automations/webhook/inbox_scout')
        self.assertEqual(config['resend']['recipients']['bills@devongarbalosa.com'], 'inbox_scout')
        self.assertNotIn('secret-fixture', (config_dir / 'routes.toml').read_text())
        self.assertEqual((config_dir / 'credentials').stat().st_mode & 0o777, 0o700)
        for name in ('inbox_scout','chief_of_staff'):
            key = config_dir / 'credentials' / name
            self.assertEqual(key.stat().st_mode & 0o777, 0o600)
            self.assertEqual(key.read_text(), 'secret-fixture\n')
            self.assertIn(f'LoadCredential={name}:/etc/factory-relay-dispatch/credentials/{name}\n', (self.root / 'etc/systemd/system' / UNIT).read_text())
        before = tree(config_dir)
        self.route('inbox_scout')
        self.assertEqual(before, tree(config_dir))
        snapshots = self.snapshots()
        self.route('inbox_scout', 'rotated-secret-fixture')
        rotation_snapshot = next(iter(self.snapshots() - snapshots))
        self.run_script([str(rotation_snapshot)], script='rollback-relay-dispatch.sh')
        self.assertEqual(before, tree(config_dir))
        self.run_script([str(first)], script='rollback-relay-dispatch.sh')
        self.assertFalse(config_dir.exists())
        self.assertFalse((self.root / 'usr/local/bin/factory-relay-dispatch').exists())
        self.assertEqual(json.loads((self.base / 'state').read_text()), {})

    def test_refusals_and_failed_health_have_no_secret_output(self):
        for env in ({'FAKE_HOSTNAME':'factory-console'}, {'FAKE_STATUS':' M foo'},
                    {'FAKE_SS':'busy'}, {'FAKE_BUILD_INFO':json.dumps({'git_sha':'bad0000','git_dirty':False})}):
            original = dict(self.env)
            self.env.update(env)
            self.run_script(success=False)
            self.assertEqual(tree(self.root), {})
            self.env = original
        for stdin in ('https://example.invalid\n', 'http://example.invalid\nsecret-fixture\n',
                      'https://example.invalid\nsecret-fixture\nextra\n', 'https://example.invalid\n\n'):
            self.run_script([str(self.binary),'--route','inbox_scout','--stdin'], stdin, success=False)
            self.assertEqual(tree(self.root), {})
        self.run_script([str(self.binary),'--route','../escape','--stdin'], 'https://example.invalid\nsecret-fixture\n', success=False)
        self.assertEqual(tree(self.root), {})
        self.env['HEALTH'] = 'down'
        output = self.run_script(success=False)
        self.assertIn('rollback-relay-dispatch.sh', output)
        self.assertIn('health is not reachable', output)

    def test_manual_inventory_and_unit_hardening(self):
        pull = (HERE.parent / 'relay-pull/factory-relay-pull.service').read_text()
        unit = (HERE / UNIT).read_text()
        for line in pull.splitlines():
            if line.startswith(('Protect','Private','Restrict','NoNewPrivileges=','CapabilityBoundingSet=',
                                'AmbientCapabilities=','SystemCall','LockPersonality=','MemoryDenyWriteExecute=')):
                self.assertIn(line + '\n', unit)
        self.assertIn('SupplementaryGroups=factory-agents\n', unit)
        self.assertIn('After=network-online.target factory-relay-pull.service\n', unit)
        # This guard exits before scripts/factory-ctl could connect over SSH.
        result = subprocess.run([str(HERE.parent.parent / 'scripts/factory-ctl'), 'deploy','relay-dispatch'], capture_output=True, text=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('by hand', result.stderr)


if __name__ == '__main__':
    unittest.main()
