#!/usr/bin/env python3
"""Regression cases for Python-free preview prerequisites before discovery.

The test harness replaces only the template values and the absolute
Homebrew fallback locations. The installer environment contains no Python
executable and no network access; stubbed commands record every invocation.
"""
import hashlib
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import unittest


REPO = Path(__file__).resolve().parents[1]
TEMPLATE = REPO / 'scripts/install-preview.sh'
BASE_COMMANDS = (
    'awk', 'cat', 'chmod', 'mkdir', 'mktemp', 'od', 'rm', 'sleep', 'tr', 'wc',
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
        self.verifier_log = self.root / 'verifier.log'
        self.ww_log = self.root / 'ww.log'
        self.uname_stub = self.script('uname', '''case "$1" in
-s) printf '%s\\n' "${FAKE_OS:-Darwin}" ;;
-m) printf '%s\\n' "${FAKE_ARCH:-arm64}" ;;
*) exit 90 ;;
esac
''')
        self.ipfs = self.script('ipfs', f'''printf '%s\\n' "$*" >> "{self.ipfs_log}"
exit 99
''')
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
        )

    def script(self, name, body):
        path = self.stubs / name
        if path.exists() or path.is_symlink():
            path.unlink()
        path.write_text('#!/bin/sh\nset -eu\n' + body)
        path.chmod(0o755)
        return path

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
url=
while [ "$#" -gt 0 ]; do
  case "$1" in
    -D) headers=$2; shift ;;
    -o) dest=$2; shift ;;
  esac
  url=$1
  shift
done
{fail_line}
printf 'HTTP/1.1 200 OK\\r\\n\\r\\n' > "$headers"
case "$url" in
  *'/api/v0/cat?arg='*) cat "$FAKE_CURL_VERIFIER" > "$dest" ;;
  *) printf '{{}}\\n' > "$dest" ;;
