#!/usr/bin/env python3
"""Exercise assisted Kubo states with a real disposable Kubo installation.

The installer runs with no Python on PATH. Each test uses a separate temporary
HOME, IPFS_PATH, Kubo repository, and verifier tree. Operator ~/.ipfs and ~/.ww
are never addressed.
"""
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shlex
import shutil
import signal
import socket
import subprocess
import tempfile
import time
import unittest


REPO = Path(__file__).resolve().parents[1]
TEMPLATE = REPO / 'scripts/install-preview.sh'
MIN_VERSION = (0, 40, 0)


def ipfs_version(ipfs):
    result = subprocess.run([ipfs, 'version'], capture_output=True, text=True, timeout=10)
    if result.returncode != 0:
        return None
    match = re.search(r'ipfs version (\d+)\.(\d+)\.(\d+)', result.stdout)
    return tuple(map(int, match.groups())) if match else None


IPFS = shutil.which('ipfs')
VERSION = ipfs_version(IPFS) if IPFS else None


def free_port():
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        return sock.getsockname()[1]


def digest(data):
    return hashlib.sha256(data).hexdigest()


class KuboRepo:
    def __init__(self, root, *, offline=True):
        self.root = Path(root)
        self.repo = self.root / 'repo'
        self.env = {'IPFS_PATH': str(self.repo), 'HOME': str(self.root / 'kubo-home'),
                    'PATH': os.environ['PATH'], 'LANG': 'C.UTF-8'}
        self.daemon = None
        self.log = None

    def init(self, *, api_port=None):
        self.root.mkdir(parents=True, exist_ok=True)
        self.repo.mkdir(mode=0o700)
        subprocess.run([IPFS, 'init', '--profile=test'], env=self.env, check=True,
                       stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True, timeout=30)
        config = json.loads((self.repo / 'config').read_text())
        config['Addresses']['API'] = f'/ip4/127.0.0.1/tcp/{api_port or 0}'
        config['Addresses']['Gateway'] = '/ip4/127.0.0.1/tcp/0'
        config['Addresses']['Swarm'] = ['/ip4/127.0.0.1/tcp/0']
        config['Gateway']['ExposeRoutingAPI'] = True
        config['Bootstrap'] = []
        config['Discovery']['MDNS']['Enabled'] = False
        (self.repo / 'config').write_text(json.dumps(config))

    def start(self, *, offline=True):
        self.log = (self.root / 'kubo.log').open('w')
        self.daemon = subprocess.Popen(
            [IPFS, 'daemon'] + (['--offline'] if offline else []), env=self.env,
            stdout=self.log, stderr=subprocess.STDOUT)
        for _ in range(200):
            if self.daemon.poll() is not None:
                raise RuntimeError((self.root / 'kubo.log').read_text())
            if (self.repo / 'api').exists():
                result = subprocess.run([IPFS, 'id'], env=self.env, stdout=subprocess.DEVNULL,
                                        stderr=subprocess.DEVNULL, timeout=5)
                if result.returncode == 0:
                    return self
            time.sleep(0.1)
        raise RuntimeError('Kubo startup timed out: ' + (self.root / 'kubo.log').read_text())

    def add(self, path):
        return subprocess.check_output(
            [IPFS, 'add', '-Qr', '--cid-version=1', str(path)], env=self.env,
            text=True, timeout=30).strip()

    def shutdown(self):
        if self.daemon is not None:
            self.daemon.terminate()
            try:
                self.daemon.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.daemon.kill()
                self.daemon.wait()
            self.daemon = None
            if self.log is not None:
                self.log.close()
                self.log = None


@unittest.skipUnless(IPFS and VERSION and VERSION >= MIN_VERSION,
                     'requires Kubo 0.40.0 or newer on PATH')
