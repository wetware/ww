#!/usr/bin/env python3
"""Exercise the POSIX preview with a local signed release and no Python on PATH.

Python runs the fixture server outside the installer environment. Pass the
verifier and the Host payload separately to keep the trust sources independent.
"""
import argparse
from contextlib import contextmanager
import hashlib
import os
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from urllib.parse import parse_qs, urlsplit

from release_auth_fixture import cid_text, generate_key, package_file_cid, package_release
from test_install_path import R3_PROMPT

TEMPLATE = Path(__file__).resolve().parents[1] / 'scripts/install-preview.sh'
VERIFIER_ROOT = cid_text(b'independent verifier fixture')
NATIVE_SHELL = '/bin/zsh' if platform.system() == 'Darwin' else '/bin/bash'
# Run forkpty outside the fixture server's threaded Python process.
PTY_RUNNER = """
import os
import sys
from test_install_path import R3_PROMPT, piped_terminal

caller, interactive, command = sys.argv[1:]
print(piped_terminal(os.environ, sys.stdin.buffer.read() or None,
                     interactive == 'yes', timeout=90, caller=caller,
                     command=command, prompt=R3_PROMPT), end='')
"""

INSTALL = r'''
if command -v python3 || command -v python; then exit 78; fi
echo no-python
curl -fsSL "$IPFS_API/install.sh" | sh
rc=$?
if test -x "$HOME/.ww/bin/ww"; then
    echo installed
    "$HOME/.ww/bin/ww" --version || exit 79
    test -s "$HOME/.ww/fhs/bin/welcome.wasm" || exit 80
    test -s "$HOME/.ww/fhs/boot/auth.wasm" || exit 81
fi
exit "$rc"
'''

PATH_LINE = b'case ":$PATH:" in *":$HOME/.ww/bin:"*) ;; *) export PATH="$HOME/.ww/bin:$PATH" ;; esac # Wetware PATH'

# Signal only the installer shell. Signalling the process group would also
# stop the verifier and hide failures to forward cancellation.
CANCEL = r'''
set -eu
if command -v python3 || command -v python; then exit 78; fi
echo no-python
export TMPDIR="$HOME/stage"
mkdir "$TMPDIR"
curl -fsSL "$IPFS_API/install.sh" | WW_CONFIGURE_PATH=1 sh &
installer=$!
curl -fsS --max-time 60 "$IPFS_API/discovering" >/dev/null
if test -r "/proc/$installer/task/$installer/children"; then
    children=$(cat "/proc/$installer/task/$installer/children")
else
    children=$(ps -A -o pid= -o ppid= | awk -v parent="$installer" '$2 == parent {print $1}')
fi
set -- $children
test "$#" -eq 1
verifier=$1
kill -0 "$verifier"
staged=$(ls -A "$TMPDIR")
kill -TERM "$installer"
rc=0
wait "$installer" || rc=$?
test "$rc" -eq 143
if kill -0 "$verifier" 2>/dev/null; then echo "verifier still running"; exit 1; fi
test -n "$staged"
remaining=$(ls -A "$TMPDIR")
test -z "$remaining"
test ! -e "$HOME/.ww/bin/ww"
echo cancelled
'''


def digest(path):
    with path.open('rb') as f:
        return hashlib.file_digest(f, 'sha256').hexdigest()