esac
exit 0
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

    def fetch_calls(self):
        if not self.curl_log.exists():
            return []
        return [line for line in self.curl_log.read_text().splitlines()
                if line.strip() != '-q --version']

    def assert_clean_failure(self, result, output, *required):
        self.assertNotEqual(result.returncode, 0, output)
        for text in required:
            self.assertIn(text, output)
        self.assertFalse(self.verifier_log.exists(), 'verifier executed')
        self.assertFalse((self.home / '.ww').exists(), 'installation mutated home')
        self.assertEqual(list(self.stage.iterdir()), [], 'temporary directory remained')
        if self.ipfs_log.exists():
            self.assertEqual(self.ipfs_log.read_text(), '', 'ipfs CLI was invoked')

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
        (self.stubs / 'ipfs').unlink()
        self.incompatible_openssl('LibreSSL 3.3.6')
        prefix = self.root / 'brew-prefix'
        (prefix / 'bin').mkdir(parents=True)
        real_stubs = self.stubs
        self.stubs = prefix / 'bin'
        self.compatible_openssl()
        self.stubs = real_stubs
        self.script('brew', f'''[ "$1" = --prefix ] || exit 91
printf '%s\\n' "{prefix}"
''')
        script = self.render()
        result, output = self.run_installer(script)
        self.assertIn('Kubo CLI (ipfs) not found.', output)
        self.assertNotIn('OpenSSL', output)
        self.assert_clean_failure(result, output)

        # Without brew on PATH, the fixed Homebrew locations remain a fallback.
        (self.stubs / 'brew').unlink()
        self.incompatible_openssl('LibreSSL 3.3.6')
        self.fixed_openssl.parent.mkdir(parents=True)
        shutil.copyfile(prefix / 'bin' / 'openssl', self.fixed_openssl)
        self.fixed_openssl.chmod(0o755)
        result, output = self.run_installer(script)
        self.assertIn('Kubo CLI (ipfs) not found.', output)
        self.assertNotIn('OpenSSL', output)
        self.assert_clean_failure(result, output)

    def test_missing_kubo_cli_reports_fix_before_curl_or_transport(self):
        self.compatible_openssl()
        (self.stubs / 'ipfs').unlink()
        script = self.render()
        result, output = self.run_installer(script)
        self.assert_clean_failure(
            result, output, 'Kubo CLI (ipfs) not found.', 'Install Kubo',
            'rerun the installer')
        self.assertFalse(self.curl_log.exists(), 'curl was consulted')
        self.assertEqual(self.fetch_calls(), [])

    def test_curl_missing_old_and_supported_versions(self):
        self.compatible_openssl()
        script = self.render()
        (self.stubs / 'curl').unlink(missing_ok=True)
        result, output = self.run_installer(script)
        self.assert_clean_failure(
            result, output, 'curl not found.', '8.4', 'rerun the installer')

        for version in ('8.3.9', '7.88.1'):
            with self.subTest(version=version):
                self.curl(version)
                result, output = self.run_installer(script)
                self.assert_clean_failure(
                    result, output, 'curl 8.4 or newer', 'unknown-length',
                    'rerun the installer')
                self.assertEqual(self.fetch_calls(), [])

        repo = self.root / 'initialized-repo'
        repo.mkdir()
        (repo / 'config').write_text('repo config sentinel\n')
        self.curl('8.4.0', fail=True)
        result, output = self.run_installer(
            script, extra_env={'IPFS_PATH': str(repo)})
        self.assertNotIn('curl 8.4 or newer', output)
        self.assertIn('Kubo daemon is unavailable.', output)
        calls = self.fetch_calls()
        self.assertEqual(len(calls), 1, calls)
        self.assertIn('/api/v0/swarm/peers', calls[0])
        self.assertNotIn('/api/v0/cat?arg=', calls[0])
        self.assertFalse(self.verifier_log.exists())
        self.assertEqual((repo / 'config').read_text(), 'repo config sentinel\n')

    def test_invalid_api_is_rejected_before_transport(self):
        self.compatible_openssl()
        self.curl()
        script = self.render()
        result, output = self.run_installer(
            script, extra_env={'IPFS_API': 'ftp://127.0.0.1:5001'})
        self.assert_clean_failure(
            result, output, 'Expected an HTTP Kubo API.', 'IPFS_API',
            'rerun the installer')
        self.assertEqual(self.fetch_calls(), [])

    def test_uninitialized_repository_and_unreachable_daemon_are_distinct(self):
        self.compatible_openssl()
        self.curl(fail=True)
        script = self.render()

        repo = self.root / 'empty-repo'
        repo.mkdir()
        result, output = self.run_installer(
            script, extra_env={'IPFS_PATH': str(repo),
                               'IPFS_API': 'http://127.0.0.1:55123'})
        self.assert_clean_failure(
            result, output, 'Kubo repository is not initialized.', 'IPFS_PATH',
            'IPFS_API', 'ipfs daemon --init', 'rerun the installer')
        self.assertEqual(list(repo.iterdir()), [])
        calls = self.fetch_calls()
        self.assertEqual(len(calls), 1, calls)
        self.assertIn('http://127.0.0.1:55123/api/v0/swarm/peers', calls[0])
        self.assertNotIn('/api/v0/cat?arg=', calls[0])

        config = repo / 'config'
        config.write_text('repo config sentinel\n')
        previous = len(self.fetch_calls())
        result, output = self.run_installer(
            script, extra_env={'IPFS_PATH': str(repo),
                               'IPFS_API': 'http://127.0.0.1:55124'})
        self.assert_clean_failure(
            result, output, 'Kubo daemon is unavailable.', 'IPFS_API',
            'ipfs daemon', 'rerun the installer')
        self.assertEqual(config.read_text(), 'repo config sentinel\n')
        self.assertNotIn('not initialized', output)
        calls = self.fetch_calls()[previous:]
        self.assertEqual(len(calls), 1, calls)
        self.assertIn('http://127.0.0.1:55124/api/v0/swarm/peers', calls[0])
        self.assertNotIn('/api/v0/cat?arg=', calls[0])

    def test_working_api_installs_without_local_repository_over_pipe(self):
        verifier = b'''#!/bin/sh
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
        digest = hashlib.sha256(verifier).hexdigest()
        self.compatible_openssl(digest)
        self.curl('8.5.0', verifier_body=verifier)
        script = self.render(size=len(verifier), digest=digest)
        missing_repo = self.root / 'no-local-repository'
        result, output = self.run_installer(
            script, piped=True,
            extra_env={'IPFS_PATH': str(missing_repo),
                       'IPFS_API': 'http://127.0.0.1:55125'})
        self.assertEqual(result.returncode, 0, output)
        self.assertIn('ww 0.0.0-fixture', output)
        self.assertIn('Wetware installed successfully!', output)
        self.assertFalse(missing_repo.exists(), 'local repository was created')
        self.assertFalse(self.ipfs_log.exists(), 'ipfs CLI was invoked')
        self.assertEqual(list(self.stage.iterdir()), [])
        calls = self.fetch_calls()
        self.assertEqual(len(calls), 2, calls)
        self.assertIn('http://127.0.0.1:55125/api/v0/swarm/peers', calls[0])
        self.assertIn(
            '/api/v0/cat?arg=/ipfs/bafybeifixtureverifierroot/bin/ww/'
            'macos/aarch64/ww',
            calls[1])
        self.assertIn('install --bootstrap-channel kfixturechannel', self.verifier_log.read_text())
        self.assertIn('--version', self.ww_log.read_text())


if __name__ == '__main__':
    unittest.main(verbosity=2)
