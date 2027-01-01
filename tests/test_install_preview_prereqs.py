#!/usr/bin/env python3
"""Regression cases for Python-free preview prerequisites and assisted Kubo.

The test harness replaces only the template values and absolute Homebrew
fallback locations. The installer environment contains no Python executable.
Stubbed commands record every invocation and disposable Kubo state.
"""
import fcntl
import hashlib
import os
from pathlib import Path
import pty
import re
import select
import shutil
import signal
import struct
import subprocess
import tempfile
import termios
import time
import unittest


REPO = Path(__file__).resolve().parents[1]
TEMPLATE = REPO / 'scripts/install-preview.sh'
BASE_COMMANDS = (
    'awk', 'cat', 'chmod', 'id', 'mkdir', 'mktemp', 'nohup', 'od', 'ps',
    'rm', 'sleep', 'tr', 'wc',
)


class PreviewPrerequisites(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix='ww-preview-prereqs-')
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.home = self.root / 'home'
        self.home.mkdir(mode=0o700)
        self.stage = self.root / 'stage'
        self.stage.mkdir(mode=0o700)
        self.stubs = self.root / 'bin'
        self.stubs.mkdir()
        for name in BASE_COMMANDS:
            path = shutil.which(name)
            self.assertIsNotNone(path, f'missing host command {name}')
            (self.stubs / name).symlink_to(path)
        self.curl_log = self.root / 'curl.log'
        self.ipfs_log = self.root / 'ipfs.log'
        self.brew_log = self.root / 'brew.log'
        self.pacman_log = self.root / 'pacman.log'
        self.sudo_log = self.root / 'sudo.log'
        self.verifier_log = self.root / 'verifier.log'
        self.ww_log = self.root / 'ww.log'
        self.ready_file = self.root / 'api-ready'
        self.uname_stub = self.script('uname', '''case "$1" in
-s) printf '%s\\n' "${FAKE_OS:-Darwin}" ;;
-m) printf '%s\\n' "${FAKE_ARCH:-arm64}" ;;
*) exit 90 ;;
esac
''')
        self.fixture_ipfs = self.root / 'ipfs-fixture'
        self.write_ipfs_cli(self.fixture_ipfs)
        self.fixed_openssl = self.root / 'fixed-openssl' / 'openssl'
        self.base_env = {
            key: value for key, value in os.environ.items()
            if not key.startswith(('WW_', 'IPFS_'))
            and key not in ('CI', 'NONINTERACTIVE', 'WW_NONINTERACTIVE')
        }
        self.base_env.update(
            HOME=str(self.home),
            PATH=str(self.stubs),
            TMPDIR=str(self.stage),
            NO_COLOR='1',
            CURL_LOG=str(self.curl_log),
            IPFS_LOG=str(self.ipfs_log),
            VERIFIER_LOG=str(self.verifier_log),
            WW_LOG=str(self.ww_log),
            FAKE_KUBO_READY_FILE=str(self.ready_file),
            FAKE_CURL_READY_FILE=str(self.ready_file),
            FAKE_KUBO_FIXTURE=str(self.fixture_ipfs),
            FAKE_KUBO_INSTALL_BIN=str(self.stubs),
        )

    def script(self, name, body):
        path = self.stubs / name
        if path.exists() or path.is_symlink():
            path.unlink()
        path.write_text('#!/bin/sh\nset -eu\n' + body)
        path.chmod(0o755)
        return path

    def write_ipfs_cli(self, path):
        body = f'''printf '%s\\n' "$*" >> "{self.ipfs_log}"
case "$1" in
  version) printf 'ipfs version %s\\n' "${{FAKE_KUBO_VERSION:-0.43.2}}" ;;
  commands)
    if [ "${{FAKE_KUBO_MISSING_COMMAND:-}}" = name-get ]; then
      printf '%s\\n' 'ipfs init' 'ipfs daemon' 'ipfs cat' 'ipfs block get' 'ipfs name inspect'
    else
      printf '%s\\n' 'ipfs init' 'ipfs daemon' 'ipfs cat' 'ipfs block get' 'ipfs name get' 'ipfs name inspect'
    fi ;;
  config)
    if [ "$2" = Addresses.API ]; then
      printf '%s\n' "${{FAKE_KUBO_CONFIG_API:-/ip4/127.0.0.1/tcp/5001}}"
    else
      exit 91
    fi ;;
  init)
    [ "${{FAKE_KUBO_INIT_FAIL:-}}" = 1 ] && exit 1
    mkdir -p "$IPFS_PATH"
    printf 'repo-config\\n' > "$IPFS_PATH/config" ;;
  daemon)
    [ "${{FAKE_KUBO_DAEMON_FAIL:-}}" = 1 ] && exit 1
    mkdir -p "$IPFS_PATH"
    printf '%s\\n' "${{FAKE_KUBO_API_MULTIADDR:-/ip4/127.0.0.1/tcp/5001}}" > "$IPFS_PATH/api"
    if [ -n "${{FAKE_KUBO_READY_FILE:-}}" ]; then : > "$FAKE_KUBO_READY_FILE"; fi ;;
  *) exit 91 ;;
esac
'''
        path.write_text('#!/bin/sh\nset -eu\n' + body)
        path.chmod(0o755)

    def install_ipfs(self, path=None):
        target = path or (self.stubs / 'ipfs')
        shutil.copyfile(self.fixture_ipfs, target)
        target.chmod(0o755)
        return target

    def add_brew(self):
        self.script('brew', f'''printf '%s|%s|%s\\n' "${{HOMEBREW_NO_AUTO_UPDATE:-}}" "${{HOMEBREW_NO_INSTALL_CLEANUP:-}}" "$*" >> "{self.brew_log}"
if [ "$1" = --prefix ]; then
  printf '%s\\n' "${{FAKE_BREW_PREFIX:-{self.root}/brew}}"
  exit 0
fi
if [ "$1" = install ] && [ "$2" = kubo ]; then
  cat "$FAKE_KUBO_FIXTURE" > "$FAKE_KUBO_INSTALL_BIN/ipfs"
  chmod 755 "$FAKE_KUBO_INSTALL_BIN/ipfs"
  exit 0
fi
exit 91
''')

    def add_pacman(self):
        self.script('pacman', f'''printf '%s\\n' "$*" >> "{self.pacman_log}"
if [ "$1" = -Si ] && [ "$2" = kubo ]; then exit 0; fi
if [ "$1" = -S ]; then
  cat "$FAKE_KUBO_FIXTURE" > "$FAKE_KUBO_INSTALL_BIN/ipfs"
  chmod 755 "$FAKE_KUBO_INSTALL_BIN/ipfs"
  exit 0
fi
exit 91
''')
        self.script('sudo', f'''printf '%s\\n' "$*" >> "{self.sudo_log}"
exec "$@"
''')

    def compatible_openssl(self, digest=None):
        digest_line = ''
        if digest is not None:
            digest_line = f'''  dgst)
    for last in "$@"; do :; done
    printf '%s  %s\\n' "{digest}" "$last"
    ;;
'''
        body = f'''case "$1" in
  version) printf '%s\\n' "OpenSSL 3.2.0" ;;
  base64) cat >/dev/null ;;
  pkeyutl)
    infile=
    while [ "$#" -gt 0 ]; do
      if [ "$1" = -in ]; then infile=$2; shift; fi
      shift
    done
    [ -n "$infile" ] || exit 1
    [ "$(od -An -tu1 "$infile" | tr -d ' \\n')" = 114 ]
    ;;
{digest_line}  *) exit 1 ;;
esac
'''
        self.script('openssl', body)

    def incompatible_openssl(self, version, accepts_invalid=False):
        verify = 'exit 0' if accepts_invalid else 'exit 1'
        self.script('openssl', f'''case "$1" in
  version) printf '%s\\n' "{version}" ;;
  base64) cat >/dev/null ;;
  pkeyutl) {verify} ;;
  *) exit 1 ;;
esac
''')

    def curl(self, version='8.5.0', *, verifier_body=None, fail=False):
        fail_line = 'exit 7' if fail else ''
        body = f'''printf '%s\\n' "$*" >> "{self.curl_log}"
if [ "$1" = -q ] && [ "$2" = --version ]; then
  printf 'curl %s (fixture) libcurl/8.5.0\\n' "{version}"
  exit 0
fi
headers=
dest=
write_out=
url=
while [ "$#" -gt 0 ]; do
  case "$1" in
    -D) headers=$2; shift ;;
    -o) dest=$2; shift ;;
    -w) write_out=$2; shift ;;
  esac
  url=$1
  shift
done
{fail_line}
if [ -n "${{FAKE_CURL_READY_FILE:-}}" ] && [ ! -e "$FAKE_CURL_READY_FILE" ]; then
  if [ -n "$write_out" ]; then printf '000'; fi
  exit 7
fi
if [ "${{FAKE_CURL_API_DENIED:-}}" = 1 ]; then
  if [ -n "$dest" ]; then printf '{{"Message":"unauthorized"}}\\n' > "$dest"; fi
  if [ -n "$write_out" ]; then printf '401'; fi
  exit 0
fi
code=200
case "$url" in
  *'/api/v0/id') printf '{{"ID":"fixture-kubo"}}\\n' > "$dest" ;;
  *'/api/v0/version')
    printf '{{"Version":"%s"}}\\n' "${{FAKE_API_VERSION:-${{FAKE_KUBO_VERSION:-0.43.2}}}}" > "$dest" ;;
  *'/api/v0/commands')
    if [ "${{FAKE_KUBO_MISSING_COMMAND:-}}" = name-get ]; then
      printf '%s\\n' '{{"Name":"ipfs","Subcommands":[{{"Name":"name","Subcommands":[{{"Name":"inspect","Subcommands":[],"Options":[]}}]}}]}}' > "$dest"
    else
      printf '%s\\n' '{{"Name":"ipfs","Subcommands":[{{"Name":"name","Subcommands":[{{"Name":"get","Subcommands":[],"Options":[]}},{{"Name":"inspect","Subcommands":[],"Options":[]}}]}},{{"Name":"block","Subcommands":[],"Options":[]}},{{"Name":"cat","Subcommands":[],"Options":[]}}]}}' > "$dest"
    fi ;;
  *'/api/v0/cat?arg='*)
    if [ -n "${{FAKE_CURL_VERIFIER:-}}" ]; then cat "$FAKE_CURL_VERIFIER" > "$dest"; else : > "$dest"; fi ;;
  *'/api/v0/swarm/peers') printf '{{"Peers":[]}}\\n' > "$dest" ;;
  *) printf '' > "$dest"; code=404 ;;
esac
if [ -n "$headers" ]; then
  printf 'HTTP/1.1 %s fixture\\r\\n\\r\\n' "$code" > "$headers"
fi
if [ -n "$write_out" ]; then printf '%s' "$code"; fi
if [ "$code" = 200 ]; then exit 0; fi
exit 22
'''
        self.script('curl', body)
        if verifier_body is not None:
            self.verifier_body = self.root / 'verifier-body'
            self.verifier_body.write_bytes(verifier_body)
            self.base_env['FAKE_CURL_VERIFIER'] = str(self.verifier_body)

    def render(self, *, size=1, digest='0' * 64):
        script = TEMPLATE.read_text()
        script = script.replace('@CHANNEL@', 'kfixturechannel')
        script = script.replace(
            '@KEY@', 'MCowBQYDK2VwAyEAPUAXw+hDiVqStwqnTRt+vJyYLM8uxJaMwM1V8Sr0Zgw=')
        script = script.replace('@ROOT@', 'bafybeifixtureverifierroot')
        script = re.sub(r"'@[A-Z0-9_]+_SIZE@'", f"'{size}'", script)
        script = re.sub(r"'@[A-Z0-9_]+_SHA@'", f"'{digest}'", script)
        fixed = str(self.fixed_openssl)
        script = script.replace('/opt/homebrew/opt/openssl@3/bin/openssl', fixed)
        script = script.replace('/usr/local/opt/openssl@3/bin/openssl', fixed)
        path = self.root / 'install-preview.sh'
        path.write_text(script)
        return path

    def run_installer(self, script_path, *, piped=False, extra_env=None):
        env = dict(self.base_env, **(extra_env or {}))
        if piped:
            command = ['/bin/sh', '-c', 'cat "$TEST_INSTALLER" | /bin/sh']
            env['TEST_INSTALLER'] = str(script_path)
        else:
            command = ['/bin/sh', str(script_path)]
        result = subprocess.run(command, env=env, cwd=self.home,
                                capture_output=True, text=True, timeout=20)
        return result, result.stdout + result.stderr

    def run_pty(self, script_path, exchanges, *, extra_env=None, timeout=15):
        env = dict(self.base_env)
        env.pop('IPFS_API', None)
        env.pop('IPFS_PATH', None)
        env.update(TEST_INSTALLER=str(script_path), SHELL='/bin/bash',
                   TERM='xterm', **(extra_env or {}))
        pid, master = pty.fork()
        if pid == 0:
            fcntl.ioctl(1, termios.TIOCSWINSZ, struct.pack('HHHH', 24, 100, 0, 0))
            os.execve('/bin/bash', ['/bin/bash', '--noprofile', '--norc', '-ic',
                                    'cat "$TEST_INSTALLER" | /bin/sh'], env)
        output = bytearray()
        pending = list(exchanges)
        deadline = time.monotonic() + timeout
        status = None
        try:
            while True:
                wait = deadline - time.monotonic()
                if wait <= 0:
                    raise AssertionError('installer blocked: ' + output.decode(errors='replace'))
                if not select.select([master], [], [], wait)[0]:
                    continue
                try:
                    data = os.read(master, 65536)
                except OSError:
                    break
                if not data:
                    break
                output.extend(data)
                if pending and pending[0][0] in output:
                    os.write(master, pending.pop(0)[1])
            _, waiting = os.waitpid(pid, 0)
            status = os.waitstatus_to_exitcode(waiting)
        finally:
            os.close(master)
            if status is None:
                try:
                    os.kill(pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                try:
                    os.waitpid(pid, 0)
                except ChildProcessError:
                    pass
        return status, output.decode(errors='replace').replace('\r\n', '\n')

    def fetch_calls(self):
        if not self.curl_log.exists():
            return []
        return [line for line in self.curl_log.read_text().splitlines()
                if line.strip() != '-q --version']

    def api_calls(self):
        return [line for line in self.fetch_calls() if '/api/v0/' in line]

    def install_verifier_body(self):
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

    def configure_success_transport(self, digest):
        verifier = self.install_verifier_body()
        digest = hashlib.sha256(verifier).hexdigest()
        self.compatible_openssl(digest)
        self.curl('8.5.0', verifier_body=verifier)
        script = self.render(size=len(verifier), digest=digest)
        return script, verifier, digest

    def assert_clean_failure(self, result, output, *required, allow_kubo_cli=False):
        self.assertNotEqual(result.returncode, 0, output)
        for text in required:
            self.assertIn(text, output)
        self.assertFalse(self.verifier_log.exists(), 'verifier executed')
        self.assertFalse((self.home / '.ww').exists(), 'installation mutated home')
        self.assertEqual(list(self.stage.iterdir()), [], 'temporary directory remained')
        if not allow_kubo_cli and self.ipfs_log.exists():
            self.assertEqual(self.ipfs_log.read_text(), '', 'ipfs CLI was invoked unexpectedly')

    def test_missing_openssl_is_distinct_from_incompatible_openssl(self):
        script = self.render()
        result, output = self.run_installer(script)
        self.assert_clean_failure(
            result, output, 'OpenSSL not found.', 'Install OpenSSL', 'rerun the installer')
        self.assertNotIn('Incompatible OpenSSL', output)
        self.assertEqual(self.fetch_calls(), [])

        for label, version, accepts in [
            ('LibreSSL', 'LibreSSL 3.3.6', False),
            ('old', 'OpenSSL 1.1.1', False),
            ('invalid-signature', 'OpenSSL 3.0.0', True),
        ]:
            with self.subTest(label=label):
                self.incompatible_openssl(version, accepts)
                result, output = self.run_installer(script)
                self.assert_clean_failure(
                    result, output, 'Incompatible OpenSSL', 'Ed25519',
                    'rerun the installer')
                self.assertNotIn('OpenSSL not found.', output)
                self.assertEqual(self.fetch_calls(), [])

    def test_compatible_openssl_comes_from_homebrew_layouts(self):
        (self.stubs / 'ipfs').unlink(missing_ok=True)
        self.incompatible_openssl('LibreSSL 3.3.6')
        prefix = self.root / 'brew-prefix'
        (prefix / 'bin').mkdir(parents=True)
        real_stubs = self.stubs
        self.stubs = prefix / 'bin'
        self.compatible_openssl()
        self.stubs = real_stubs
        self.script('brew', f'''if [ "$1" = --prefix ]; then printf '%s\\n' "{prefix}"; exit 0; fi
exit 91
''')
        script = self.render()
        result, output = self.run_installer(script)
        self.assert_clean_failure(
            result, output, 'Kubo CLI (ipfs) not found.', 'Install Kubo', 'rerun the installer')

        (self.stubs / 'brew').unlink()
        self.incompatible_openssl('LibreSSL 3.3.6')
        self.fixed_openssl.parent.mkdir(parents=True)
        shutil.copyfile(prefix / 'bin' / 'openssl', self.fixed_openssl)
        self.fixed_openssl.chmod(0o755)
        result, output = self.run_installer(script)
        self.assert_clean_failure(
            result, output, 'Kubo CLI (ipfs) not found.', 'Install Kubo', 'rerun the installer')

    def test_missing_kubo_cli_reports_actionable_manual_instructions(self):
        self.compatible_openssl()
        script = self.render()
        result, output = self.run_installer(script)
        self.assert_clean_failure(
            result, output, 'Kubo CLI (ipfs) not found.', 'Install Kubo',
            '0.40.0', 'IPFS_API', 'rerun the installer')
        self.assertFalse(self.curl_log.exists(), 'curl was consulted')

    def test_curl_missing_old_and_supported_versions(self):
        self.compatible_openssl()
        self.install_ipfs()
        script = self.render()
        (self.stubs / 'curl').unlink(missing_ok=True)
        result, output = self.run_installer(script)
        self.assert_clean_failure(
            result, output, 'curl not found.', '8.4', 'rerun the installer', allow_kubo_cli=True)

        for version in ('8.3.9', '7.88.1'):
            with self.subTest(version=version):
                self.curl(version)
                result, output = self.run_installer(script)
                self.assert_clean_failure(
                    result, output, 'curl 8.4 or newer', 'unknown-length',
                    'rerun the installer', allow_kubo_cli=True)
                self.assertEqual(self.fetch_calls(), [])

    def test_explicit_api_without_local_cli_reuses_healthy_endpoint(self):
        verifier = self.install_verifier_body()
        digest = hashlib.sha256(verifier).hexdigest()
        self.compatible_openssl(digest)
        self.curl('8.5.0', verifier_body=verifier)
        self.ready_file.touch()
        script = self.render(size=len(verifier), digest=digest)
        missing_repo = self.root / 'no-local-repository'
        result, output = self.run_installer(
            script, piped=True,
            extra_env={'IPFS_PATH': str(missing_repo),
                       'IPFS_API': 'http://127.0.0.1:55125'})
        self.assertEqual(result.returncode, 0, output)
        self.assertIn('Wetware installed successfully!', output)
        self.assertFalse(missing_repo.exists(), 'local repository was created')
        self.assertFalse(self.ipfs_log.exists(), 'ipfs CLI was invoked')
        self.assertEqual(list(self.stage.iterdir()), [])
        calls = self.fetch_calls()
        for endpoint in ('/api/v0/id', '/api/v0/version', '/api/v0/commands'):
            self.assertTrue(any(endpoint in call for call in calls), calls)
        self.assertTrue(any(
            '/api/v0/cat?arg=/ipfs/bafybeifixtureverifierroot/bin/ww/'
            'macos/aarch64/ww' in call for call in calls), calls)
        self.assertIn('install --bootstrap-channel kfixturechannel', self.verifier_log.read_text())
        self.assertIn('--version', self.ww_log.read_text())

    def test_explicit_api_failures_do_not_mutate_local_kubo(self):
        verifier = self.install_verifier_body()
        digest = hashlib.sha256(verifier).hexdigest()
        self.compatible_openssl(digest)
        self.curl('8.5.0', verifier_body=verifier)
        script = self.render(size=len(verifier), digest=digest)
        repo = self.root / 'untouched-repo'
        repo.mkdir()
        (repo / 'sentinel').write_text('preserve')
        self.install_ipfs()

        result, output = self.run_installer(
            script, extra_env={'IPFS_API': 'http://127.0.0.1:55125',
                               'IPFS_PATH': str(repo)})
        self.assert_clean_failure(
            result, output, 'Configured Kubo API is unavailable',
            'did not change local Kubo state', 'rerun the installer')
        self.assertEqual(sorted(p.name for p in repo.iterdir()), ['sentinel'])
        self.assertFalse(self.ipfs_log.exists(), 'explicit API invoked local ipfs CLI')

        self.ready_file.touch()
        result, output = self.run_installer(
            script, extra_env={'IPFS_API': 'http://127.0.0.1:55125',
                               'FAKE_KUBO_VERSION': '0.39.0'})
        self.assert_clean_failure(
            result, output, 'Incompatible Kubo API version 0.39.0', '0.40.0',
            'No automatic upgrade', allow_kubo_cli=True)
        self.assertEqual(sorted(p.name for p in repo.iterdir()), ['sentinel'])

        result, output = self.run_installer(
            script, extra_env={'IPFS_API': 'http://127.0.0.1:55125',
                               'FAKE_KUBO_MISSING_COMMAND': 'name-get'})
        self.assert_clean_failure(
            result, output, 'missing required functionality', allow_kubo_cli=True)

        result, output = self.run_installer(
            script, extra_env={'IPFS_API': 'ftp://127.0.0.1:5001'})
        self.assert_clean_failure(
            result, output, 'Expected an HTTP Kubo API.', 'IPFS_API',
            'rerun the installer')

    def test_incompatible_cli_version_and_missing_functionality_refuse(self):
        self.compatible_openssl()
        self.install_ipfs()
        self.curl('8.5.0')
        script = self.render()
        repo = self.root / 'stopped-repo'
        repo.mkdir()
        (repo / 'config').write_text('config')
        for env, message in [
            ({'FAKE_KUBO_VERSION': '0.39.0', 'IPFS_PATH': str(repo)},
             'Incompatible Kubo CLI version 0.39.0'),
            ({'FAKE_KUBO_MISSING_COMMAND': 'name-get', 'IPFS_PATH': str(repo)},
             'missing required command: ipfs name get'),
        ]:
            with self.subTest(message=message):
                result, output = self.run_installer(script, extra_env=env)
                self.assert_clean_failure(
                    result, output, message, '0.40.0', 'rerun the installer',
                    allow_kubo_cli=True)
                self.assertNotIn('init', self.ipfs_log.read_text())
                self.assertNotIn('daemon', self.ipfs_log.read_text())
                self.assertEqual(self.fetch_calls(), [])

    def test_local_uninitialized_repository_requires_explicit_consent(self):
        self.compatible_openssl()
        self.install_ipfs()
        self.curl('8.5.0')
        script = self.render()
        repo = self.root / 'empty-repo'
        repo.mkdir()
        result, output = self.run_installer(
            script, extra_env={'IPFS_PATH': str(repo)})
        self.assert_clean_failure(
            result, output, 'Kubo repository is not initialized.',
            'Initialize Kubo with: ipfs init', 'WW_KUBO_INIT=1', 'IPFS_API',
            'rerun the installer', allow_kubo_cli=True)
        self.assertEqual(list(repo.iterdir()), [])
        self.assertNotIn('init', self.ipfs_log.read_text())
        self.assertFalse(any('/api/v0/cat' in call or '/api/v0/version' in call
                             for call in self.api_calls()))

    def test_noninteractive_init_and_start_require_matching_authorization(self):
        verifier = self.install_verifier_body()
        digest = hashlib.sha256(verifier).hexdigest()
        self.compatible_openssl(digest)
        self.curl('8.5.0', verifier_body=verifier)
        self.install_ipfs()
        script = self.render(size=len(verifier), digest=digest)
        repo = self.root / 'fresh-repo'

        result, output = self.run_installer(
            script, extra_env={'IPFS_PATH': str(repo), 'WW_KUBO_INIT': '1'})
        self.assert_clean_failure(
            result, output, 'Kubo daemon is unavailable.', 'WW_KUBO_START=1',
            'ipfs daemon', allow_kubo_cli=True)
        self.assertTrue((repo / 'config').is_file())
        self.assertNotIn('daemon', self.ipfs_log.read_text())

        repo2 = self.root / 'fresh-repo-authorized'
        result, output = self.run_installer(
            script, extra_env={'IPFS_PATH': str(repo2), 'WW_KUBO_INIT': '1',
                               'WW_KUBO_START': '1'})
        self.assertEqual(result.returncode, 0, output)
        self.assertTrue((repo2 / 'config').is_file())
        self.assertTrue((repo2 / 'api').is_file())
        log = self.ipfs_log.read_text()
        self.assertIn('init', log)
        self.assertIn('daemon', log)
        self.assertIn('Started Kubo daemon', output)
        self.assertIn('Wetware installed successfully!', output)

    def test_stopped_initialized_daemon_requires_start_consent(self):
        verifier = self.install_verifier_body()
        digest = hashlib.sha256(verifier).hexdigest()
        self.compatible_openssl(digest)
        self.curl('8.5.0', verifier_body=verifier)
        self.install_ipfs()
        script = self.render(size=len(verifier), digest=digest)
        repo = self.root / 'stopped-repo'
        repo.mkdir()
        (repo / 'config').write_text('repo-config\n')
        result, output = self.run_installer(
            script, extra_env={'IPFS_PATH': str(repo)})
        self.assert_clean_failure(
            result, output, 'Kubo daemon is unavailable.', 'ipfs daemon',
            'WW_KUBO_START=1', 'rerun the installer', allow_kubo_cli=True)
        self.assertEqual((repo / 'config').read_text(), 'repo-config\n')
        self.assertNotIn('daemon', self.ipfs_log.read_text())

        result, output = self.run_installer(
            script, extra_env={'IPFS_PATH': str(repo), 'WW_KUBO_START': '1'})
        self.assertEqual(result.returncode, 0, output)
        self.assertEqual((repo / 'config').read_text(), 'repo-config\n')
        self.assertIn('daemon', self.ipfs_log.read_text())
        self.assertIn('Wetware installed successfully!', output)

    def test_healthy_local_kubo_reuses_repository_api_file_without_mutation(self):
        verifier = self.install_verifier_body()
        digest = hashlib.sha256(verifier).hexdigest()
        self.compatible_openssl(digest)
        self.curl('8.5.0', verifier_body=verifier)
        self.install_ipfs()
        self.ready_file.touch()
        script = self.render(size=len(verifier), digest=digest)
        repo = self.root / 'healthy-repo'
        repo.mkdir()
        (repo / 'config').write_text('repo-config\n')
        (repo / 'api').write_text('/ip4/127.0.0.1/tcp/55551\n')
        result, output = self.run_installer(
            script, extra_env={'IPFS_PATH': str(repo)})
        self.assertEqual(result.returncode, 0, output)
        self.assertIn('http://127.0.0.1:55551/api/v0/id', self.curl_log.read_text())
        self.assertNotIn('init', self.ipfs_log.read_text())
        self.assertNotIn('daemon', self.ipfs_log.read_text())
        self.assertEqual((repo / 'config').read_text(), 'repo-config\n')
        self.assertTrue((self.home / '.ww/bin/ww').is_file())

    def test_interactive_homebrew_install_init_start_consent(self):
        verifier = self.install_verifier_body()
        digest = hashlib.sha256(verifier).hexdigest()
        self.compatible_openssl(digest)
        self.curl('8.5.0', verifier_body=verifier)
        self.add_brew()
        script = self.render(size=len(verifier), digest=digest)
        repo = self.root / 'pty-repo'
        status, output = self.run_pty(
            script,
            [(b'Install Kubo with: brew install kubo', b'y\n'),
             (b'Initialize it with: ipfs init', b'y\n'),
             (b'Start it with: ipfs daemon --migrate=false', b'y\n')],
            extra_env={'IPFS_PATH': str(repo)})
        self.assertEqual(status, 0, output)
        self.assertIn('Kubo CLI (ipfs) is not installed.', output)
        self.assertIn('brew install kubo', output)
        self.assertIn('Wetware installed successfully!', output)
        self.assertIn('1|1|install kubo', self.brew_log.read_text())
        self.assertIn('init', self.ipfs_log.read_text())
        self.assertIn('daemon', self.ipfs_log.read_text())
        self.assertTrue((repo / 'config').is_file())

    def test_interactive_decline_leaves_state_untouched(self):
        self.compatible_openssl()
        self.curl('8.5.0')
        self.add_brew()
        script = self.render()
        repo = self.root / 'declined-repo'
        status, output = self.run_pty(
            script, [(b'Install Kubo with: brew install kubo', b'n\n')],
            extra_env={'IPFS_PATH': str(repo)})
        self.assertNotEqual(status, 0, output)
        self.assertIn('Kubo CLI (ipfs) not found.', output)
        self.assertIn('WW_KUBO_INSTALL=1', output)
        self.assertNotIn('install kubo', self.brew_log.read_text() if self.brew_log.exists() else '')
        self.assertFalse(repo.exists())
        self.assertEqual(self.api_calls(), [])

    def test_noninteractive_homebrew_install_requires_authorization(self):
        verifier = self.install_verifier_body()
        digest = hashlib.sha256(verifier).hexdigest()
        self.compatible_openssl(digest)
        self.curl('8.5.0', verifier_body=verifier)
        self.add_brew()
        script = self.render(size=len(verifier), digest=digest)
        repo = self.root / 'brew-repo'
        result, output = self.run_installer(
            script, extra_env={'IPFS_PATH': str(repo)})
        self.assert_clean_failure(
            result, output, 'Kubo CLI (ipfs) not found.', 'brew install kubo',
            'WW_KUBO_INSTALL=1', allow_kubo_cli=True)
        self.assertNotIn('install kubo', self.brew_log.read_text() if self.brew_log.exists() else '')

        result, output = self.run_installer(
            script, extra_env={'IPFS_PATH': str(repo), 'WW_KUBO_INSTALL': '1',
                               'WW_KUBO_INIT': '1', 'WW_KUBO_START': '1'})
        self.assertEqual(result.returncode, 0, output)
        self.assertIn('install kubo', self.brew_log.read_text())
        self.assertTrue((repo / 'config').is_file())
        self.assertTrue((self.home / '.ww/bin/ww').is_file())

    def test_linux_pacman_install_when_official_package_available(self):
        verifier = self.install_verifier_body()
        digest = hashlib.sha256(verifier).hexdigest()
        self.compatible_openssl(digest)
        self.curl('8.5.0', verifier_body=verifier)
        self.add_pacman()
        script = self.render(size=len(verifier), digest=digest)
        repo = self.root / 'arch-repo'
        result, output = self.run_installer(
            script, extra_env={'FAKE_OS': 'Linux', 'FAKE_ARCH': 'x86_64',
                               'IPFS_PATH': str(repo), 'WW_KUBO_INSTALL': '1',
                               'WW_KUBO_INIT': '1', 'WW_KUBO_START': '1'})
        self.assertEqual(result.returncode, 0, output)
        self.assertIn('-Si kubo', self.pacman_log.read_text())
        self.assertIn('-S --needed --noconfirm kubo', self.pacman_log.read_text())
        self.assertTrue((repo / 'config').is_file())
        self.assertTrue((self.home / '.ww/bin/ww').is_file())

    def test_linux_without_supported_package_manager_gives_manual_steps(self):
        self.compatible_openssl()
        self.curl('8.5.0')
        script = self.render()
        result, output = self.run_installer(
            script, extra_env={'FAKE_OS': 'Linux', 'FAKE_ARCH': 'x86_64'})
        self.assert_clean_failure(
            result, output, 'Kubo CLI (ipfs) not found.', 'Install Kubo',
            'https://docs.ipfs.tech/install/command-line/', 'IPFS_API',
            'rerun the installer')
        self.assertFalse(self.pacman_log.exists())

    def test_invalid_authorization_value_fails_closed(self):
        self.compatible_openssl()
        self.curl('8.5.0')
        self.add_brew()
        script = self.render()
        result, output = self.run_installer(
            script, extra_env={'WW_KUBO_INSTALL': 'maybe'})
        self.assertNotEqual(result.returncode, 0, output)
        self.assertIn('Invalid WW_KUBO_INSTALL value.', output)
        self.assertNotIn('install kubo', self.brew_log.read_text() if self.brew_log.exists() else '')

    def test_interactive_start_decline_and_init_sequence(self):
        verifier = self.install_verifier_body()
        digest = hashlib.sha256(verifier).hexdigest()
        self.compatible_openssl(digest)
        self.curl('8.5.0', verifier_body=verifier)
        self.install_ipfs()
        script = self.render(size=len(verifier), digest=digest)
        repo = self.root / 'pty-init-repo'
        status, output = self.run_pty(
            script,
            [(b'Initialize it with: ipfs init', b'y\n'),
             (b'Start it with: ipfs daemon --migrate=false', b'n\n')],
            extra_env={'IPFS_PATH': str(repo)})
        self.assertNotEqual(status, 0, output)
        self.assertTrue((repo / 'config').is_file())
        self.assertFalse((repo / 'api').exists())
        self.assertIn('init', self.ipfs_log.read_text())
        self.assertNotIn('daemon', self.ipfs_log.read_text())
        self.assertIn('WW_KUBO_START=1', output)

    def test_healthy_missing_daemon_status_reported_as_configured_api(self):
        verifier = self.install_verifier_body()
        digest = hashlib.sha256(verifier).hexdigest()
        self.compatible_openssl(digest)
        self.curl('8.5.0', verifier_body=verifier)
        self.ready_file.touch()
        script = self.render(size=len(verifier), digest=digest)
        result, output = self.run_installer(
            script, extra_env={'IPFS_API': 'http://127.0.0.1:55125',
                               'FAKE_CURL_API_DENIED': '1'})
        self.assert_clean_failure(
            result, output, 'denied access', 'IPFS_API', 'rerun the installer')


if __name__ == '__main__':
    unittest.main(verbosity=2)