def release_fixture(args, root):
    linux = args.linux_image or platform.system() == 'Linux'
    target = 'aarch64-unknown-linux-gnu' if linux else 'aarch64-apple-darwin'
    host = 'bin/ww/' + ('linux' if linux else 'macos') + '/aarch64/ww'
    tree, spool = root / 'release', root / 'spool'
    (tree / host).parent.mkdir(parents=True)
    shutil.copyfile(args.binary, tree / host)
    shutil.copytree(args.fhs, tree / 'fhs')
    private, keys = generate_key(root / 'keys')
    channel = subprocess.check_output([args.signer], text=True).strip()
    release = package_release(args.package_tool, tree, spool, private, keys, [target],
                              channel_name=channel)['root']
    record = subprocess.check_output([args.signer, release])
    verifier_root = VERIFIER_ROOT
    verifier_size, verifier_sha = str(args.verifier.stat().st_size), digest(args.verifier)
    values = {'CHANNEL': channel, 'KEY': keys.read_text().strip(), 'ROOT': verifier_root}
    for prefix in ('MAC', 'MAC_X86', 'LINUX', 'LINUX_X86'):
        values[prefix + '_SIZE'] = verifier_size
        values[prefix + '_SHA'] = verifier_sha
    script = TEMPLATE.read_text()
    for name, value in values.items():
        script = script.replace('@' + name + '@', value)

    verifier = ('cat', f'/ipfs/{verifier_root}/{host}')
    routes = {('swarm/peers', ''): b'{"Peers":[]}', ('name/get', channel): record,
              ('id', ''): b'{"ID":"fixture-kubo"}',
              ('version', ''): b'{"Version":"0.43.2"}',
              ('commands', ''): (b'{"Name":"ipfs","Subcommands":['
                b'{"Name":"name","Subcommands":['
                b'{"Name":"get","Subcommands":[],"Options":[]},'
                b'{"Name":"inspect","Subcommands":[],"Options":[]}]},'
                b'{"Name":"block","Subcommands":[],"Options":[]},'
                b'{"Name":"cat","Subcommands":[],"Options":[]}]}')}
    for platform_name in ('macos/aarch64', 'macos/x86_64', 'linux/aarch64', 'linux/x86_64'):
        routes['cat', f'/ipfs/{verifier_root}/bin/ww/{platform_name}/ww'] = args.verifier
    for name in ('CHECKSUMS.txt', 'CHECKSUMS.txt.sig', 'RELEASE-DESCRIPTOR'):
        routes['cat', f'/ipfs/{release}/{name}'] = tree / name
    for path in [tree / host, *(tree / 'fhs').rglob('*')]:
        if path.is_file():
            cid = package_file_cid(spool, release, str(path.relative_to(tree)))
            routes['cat', '/ipfs/' + cid] = path
    for block in (spool / 'blocks').iterdir():
        routes['block/get', block.name] = block
    return script.encode(), routes, verifier, tree / host, release


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_GET(self):
        if self.path == '/discovering' and self.server.fault == 'cancel':
            if not self.server.discovering.wait(55):
                return self.send_error(504)
            return self.reply(b'ready')
        if self.path != '/install.sh':
            return self.send_error(404)
        self.reply(self.server.script)

    def do_POST(self):
        url = urlsplit(self.path)
        op = url.path.removeprefix('/api/v0/')
        arg = parse_qs(url.query).get('arg', [''])[0]
        key = (op, arg)
        server = self.server
        server.requests.append(key)
        if key not in server.routes:
            return self.send_error(404)
        data = server.routes[key]
        if key in server.verifier_keys:
            return self.reply(data, server.fault)
        if op == 'name/get' and server.fault == 'cancel':
            server.discovery_start = time.monotonic()
            server.discovering.set()
            if server.stop.wait(10):
                return
        if op == 'name/get' and server.fault == 'record':
            # Corrupt the IPNS v2 signature without changing the protobuf length.
            pos = data.rindex(b'\x42\x40') + 2
            data = data[:pos] + bytes([data[pos] ^ 1]) + data[pos + 1:]
        corrupt = ((server.fault == 'signature' and arg.endswith('.sig'))
                   or (server.fault == 'payload' and data == server.payload)
                   or (server.fault == 'root' and arg == server.root))
        self.reply(data, 'wrong' if corrupt else None)

    def reply(self, data, fault=None):
        if fault == 'short':
            data = b'truncated'
        size = data.stat().st_size if isinstance(data, Path) else len(data)
        self.send_response(200)
        if fault != 'unknown':
            self.send_header('Content-Length', str(size + int(fault == 'oversize')))
        self.end_headers()
        if fault == 'stall':
            self.server.stop.wait(60)
            return
        if isinstance(data, bytes):
            self.wfile.write(data)
            return
        try:
            with data.open('rb') as stream:
                if fault == 'wrong':
                    self.wfile.write(bytes([stream.read(1)[0] ^ 1]))
                shutil.copyfileobj(stream, self.wfile, 1024 * 1024)
                if fault == 'unknown':
                    self.wfile.write(b'x')
        except (BrokenPipeError, ConnectionResetError):
            if fault not in ('oversize', 'unknown'):
                raise