class RealKuboAssistedInstaller(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix='ww-kubo-assist-')
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.home = self.root / 'home'
        self.home.mkdir(mode=0o700)
        self.stage = self.root / 'stage'
        self.stage.mkdir(mode=0o700)
        self.bin = self.root / 'bin'
        self.bin.mkdir()
        for name in ('awk', 'cat', 'chmod', 'curl', 'id', 'mkdir', 'mktemp',
                     'nohup', 'od', 'openssl', 'ps', 'rm', 'sh', 'sleep', 'tr',
                     'uname', 'wc'):
            path = shutil.which(name)
            self.assertIsNotNone(path, f'missing host command {name}')
            (self.bin / name).symlink_to(path)
        self.verifier_log = self.root / 'verifier.log'
        self.ww_log = self.root / 'ww.log'
        self.ipfs_log = self.root / 'ipfs.log'
        self.platform = ('macos' if platform.system() == 'Darwin' else 'linux') + '/' + (
            'aarch64' if platform.machine() in ('arm64', 'aarch64') else 'x86_64')
        self.verifier_tree = self.root / 'verifier-tree'
        script = self.verifier_script()
        target = self.verifier_tree / 'bin/ww' / self.platform / 'ww'
        target.parent.mkdir(parents=True)
        target.write_bytes(script)
        target.chmod(0o755)
        self.verifier_bytes = script
        self.verifier_sha = digest(script)
        self.script_path = None

    def verifier_script(self):
        return b'''#!/bin/sh
set -eu
printf '%s\\n' "$*" >> "$VERIFIER_LOG"
mkdir -p "$HOME/.ww/bin"
cat > "$HOME/.ww/bin/ww" <<'EOF'
#!/bin/sh
printf '%s\\n' "$*" >> "$WW_LOG"
if [ "$1" = --version ]; then echo "ww 0.0.0-fixture"; exit 0; fi
exit 1
EOF
chmod 755 "$HOME/.ww/bin/ww"
'''

    def seed_verifier_cid(self):
        repo = KuboRepo(self.root / 'seed')
        repo.init()
        try:
            return repo.add(self.verifier_tree)
        finally:
            repo.shutdown()

    def add_ipfs_wrapper(self):
        wrapper = self.bin / 'ipfs'
        wrapper.write_text(f'''#!/bin/sh
set -eu
printf '%s\\n' "$*" >> "$IPFS_LOG"
real_ipfs={shlex.quote(IPFS)}
if [ "$1" = daemon ] && [ -n "${{TEST_KUBO_DAEMON_LOG:-}}" ]; then
  exec "$real_ipfs" "$@" >>"$TEST_KUBO_DAEMON_LOG" 2>&1
fi
if [ "$1" = init ]; then
  "$real_ipfs" "$@"
  rc=$?
  if [ "$rc" = 0 ] && [ -n "${{TEST_KUBO_PORT:-}}" ]; then
    "$real_ipfs" config Addresses.API "/ip4/127.0.0.1/tcp/$TEST_KUBO_PORT"
  fi
  if [ "$rc" = 0 ]; then
    "$real_ipfs" config Addresses.Gateway /ip4/127.0.0.1/tcp/0
    "$real_ipfs" config --json Addresses.Swarm '["/ip4/127.0.0.1/tcp/0"]'
    "$real_ipfs" config --json Bootstrap '[]'
    "$real_ipfs" config --json Discovery.MDNS.Enabled false
  fi
  if [ "$rc" = 0 ] && [ -n "${{TEST_SEED_TREE:-}}" ]; then
    "$real_ipfs" add -Qr --cid-version=1 "$TEST_SEED_TREE" >/dev/null
  fi
  exit "$rc"
fi
exec "$real_ipfs" "$@"
''')
        wrapper.chmod(0o755)

    def render(self, root_cid):
        script = TEMPLATE.read_text()
        script = script.replace('@CHANNEL@', 'kfixturechannel')
        script = script.replace('@KEY@', 'MCowBQYDK2VwAyEAPUAXw+hDiVqStwqnTRt+vJyYLM8uxJaMwM1V8Sr0Zgw=')
        script = script.replace('@ROOT@', root_cid)
        for prefix in ('MAC', 'MAC_X86', 'LINUX', 'LINUX_X86'):
            script = script.replace('@' + prefix + '_SIZE@', str(len(self.verifier_bytes)))
            script = script.replace('@' + prefix + '_SHA@', self.verifier_sha)
        self.script_path = self.root / 'install-preview.sh'
        self.script_path.write_text(script)
        self.script_path.chmod(0o755)

    def base_env(self, repo, **extra):
        env = {
            'HOME': str(self.home), 'USER': os.environ.get('USER', 'fixture'),
            'LOGNAME': os.environ.get('USER', 'fixture'), 'PATH': str(self.bin),
            'TMPDIR': str(self.stage), 'LANG': 'C.UTF-8', 'LC_ALL': 'C.UTF-8',
            'NO_COLOR': '1', 'IPFS_PATH': str(repo),
            'VERIFIER_LOG': str(self.verifier_log), 'WW_LOG': str(self.ww_log),
            'IPFS_LOG': str(self.ipfs_log),
            'TEST_KUBO_DAEMON_LOG': str(self.root / 'daemon.log'),
        }
        env.update(extra)
        return env

    def run_installer(self, repo, **extra):
        env = self.base_env(repo, **extra)
        result = subprocess.run(['/bin/sh', str(self.script_path)], env=env,
                                cwd=self.home, capture_output=True, text=True, timeout=90)
        return result, result.stdout + result.stderr

    def assert_success(self, result, output):
        log = self.root / 'daemon.log'
        if result.returncode != 0 and log.exists():
            output += '\n--- Kubo daemon log ---\n' + log.read_text()
        self.assertEqual(result.returncode, 0, output)
        self.assertIn('Wetware installed successfully!', output)
        self.assertIn('install --bootstrap-channel kfixturechannel', self.verifier_log.read_text())
        self.assertTrue((self.home / '.ww/bin/ww').is_file())

    def test_healthy_kubo_reused_without_mutation(self):
        repo = KuboRepo(self.root / 'healthy')
        repo.init()
        repo.start()
        self.addCleanup(repo.shutdown)
        self.add_ipfs_wrapper()
        root_cid = repo.add(self.verifier_tree)
        self.render(root_cid)
        config = (repo.repo / 'config').read_bytes()

        result, output = self.run_installer(repo.repo)
        self.assert_success(result, output)
        self.assertEqual((repo.repo / 'config').read_bytes(), config)
        self.assertNotIn('init', self.ipfs_log.read_text())
        self.assertNotIn('Started Kubo daemon', output)

    def test_healthy_explicit_api_needs_no_local_cli(self):
        repo = KuboRepo(self.root / 'healthy-api')
        repo.init()
        repo.start()
        self.addCleanup(repo.shutdown)
        root_cid = repo.add(self.verifier_tree)
        self.render(root_cid)
        api_multiaddr = (repo.repo / 'api').read_text().strip()
        parts = api_multiaddr.split('/')
        host, port = parts[2], parts[4]
        api_url = f'http://{host}:{port}'
        self.assertFalse((self.bin / 'ipfs').exists())
        result, output = self.run_installer(repo.repo, IPFS_API=api_url)
        self.assert_success(result, output)
        self.assertFalse((self.bin / 'ipfs').exists())

    def test_stopped_initialized_kubo_starts_with_explicit_authorization(self):
        repo = KuboRepo(self.root / 'stopped')
        repo.init(api_port=free_port())
        repo.start()
        self.add_ipfs_wrapper()
        root_cid = repo.add(self.verifier_tree)
        repo.shutdown()
        config = (repo.repo / 'config').read_bytes()
        self.render(root_cid)

        result, output = self.run_installer(repo.repo, WW_KUBO_START='1')
        match = re.search(r'Started Kubo daemon \(PID (\d+)\)', output)
        if match:
            self.addCleanup(self.stop_daemon, repo.repo, int(match.group(1)))
        self.assert_success(result, output)
        self.assertIn('Started Kubo daemon', output)
        self.assertEqual((repo.repo / 'config').read_bytes(), config)

    def stop_daemon(self, repo_path, pid):
        env = {'IPFS_PATH': str(repo_path), 'HOME': str(self.root / 'kubo-stop'),
               'PATH': os.environ['PATH']}
        subprocess.run([IPFS, 'shutdown'], env=env, stdout=subprocess.DEVNULL,
                       stderr=subprocess.DEVNULL, timeout=10)
        for _ in range(50):
            try:
                os.kill(pid, 0)
            except ProcessLookupError:
                return
            time.sleep(0.1)
        try:
            os.kill(pid, signal.SIGTERM)
        except ProcessLookupError:
            pass

    def test_uninitialized_kubo_initializes_then_starts_with_authorization(self):
        root_cid = self.seed_verifier_cid()
        repo_path = self.root / 'new-repo'
        self.add_ipfs_wrapper()
        self.render(root_cid)
        result, output = self.run_installer(
            repo_path, WW_KUBO_INIT='1', WW_KUBO_START='1',
            TEST_SEED_TREE=str(self.verifier_tree),
            TEST_KUBO_PORT=str(free_port()))
        match = re.search(r'Started Kubo daemon \(PID (\d+)\)', output)
        if match:
            self.addCleanup(self.stop_daemon, repo_path, int(match.group(1)))
        self.assert_success(result, output)
        self.assertTrue((repo_path / 'config').is_file())
        self.assertIn('Started Kubo daemon', output)



if __name__ == '__main__':
    unittest.main(verbosity=2)