class Preview(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        temp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(temp.cleanup)
        cls.root = Path(temp.name).resolve()
        cls.bin = cls.root / 'bin'
        cls.bin.mkdir()
        if not args.linux_image:
            for name in 'awk cat chmod curl ipfs ls mkdir mktemp openssl ps rm sh sleep uname wc'.split():
                path = shutil.which(name)
                if not path:
                    raise RuntimeError(f'missing test prerequisite {name}')
                (cls.bin / name).symlink_to(path)
        cls.fixture = release_fixture(args, cls.root)

    @contextmanager
    def server(self, fault=None):
        with ThreadingHTTPServer(('127.0.0.1', 0), Handler) as server:
            server.script, server.routes, server.verifier, server.payload, server.root = self.fixture
            server.verifier_keys = {key for key in server.routes
                                    if key[0] == 'cat'
                                    and key[1].startswith(f'/ipfs/{VERIFIER_ROOT}/bin/ww/')}
            server.requests, server.fault, server.stop = [], fault, threading.Event()
            server.discovering = threading.Event()
            thread = threading.Thread(target=server.serve_forever, args=(0.05,), daemon=True)
            thread.start()
            hostname = 'host.docker.internal' if args.linux_image else '127.0.0.1'
            try:
                yield server, f'http://{hostname}:{server.server_port}'
            finally:
                server.stop.set()
                server.shutdown()
                thread.join()

    def install_in(self, api, home, install=INSTALL):
        if args.linux_image:
            command = ['docker', 'run', '--rm', '--pull=never', '-e', 'IPFS_API=' + api,
                       args.linux_image, '/bin/sh', '-c', install]
            env = None
        else:
            command = ['/bin/sh', '-c', install]
            env = dict(PATH=str(self.bin), HOME=str(home), IPFS_API=api)
        start = time.monotonic()
        result = subprocess.run(command, env=env, cwd=home, timeout=120,
                                text=True, capture_output=True)
        return result, time.monotonic() - start

    def run_install(self, fault=None):
        with self.server(fault) as (server, api):
            install = CANCEL if fault == 'cancel' else INSTALL
            with tempfile.TemporaryDirectory(dir=self.root) as home:
                result, elapsed = self.install_in(api, home, install)
                finished = time.monotonic()
                if not fault and not args.linux_image:
                    self.assertEqual(digest(Path(home) / '.ww/bin/ww'), digest(args.binary))
        output = result.stdout + result.stderr
        self.assertIn('no-python', output, output)
        if fault == 'cancel':
            self.assertTrue(server.discovering.is_set(), output)
            self.assertLess(finished - server.discovery_start, 5, output)
            self.assertEqual(result.returncode, 0, output)
            self.assertIn('cancelled', output)
        elif fault:
            self.assertNotEqual(result.returncode, 0, output)
            self.assertNotIn('installed', result.stdout, output)
        else:
            self.assertEqual(result.returncode, 0, output)
            self.assertIn('Wetware installed successfully!', output)
            self.assertIn('installed\nww ', result.stdout)
            self.assert_manual_path(output)
        return output, server.requests, elapsed

    def test_cancel_during_ipns_discovery(self):
        _, requests, _ = self.run_install('cancel')
        self.assertEqual([op for op, _ in requests], ['id', 'version', 'commands', 'cat', 'name/get'])

    def test_signed_install(self):
        self.run_install()

    def test_rerun_preserves_private_state_and_installed_files(self):
        if args.linux_image:
            self.skipTest('rerun fixture requires a persistent native home')
        with self.server() as (server, api), \
                tempfile.TemporaryDirectory(dir=self.root) as home:
            result, _ = self.install_in(api, home)
            output = result.stdout + result.stderr
            self.assertEqual(result.returncode, 0, output)
            root = Path(home) / '.ww'
            identity = (root / 'identity').read_bytes()
            private = {
                'ipns-watermark': b'watermark',
                'signed-ipns-record': b'record',
                'namespace-credential': b'credential',
                'operator-policy-note': b'preserve me',
            }
            for name, content in private.items():
                (root / name).write_bytes(content)
            fhs = {path.relative_to(root): path.read_bytes()
                   for path in (root / 'fhs').rglob('*') if path.is_file()}
            first_requests = list(server.requests)
            result, _ = self.install_in(api, home)
            output = result.stdout + result.stderr
            self.assertEqual(result.returncode, 0, output)
            self.assertIn('Wetware installed successfully!', output)
            self.assertIn('installed\nww ', result.stdout)
            self.assertEqual((root / 'identity').read_bytes(), identity)
            for name, content in private.items():
                self.assertEqual((root / name).read_bytes(), content, name)
            self.assertEqual({path.relative_to(root): path.read_bytes()
                              for path in (root / 'fhs').rglob('*') if path.is_file()}, fhs)
            self.assertTrue((root / 'fhs/boot/auth.wasm').is_file())
            self.assertTrue((root / 'fhs/bin/welcome.wasm').is_file())
            self.assert_no_legacy_command_files(Path(home))
            self.assertGreater(len(server.requests), len(first_requests))

    @contextmanager
    def path_fixture(self):
        if args.linux_image:
            self.skipTest('PTY cases require a native verifier and Host')
        with self.server() as (_, api), tempfile.TemporaryDirectory(dir=self.root) as home:
            env = dict(PATH=str(self.bin), HOME=home, IPFS_API=api, SHELL=NATIVE_SHELL, TERM='xterm')
            yield Path(home), env

    def install_at_terminal(self, env, *, answer=None, command=INSTALL, interactive_caller=True):
        interactive = 'yes' if interactive_caller else 'no'
        result = subprocess.run(
            [sys.executable, '-B', '-c', PTY_RUNNER, NATIVE_SHELL, interactive,
             'cd "$HOME" || exit\n' + command],
            env=env, cwd=TEMPLATE.parent.parent / 'tests', input=answer or b'',
            capture_output=True, timeout=100,
        )
        output = (result.stdout + result.stderr).decode(errors='replace')
        self.assertEqual(result.returncode, 0, output)
        self.assertIn('Wetware installed successfully!', output)
        return output

    def assert_no_legacy_command_files(self, home):
        for name in ('command-recipient', 'command-identity', 'command-host',
                     'welcome-grant.json'):
            self.assertFalse((home / '.ww' / name).exists(), name)

    def assert_no_shell_files(self, home):
        self.assertEqual({p.name for p in home.iterdir()},
                         {'.ww', '.ww-fhs.lock', '.ww-installation.lock'})
        self.assert_no_legacy_command_files(home)

    def assert_path_prompt(self, output, config):
        prompt = output.index(R3_PROMPT.decode())
        self.assertIn(f'Startup file: {config}', output[:prompt])
        self.assertIn(PATH_LINE.decode(), output[:prompt])
        self.assertLess(output.index(PATH_LINE.decode()), prompt)

    def test_default_path_accept_and_repeat(self):
        for existing in (False, True):
            with self.subTest(existing=existing), self.path_fixture() as (home, env):
                config = home / ('.zshrc' if env['SHELL'] == '/bin/zsh' else '.bashrc')
                original = b'# personal settings: \xff\r\n# no trailing newline'
                if existing:
                    config.write_bytes(original)
                    config.chmod(0o640)
                    before = config.stat()
                output = self.install_at_terminal(env, answer=b'\n')
                self.assertIn(R3_PROMPT.decode(), output)
                self.assert_path_prompt(output, config)
                edited = config.read_bytes()
                if existing:
                    self.assertTrue(edited.startswith(original + b'\n'))
                    after = config.stat()
                    self.assertEqual((after.st_ino, after.st_uid, after.st_gid, after.st_mode),
                                     (before.st_ino, before.st_uid, before.st_gid, before.st_mode))
                else:
                    self.assertEqual(config.stat().st_mode & 0o777, 0o600)
                self.assertEqual(edited.count(b'# Wetware PATH'), 1)
                self.assertIn(PATH_LINE, edited)
                self.assertNotIn(b'WW_PATH', edited)
                self.assertTrue((home / '.ww/fhs/boot/auth.wasm').is_file())
                self.assert_no_legacy_command_files(home)
                repeated = self.install_at_terminal(dict(env, WW_CONFIGURE_PATH='1'), answer=b'y\n')
                self.assertIn(R3_PROMPT.decode(), repeated)
                self.assert_path_prompt(repeated, config)
                self.assertEqual(config.read_bytes(), edited)
                version = subprocess.check_output([home / '.ww/bin/ww', '--version'], env=env, text=True)
                fresh = subprocess.run([env['SHELL'], '-ic', 'ww --version'],
                                       env=env, cwd=home, text=True, capture_output=True, timeout=10)
                self.assertEqual(fresh.returncode, 0, fresh.stderr)
                self.assertEqual(fresh.stdout, version)

    def test_path_refusal_eof_invalid_and_timeout(self):
        for answer in (b'n\n', b'no\n'):
            with self.subTest(answer=answer), self.path_fixture() as (home, env):
                config = home / ('.zshrc' if env['SHELL'] == '/bin/zsh' else '.bashrc')
                original = b'# untouched settings\n'
                config.write_bytes(original)
                output = self.install_at_terminal(env, answer=answer)
                self.assert_path_prompt(output, config)
                self.assert_manual_path(output, prompted=True)
                self.assertEqual(config.read_bytes(), original)
        for answer in (b'\x04', b'maybe\n', b' \n', None):
            with self.subTest(answer=answer), self.path_fixture() as (home, env):
                start = time.monotonic()
                output = self.install_at_terminal(env, answer=answer)
                config = home / ('.zshrc' if env['SHELL'] == '/bin/zsh' else '.bashrc')
                self.assert_path_prompt(output, config)
                self.assert_manual_path(output, prompted=True)
                if answer is None:
                    self.assertGreaterEqual(time.monotonic() - start, 15)
                self.assert_no_shell_files(home)

    def test_path_unterminated_affirmative_responses(self):
        for answer in (b'y\x04', b'yes\x04'):
            with self.subTest(answer=answer), self.path_fixture() as (home, env):
                config = home / ('.zshrc' if env['SHELL'] == '/bin/zsh' else '.bashrc')
                original = b'# untouched settings\n'
                config.write_bytes(original)
                output = self.install_at_terminal(env, answer=answer)
                self.assert_path_prompt(output, config)
                self.assert_manual_path(output, prompted=True)
                self.assertEqual(config.read_bytes(), original)

    def assert_manual_path(self, output, *, prompted=False):
        self.assertEqual(R3_PROMPT.decode() in output, prompted, output)
        self.assertIn('~/.ww/bin/ww --version', output)
        self.assertIn('~/.ww/bin/ww boot', output)
        self.assertIn('add ~/.ww/bin to PATH', output)

    def test_path_ineligible(self):
        for overrides in ({'WW_CONFIGURE_PATH': '0'}, {'CI': ''}, {'NONINTERACTIVE': '1'},
                          {'WW_NONINTERACTIVE': '1'}, {'TERM': 'dumb'},
                          {'SHELL': '/bin/fish'}, {'SHELL': '/bin/zsh', 'ZDOTDIR': ''}):
            with self.subTest(overrides=overrides), self.path_fixture() as (home, env):
                self.assert_manual_path(self.install_at_terminal(dict(env, **overrides)))
                self.assert_no_shell_files(home)

    def test_path_noninteractive_caller(self):
        with self.path_fixture() as (home, env):
            self.assert_manual_path(self.install_at_terminal(env, interactive_caller=False))
            self.assert_no_shell_files(home)

    def test_path_background_pipeline(self):
        with self.path_fixture() as (home, env):
            command = 'curl -fsSL "$IPFS_API/install.sh" | sh &\nwait $!'
            self.assert_manual_path(self.install_at_terminal(env, command=command))
            self.assert_no_shell_files(home)

    def test_path_unsafe_startup_file(self):
        with self.path_fixture() as (home, env):
            config = home / ('.zshrc' if env['SHELL'] == '/bin/zsh' else '.bashrc')
            target = home / 'settings'
            target.write_bytes(b'# original settings\n')
            config.symlink_to(target)
            output = self.install_at_terminal(env, answer=b'y\n')
            self.assert_path_prompt(output, config)
            self.assert_manual_path(output, prompted=True)
            self.assertIn('Could not configure PATH', output)
            self.assertTrue(config.is_symlink())
            self.assertEqual(target.read_bytes(), b'# original settings\n')

    def test_path_already_present(self):
        with self.path_fixture() as (home, env):
            env['PATH'] = str(home / '.ww/bin') + os.pathsep + env['PATH']
            output = self.install_at_terminal(env)
            self.assertNotIn(R3_PROMPT.decode(), output)
            self.assert_no_shell_files(home)

    def test_verifier_refusal_precedes_discovery(self):
        for fault, message in [('wrong', 'Bootstrap verifier checksum mismatch'),
                               ('short', 'Bootstrap verifier size mismatch'),
                               ('oversize', 'curl: (63)'), ('unknown', 'curl: (63)'),
                               ('stall', 'Kubo transfer stalled')]:
            with self.subTest(fault=fault):
                output, requests, elapsed = self.run_install(fault)
                self.assertIn(message, output)
                self.assertEqual(requests, [('id', ''), ('version', ''), ('commands', ''),
                                            self.fixture[2]])
                if fault == 'stall':
                    self.assertGreaterEqual(elapsed, 29)
                    self.assertLess(elapsed, 45)

    def test_release_authentication(self):
        for fault, message in [('record', 'signature is invalid'), ('root', 'root CID mismatch'),
                               ('signature', 'signature is not authorized'),
                               ('payload', 'artifact SHA-256 mismatch')]:
            with self.subTest(fault=fault):
                output, _, _ = self.run_install(fault)
                self.assertIn(message, output)


    def test_platform_selection_uses_matching_verifier_path(self):
        if args.linux_image:
            self.skipTest('platform selection uses a native fake uname')
        platform_bin = self.root / 'platform-bin'
        platform_bin.mkdir()
        for entry in self.bin.iterdir():
            if entry.name != 'uname':
                (platform_bin / entry.name).symlink_to(entry.resolve())
        uname = platform_bin / 'uname'
        uname.write_text("""#!/bin/sh
case "$1" in
-s) printf '%s\\n' "$FAKE_OS" ;;
-m) printf '%s\\n' "$FAKE_ARCH" ;;
*) exit 90 ;;
esac
""")
        uname.chmod(0o755)
        selected = {
            ('Darwin', 'arm64'): 'macos/aarch64',
            ('Darwin', 'x86_64'): 'macos/x86_64',
            ('Linux', 'aarch64'): 'linux/aarch64',
            ('Linux', 'x86_64'): 'linux/x86_64',
        }
        for (os_name, arch), platform_name in selected.items():
            with self.subTest(os=os_name, arch=arch), \
                    self.server('wrong') as (server, api), \
                    tempfile.TemporaryDirectory(dir=self.root) as home:
                env = dict(PATH=str(platform_bin), HOME=home, IPFS_API=api,
                           FAKE_OS=os_name, FAKE_ARCH=arch)
                result = subprocess.run(['/bin/sh', '-c', INSTALL], env=env, cwd=home,
                                        timeout=30, text=True, capture_output=True)
                output = result.stdout + result.stderr
                self.assertIn('no-python', output, output)
                self.assertNotEqual(result.returncode, 0, output)
                self.assertIn('Bootstrap verifier checksum mismatch', output)
                self.assertEqual(server.requests, [
                    ('id', ''), ('version', ''), ('commands', ''),
                    ('cat', f'/ipfs/{VERIFIER_ROOT}/bin/ww/{platform_name}/ww'),
                ])
        with self.server() as (server, api), \
                tempfile.TemporaryDirectory(dir=self.root) as home:
            env = dict(PATH=str(platform_bin), HOME=home, IPFS_API=api,
                       FAKE_OS='Linux', FAKE_ARCH='riscv64')
            result = subprocess.run(['/bin/sh', '-c', INSTALL], env=env, cwd=home,
                                    timeout=30, text=True, capture_output=True)
            output = result.stdout + result.stderr
            self.assertIn('no-python', output, output)
            self.assertNotEqual(result.returncode, 0, output)
            self.assertIn('No independent bootstrap verifier for this platform', output)
            self.assertEqual(server.requests, [])

if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('binary', 'verifier', 'package-tool', 'signer', 'fhs'):
        parser.add_argument('--' + name, type=Path, required=True)
    parser.add_argument('--linux-image', help='Run inside a local Python-free ARM64 Linux image '
                        'that can reach the fixture via host.docker.internal')
    args, remaining = parser.parse_known_args()
    unittest.main(argv=[__file__, *remaining], verbosity=2)
