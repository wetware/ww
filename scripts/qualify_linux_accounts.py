#!/usr/bin/env python3
"""Qualify clean Linux accounts and native service lifecycle in a disposable VM.

The host side builds disposable signed schema-2 fixtures (ephemeral keys only),
creates or reuses a disposable OrbStack Linux systemd machine, and runs the
inside-VM qualification as root with isolated HOME directories and accounts.
The inside side exercises real PTY consent and PATH persistence, installed
owner admission and welcome execution, systemd service replacement and
rollback, and cross-account Wasmtime cache isolation. It never touches the
operator's ~/.ww or registers services on the host.
"""
import argparse
import base64
import contextlib
import errno
import fcntl
import hashlib
import json
import os
from pathlib import Path
import platform
import pty
import pwd
import re
import select
import shutil
import signal
import socket
import stat
import struct
import subprocess
import sys
import tempfile
import termios
import threading
import time
import traceback
import urllib.error
import urllib.parse
import urllib.request
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

sys.dont_write_bytecode = True
REPO = Path(__file__).resolve().parents[1]
TARGET = 'aarch64-unknown-linux-gnu'
PLATFORM_PATH = 'linux/aarch64'
ELF_MACHINE_AARCH64 = 183
PROMPT = b'Add Wetware to your shell PATH? [Y/n] '
PATH_LINE = 'case ":$PATH:" in *":$HOME/.ww/bin:"*) ;; *) export PATH="$HOME/.ww/bin:$PATH" ;; esac # Wetware PATH'
MAX_OUTPUT = 4000


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def sha256_bytes(data):
    return hashlib.sha256(data).hexdigest()


def sha256_path(path):
    with Path(path).open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def truncate(text, limit=MAX_OUTPUT):
    text = str(text)
    return text if len(text) <= limit else text[:limit] + '\n...[truncated]'


def write_json(path, value):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, indent=2) + '\n')


# ---------------------------------------------------------------------------
# Host-side disposable fixture preparation
# ---------------------------------------------------------------------------

def validate_linux_binary(path):
    info = Path(path).stat()
    require(stat.S_ISREG(info.st_mode), f'Host binary is not a regular file: {path}')
    data = Path(path).read_bytes()
    require(len(data) >= 64 and data[:4] == b'\x7fELF' and data[4] == 2 and data[5] == 1
            and int.from_bytes(data[18:20], 'little') == ELF_MACHINE_AARCH64,
            'Host binary must be a GNU ARM64 ELF executable')
    return data


@contextlib.contextmanager
def kubo_channel(ipfs, root):
    """Create one ephemeral IPNS channel with a real local Kubo daemon."""
    ipfs = Path(ipfs) if ipfs else Path(shutil.which('ipfs') or '')
    require(ipfs.is_file() and os.access(ipfs, os.X_OK), 'Kubo CLI ipfs is unavailable')
    root.mkdir(mode=0o700)
    env = dict(os.environ, IPFS_PATH=str(root))
    subprocess.run([str(ipfs), 'init', '--profile=test'], env=env, check=True,
                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=30)
    config = json.loads((root / 'config').read_text())
    config['Addresses']['API'] = '/ip4/127.0.0.1/tcp/0'
    config['Addresses']['Gateway'] = '/ip4/127.0.0.1/tcp/0'
    config['Addresses']['Swarm'] = ['/ip4/127.0.0.1/tcp/0']
    config['Gateway']['ExposeRoutingAPI'] = True
    config['Bootstrap'] = []
    config['Discovery']['MDNS']['Enabled'] = False
    (root / 'config').write_text(json.dumps(config))
    with (root / 'log').open('w') as log:
        daemon = subprocess.Popen([str(ipfs), 'daemon'], env=env, stdout=log,
                                  stderr=subprocess.STDOUT)
        try:
            for _ in range(200):
                if daemon.poll() is not None:
                    raise RuntimeError('Kubo exited: ' + (root / 'log').read_text())
                if (root / 'api').exists():
                    ready = subprocess.run([str(ipfs), 'id'], env=env, stdout=subprocess.DEVNULL,
                                           stderr=subprocess.DEVNULL, timeout=5)
                    if ready.returncode == 0:
                        break
                time.sleep(0.1)
            else:
                raise RuntimeError('Kubo startup timed out')
            name = subprocess.check_output(
                [str(ipfs), 'key', 'gen', '--type=ed25519', 'fixture-channel'],
                env=env, text=True, timeout=30).strip()
            require(name.startswith('k51'), f'unexpected fixture IPNS name {name!r}')
            api_path = (root / 'api').read_text().strip()
            port = int(re.search(r'/tcp/(\d+)', api_path).group(1))

            def publish(release_root):
                subprocess.run(
                    [str(ipfs), 'name', 'publish', '--resolve=false', '--allow-offline',
                     '--key=fixture-channel', '--quieter', '/ipfs/' + release_root],
                    env=env, check=True, stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL, timeout=30)
                url = (f'http://127.0.0.1:{port}/api/v0/name/get?arg='
                       f'{urllib.parse.quote(name)}')
                request = urllib.request.Request(url, method='POST')
                return urllib.request.urlopen(request, timeout=15).read()

            yield name, publish
        finally:
            daemon.terminate()
            try:
                daemon.wait(timeout=10)
            except subprocess.TimeoutExpired:
                daemon.kill()
                daemon.wait()


def render_preview(template, channel, trusted_key, verifier_root, verifier_size, verifier_sha):
    script = template.read_text()
    script = script.replace('@CHANNEL@', channel)
    script = script.replace('@KEY@', trusted_key)
    script = script.replace('@ROOT@', verifier_root)
    for prefix in ('MAC', 'MAC_X86', 'LINUX', 'LINUX_X86'):
        script = script.replace('@' + prefix + '_SIZE@', str(verifier_size))
        script = script.replace('@' + prefix + '_SHA@', verifier_sha)
    require(not re.search(r'@[A-Z][A-Z0-9_]*@', script), 'preview installer template has unreplaced values')
    return script


def build_host_fixture(args, output):
    sys.path.insert(0, str(REPO / 'tests'))
    from release_auth_fixture import (cid_text, generate_key, package_file_cid,
                                      package_release, write_fixture_inventory)

    output.mkdir(parents=True)
    fixture = output / 'fixture'
    fixture.mkdir()
    (fixture / 'const').mkdir()
    (fixture / 'tools').mkdir()
    binary_a = validate_linux_binary(args.binary)
    binary_b = binary_a + b'\n# wetware disposable fixture B\n'
    (fixture / 'ww-a').write_bytes(binary_a)
    (fixture / 'ww-b').write_bytes(binary_b)
    (fixture / 'ww-a').chmod(0o755)

    fhs = args.fhs.resolve(strict=True)
    fhs_files = {path.relative_to(fhs).as_posix(): sha256_path(path)
                 for path in sorted(fhs.rglob('*')) if path.is_file()}
    for required in ('boot/kernel.wasm', 'boot/auth.wasm', 'bin/status.wasm', 'bin/welcome.wasm'):
        require(required in fhs_files, f'fixture FHS lacks {required}')

    private_a, keys_a = generate_key(fixture / 'keys-a')
    private_b, keys_b = generate_key(fixture / 'keys-b')
    template = REPO / 'scripts/install-preview.sh'
    verifier_root = cid_text(b'ww-clean-account-verifier')
    routes = {}

    def const_route(name, data):
        path = fixture / 'const' / name
        path.write_bytes(data)
        return path

    def add_route(op, arg, path):
        relative = str(Path(path).relative_to(fixture))
        key = (op, arg)
        if key in routes:
            if routes[key] == relative:
                return
            previous = fixture / routes[key]
            if previous.stat().st_size == Path(path).stat().st_size and sha256_path(previous) == sha256_path(path):
                return
            raise RuntimeError(f'conflicting fixture route {op} {arg}')
        routes[key] = relative

    with kubo_channel(args.ipfs, output / 'kubo') as (channel, publish):
        def package(label, binary, private, trusted):
            tree = fixture / 'trees' / label
            spool = fixture / 'spools' / label
            (tree / 'bin/ww/linux/aarch64').mkdir(parents=True)
            (tree / 'bin/ww/linux/aarch64/ww').write_bytes(binary)
            (tree / 'bin/ww/linux/aarch64/ww').chmod(0o755)
            shutil.copytree(fhs, tree / 'fhs')
            result = package_release(args.package_tool, tree, spool, private, trusted,
                                     [TARGET], channel_name=channel)
            return result, tree, spool

        package_a, tree_a, spool_a = package('a', binary_a, private_a, keys_a)
        package_b, tree_b, spool_b = package('b', binary_b, private_b, keys_b)
        record = publish(package_a['root'])
    private_a.unlink()
    private_b.unlink()
    (fixture / 'ipns-record').write_bytes(record)

    add_route('swarm/peers', '', const_route('swarm-peers.json', b'{"Peers":[]}'))
    add_route('name/get', channel, fixture / 'ipns-record')
    add_route('cat', f'/ipfs/{verifier_root}/bin/ww/{PLATFORM_PATH}/ww', fixture / 'ww-a')
    add_route('id', '', const_route('id.json',
        b'{"ID":"12D3KooWPvhLvebDbQgetrmadped9WwkkSBu7fmtKNqVXgqhVr19","Addresses":[]}'))
    add_route('version', '', const_route('version.json', b'{"Version":"0.43.2"}'))
    add_route('commands', '', const_route('commands.json',
        b'{"Name":"ipfs","Subcommands":[{"Name":"name","Subcommands":['
        b'{"Name":"get","Subcommands":[],"Options":[]},'
        b'{"Name":"inspect","Subcommands":[],"Options":[]}]},'
        b'{"Name":"block","Subcommands":[],"Options":[]},'
        b'{"Name":"cat","Subcommands":[],"Options":[]}]}'))
    add_route('pin/ls', '', const_route('pin-ls.json', b'{"Keys":{}}'))
    add_route('pin/add', '', const_route('pin-add.json', b'{"Pins":[]}'))
    add_route('pin/rm', '', const_route('pin-rm.json', b'{"Pins":[]}'))

    for label, package, tree, spool in (
            ('a', package_a, tree_a, spool_a), ('b', package_b, tree_b, spool_b)):
        root = package['root']
        tree_files = [path for path in sorted(tree.rglob('*')) if path.is_file()]
        for path in tree_files:
            relative = path.relative_to(tree).as_posix()
            add_route('cat', f'/ipfs/{root}/{relative}', path)
            if relative.startswith(('bin/', 'fhs/')):
                file_cid = package_file_cid(spool, root, relative)
                add_route('cat', '/ipfs/' + file_cid, path)
        for block in sorted((spool / 'blocks').iterdir()):
            require(block.is_file(), f'non-regular package block {block}')
            add_route('block/get', block.name, block)

    script = render_preview(template, channel, keys_a.read_text().strip(),
                            verifier_root, len(binary_a), sha256_bytes(binary_a))
    install_script = fixture / 'install.sh'
    install_script.write_text(script)
    install_script.chmod(0o755)

    linux_ipfs = None
    if args.linux_ipfs:
        linux_ipfs_path = Path(args.linux_ipfs).resolve(strict=True)
        data = linux_ipfs_path.read_bytes()
        require(data[:4] == b'\x7fELF' and data[4] == 2 and data[5] == 1
                and int.from_bytes(data[18:20], 'little') == ELF_MACHINE_AARCH64,
                '--linux-ipfs must be a GNU ARM64 ELF executable')
        target = fixture / 'tools/ipfs'
        target.write_bytes(data)
        target.chmod(0o755)
        linux_ipfs = 'tools/ipfs'

    metadata = {
        'version': 1,
        'platform': PLATFORM_PATH,
        'channel': channel,
        'verifier_root': verifier_root,
        'release_a': package_a['root'],
        'release_b': package_b['root'],
        'trusted_keys_a': 'keys-a/trusted-keys',
        'trusted_keys_b': 'keys-b/trusted-keys',
        'binary_a_sha256': sha256_bytes(binary_a),
        'binary_b_sha256': sha256_bytes(binary_b),
        'fhs': fhs_files,
        'linux_ipfs': linux_ipfs,
        'routes': [[op, arg, relative] for (op, arg), relative in sorted(routes.items())],
    }
    write_json(fixture / 'metadata.json', metadata)
    return fixture, metadata


# ---------------------------------------------------------------------------
# Inside-VM qualification
# ---------------------------------------------------------------------------

class FixtureServer(ThreadingHTTPServer):
    daemon_threads = True
    allow_reuse_address = True


def start_fixture_server(fixture, metadata):
    routes = {(op, arg): fixture / relative for op, arg, relative in metadata['routes']}
    script_path = fixture / 'install.sh'
    requests = []

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def reply(self, body, content_type='application/octet-stream'):
            self.send_response(200)
            self.send_header('Content-Type', content_type)
            self.send_header('Content-Length', str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self):
            if self.path == '/install.sh':
                return self.reply(script_path.read_bytes(), 'text/x-shellscript')
            self.send_error(404)

        def do_POST(self):
            parsed = urllib.parse.urlsplit(self.path)
            op = parsed.path.removeprefix('/api/v0/')
            query = urllib.parse.parse_qs(parsed.query)
            arg = query.get('arg', [''])[0]
            key = (op, arg)
            requests.append(key)
            path = routes.get(key)
            if path is None:
                return self.send_error(404, 'unrouted fixture request')
            try:
                body = path.read_bytes()
            except OSError as error:
                return self.send_error(500, str(error))
            self.reply(body)

    server = FixtureServer(('127.0.0.1', 0), Handler)
    thread = threading.Thread(target=server.serve_forever, kwargs={'poll_interval': 0.05}, daemon=True)
    thread.start()
    api = f'http://127.0.0.1:{server.server_port}'
    return server, thread, api, requests


class Account:
    def __init__(self, username, uid, gid, home):
        self.username = username
        self.uid = uid
        self.gid = gid
        self.home = Path(home)
        self.runtime = Path(f'/run/user/{uid}')
        self.bus = f'unix:path={self.runtime}/bus'

    def env(self, tools, extra=None):
        values = {
            'HOME': str(self.home), 'USER': self.username, 'LOGNAME': self.username,
            'SHELL': '/bin/bash', 'LANG': 'C.UTF-8', 'LC_ALL': 'C.UTF-8',
            'XDG_RUNTIME_DIR': str(self.runtime), 'DBUS_SESSION_BUS_ADDRESS': self.bus,
            'PATH': f'{tools}:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin',
            'NO_COLOR': '1',
        }
        if extra:
            values.update(extra)
        return values


class Qualification:
    def __init__(self, fixture, metadata, output):
        self.fixture = Path(fixture)
        self.metadata = metadata
        self.output = Path(output)
        self.report = {'version': 1, 'status': 'RUNNING', 'checks': {}, 'cleanup_errors': []}
        self.work = Path(tempfile.mkdtemp(prefix='wwr3-', dir='/tmp'))
        self.work.chmod(0o755)
        self.home_root = Path('/home') / ('wwr3-' + uuid.uuid4().hex[:12])
        self.tools = self.work / 'tools'
        self.tools.mkdir(mode=0o755)
        self.accounts = []
        self.server = None
        self.server_thread = None
        self.api = None
        self.requests = []
        self.fixture_files = None
        self.kubo_process = None
        self.kubo_log = None
        self.kubo_api = None

    def save(self):
        write_json(self.output, self.report)

    def start(self):
        require(os.geteuid() == 0, 'inside qualification requires root')
        require(platform.system() == 'Linux' and platform.machine() == 'aarch64',
                'inside qualification requires GNU ARM64 Linux')
        require(Path('/proc/1/comm').read_text().strip() == 'systemd',
                'inside qualification requires systemd PID 1')
        self.fixture_files = self.fixture
        shutil.copyfile(self.fixture / 'ww-a', self.tools / 'ww-a')
        (self.tools / 'ww-a').chmod(0o755)
        for label in ('a', 'b'):
            key = self.fixture / self.metadata[f'trusted_keys_{label}']
            target = self.tools / f'keys-{label}'
            shutil.copyfile(key, target)
            target.chmod(0o644)
        require(self.metadata.get('linux_ipfs'),
                'qualification requires a GNU ARM64 Kubo CLI (--linux-ipfs) for Host boot')
        shutil.copyfile(self.fixture / self.metadata['linux_ipfs'], self.tools / 'ipfs')
        (self.tools / 'ipfs').chmod(0o755)
        self.server, self.server_thread, self.api, self.requests = start_fixture_server(
            self.fixture, self.metadata)
        self.kubo_api = self.start_kubo()
        self.report['api'] = self.api
        self.report['kubo_api'] = self.kubo_api
        self.report['environment'] = self.environment()
        self.save()

    def start_kubo(self):
        kubo_home = self.work / 'kubo'
        kubo_home.mkdir(mode=0o700)
        ipfs = str(self.tools / 'ipfs')
        env = dict(os.environ, IPFS_PATH=str(kubo_home))
        subprocess.run([ipfs, 'init', '--profile=test'], env=env, check=True,
                       stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True, timeout=60)
        config = json.loads((kubo_home / 'config').read_text())
        config['Addresses']['API'] = '/ip4/127.0.0.1/tcp/0'
        config['Addresses']['Gateway'] = '/ip4/127.0.0.1/tcp/0'
        config['Addresses']['Swarm'] = ['/ip4/127.0.0.1/tcp/0']
        config['Gateway']['ExposeRoutingAPI'] = True
        config['Bootstrap'] = []
        config['Discovery']['MDNS']['Enabled'] = False
        (kubo_home / 'config').write_text(json.dumps(config))
        self.kubo_log = (self.work / 'kubo.log').open('w')
        self.kubo_process = subprocess.Popen([ipfs, 'daemon', '--offline'], env=env,
                                             stdout=self.kubo_log,
                                             stderr=subprocess.STDOUT)
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline:
            if self.kubo_process.poll() is not None:
                raise RuntimeError('Kubo failed: ' + (self.work / 'kubo.log').read_text())
            if (kubo_home / 'api').exists():
                result = subprocess.run([ipfs, 'id'], env=env, stdout=subprocess.DEVNULL,
                                        stderr=subprocess.DEVNULL, timeout=5)
                if result.returncode == 0:
                    api_path = (kubo_home / 'api').read_text().strip()
                    port = int(re.search(r'/tcp/(\d+)', api_path).group(1))
                    return f'http://127.0.0.1:{port}'
            time.sleep(0.1)
        raise RuntimeError('Kubo startup timed out')

    @staticmethod
    def environment():
        def run(*argv):
            result = subprocess.run(argv, capture_output=True, text=True, timeout=10)
            return (result.stdout + result.stderr).strip().splitlines()[0] if (result.stdout or result.stderr) else ''
        return {
            'kernel': platform.release(),
            'systemd': run('systemctl', '--version'),
            'curl': run('curl', '--version'),
            'openssl': run('openssl', 'version'),
            'python': run('python3', '--version'),
            'os_release': {line.split('=', 1)[0]: line.split('=', 1)[1].strip('"')
                           for line in Path('/etc/os-release').read_text().splitlines()
                           if '=' in line and line.split('=', 1)[0] in ('ID', 'VERSION_ID', 'PRETTY_NAME')},
        }

    def create_account(self, label):
        username = f'wwr3-{uuid.uuid4().hex[:8]}-{label}'
        if not self.home_root.exists():
            self.home_root.mkdir(mode=0o755)
        home = self.home_root / f'home-{label}'
        subprocess.run(['useradd', '--create-home', '--home-dir', str(home),
                        '--shell', '/bin/bash', username], check=True,
                       stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True, timeout=30)
        entry = pwd.getpwnam(username)
        require(entry.pw_uid >= 1000 and Path(entry.pw_dir) == home, 'unexpected fixture account')
        home.chmod(0o700)
        account = Account(username, entry.pw_uid, entry.pw_gid, home)
        self.accounts.append(account)
        return account

    def merged_env(self, account, extra):
        values = {'IPFS_API': self.kubo_api} if self.kubo_api else {}
        if extra:
            values.update(extra)
        return account.env(self.tools, values)

    def run_as(self, account, argv, *, extra=None, timeout=120, check=True, cwd=None):
        env = self.merged_env(account, extra)
        command = ['runuser', '-u', account.username, '--', 'env', '-i']
        command += [f'{key}={value}' for key, value in env.items()]
        command += [str(item) for item in argv]
        result = subprocess.run(command, cwd=str(cwd or account.home), stdin=subprocess.DEVNULL,
                                capture_output=True, text=True, timeout=timeout)
        if check and result.returncode != 0:
            raise RuntimeError(
                f'command failed for {account.username}: {argv}\n'
                f'stdout:\n{truncate(result.stdout)}\nstderr:\n{truncate(result.stderr)}')
        return result

    def run_pty_as(self, account, argv, *, extra=None, prompt=None, answer=None, timeout=120):
        env = self.merged_env(account, extra)
        master, slave = pty.openpty()
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack('HHHH', 24, 120, 0, 0))
        os.chown(slave, account.uid, account.gid)
        os.chmod(slave, 0o600)
        pid = os.fork()
        if pid == 0:
            try:
                os.close(master)
                os.setsid()
                fcntl.ioctl(slave, termios.TIOCSCTTY, 0)
                os.dup2(slave, 0)
                os.dup2(slave, 1)
                os.dup2(slave, 2)
                if slave > 2:
                    os.close(slave)
                os.chdir(account.home)
                os.initgroups(account.username, account.gid)
                os.setgid(account.gid)
                os.setuid(account.uid)
                os.execvpe(str(argv[0]), [str(item) for item in argv], env)
            except BaseException:
                os._exit(127)
        os.close(slave)
        output = bytearray()
        sent = False
        status = None
        deadline = time.monotonic() + timeout
        try:
            while True:
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise TimeoutError(f'PTY command timed out: {argv}\n{truncate(output.decode(errors="replace"))}')
                ready, _, _ = select.select([master], [], [], min(remaining, 0.25))
                if ready:
                    try:
                        data = os.read(master, 65536)
                    except OSError as error:
                        if error.errno == errno.EIO:
                            break
                        raise
                    if not data:
                        break
                    output.extend(data)
                    if prompt is not None and not sent and prompt in output:
                        os.write(master, answer if answer is not None else b'\n')
                        sent = True
            _, waiting = os.waitpid(pid, 0)
            status = os.waitstatus_to_exitcode(waiting)
        finally:
            os.close(master)
            if status is None:
                try:
                    os.killpg(pid, signal.SIGKILL)
                except (ProcessLookupError, PermissionError):
                    try:
                        os.kill(pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                try:
                    os.waitpid(pid, 0)
                except ChildProcessError:
                    pass
        return status, output.decode(errors='replace').replace('\r\n', '\n'), sent

    def start_user_manager(self, account):
        subprocess.run(['systemctl', 'start', f'user@{account.uid}.service'], check=True,
                       stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True, timeout=30)
        deadline = time.monotonic() + 20
        while time.monotonic() < deadline:
            result = subprocess.run(
                ['runuser', '-u', account.username, '--', 'busctl',
                 f'--address={account.bus}', 'call', 'org.freedesktop.DBus',
                 '/org/freedesktop/DBus', 'org.freedesktop.DBus', 'NameHasOwner',
                 's', 'org.freedesktop.systemd1'],
                capture_output=True, text=True, timeout=5)
            if result.returncode == 0 and result.stdout.strip() == 'b true':
                return
            time.sleep(0.1)
        raise RuntimeError(f'user manager did not become ready for {account.username}')

    def systemctl(self, account, *args, check=True, timeout=60):
        return self.run_as(account, ['systemctl', '--user', *args], timeout=timeout, check=check)

    def wait_http(self, port, path, timeout=120, process_account=None):
        url = f'http://127.0.0.1:{port}{path}'
        deadline = time.monotonic() + timeout
        last = None
        while time.monotonic() < deadline:
            try:
                with urllib.request.urlopen(url, timeout=2) as response:
                    body = response.read()
                    if response.status == 200:
                        return body
            except Exception as error:
                last = repr(error)
            time.sleep(0.2)
        raise RuntimeError(f'no HTTP 200 at {url} after {timeout}s: {last}')

    def ready(self, port):
        self.wait_http(port, '/readyz')
        return self.wait_http(port, '/host/id').decode().strip()

    def welcome(self, account, binary, *, flags=(), timeout=180):
        result = self.run_as(account, [str(binary), 'run', *flags, 'welcome'], timeout=timeout)
        require(result.returncode == 0 and 'Welcome to Wetware' in result.stdout,
                f'welcome failed for {account.username}: {truncate(result.stdout)} {truncate(result.stderr)}')
        return result.stdout

    def installed_snapshot(self, account):
        root = account.home / '.ww'
        names = ['identity', 'private-state', 'fhs/boot/kernel.wasm', 'fhs/boot/auth.wasm',
                 'fhs/boot/discovery.wasm', 'fhs/bin/status.wasm', 'fhs/bin/welcome.wasm']
        snapshot = {}
        for name in names:
            path = root / name
            require(path.is_file(), f'missing installed path {path}')
            info = path.stat()
            snapshot[name] = {'sha256': sha256_path(path), 'mode': stat.S_IMODE(info.st_mode),
                              'uid': info.st_uid, 'gid': info.st_gid}
        unit = account.home / '.config/systemd/user/ww.service'
        if unit.exists():
            info = unit.stat()
            snapshot['unit'] = {'sha256': sha256_path(unit), 'mode': stat.S_IMODE(info.st_mode),
                                'uid': info.st_uid, 'gid': info.st_gid, 'ino': info.st_ino}
        return snapshot

    def check_fhs(self, account):
        root = account.home / '.ww/fhs'
        actual = {path.relative_to(root).as_posix(): sha256_path(path)
                  for path in sorted(root.rglob('*')) if path.is_file()}
        require(actual == self.metadata['fhs'], 'installed FHS differs from signed fixture inventory')

    def cache_summary(self, account):
        root = account.home / '.ww'
        cache = root / '.ww-wasmtime-v1'
        for path in (root, cache):
            info = path.stat()
            require(stat.S_ISDIR(info.st_mode) and info.st_uid == account.uid
                    and stat.S_IMODE(info.st_mode) == 0o700,
                    f'unexpected private cache ancestor {path}: {stat.S_IMODE(info.st_mode):o} uid={info.st_uid}')
        files = sorted(path for path in cache.rglob('*') if path.is_file())
        require(files, f'no cached components under {cache}')
        for path in files:
            info = path.stat()
            require(info.st_uid == account.uid, f'foreign cache entry {path}')
            require(info.st_nlink == 1, f'hardlinked cache entry {path}')
        return {
            'root': str(cache),
            'root_mode': stat.S_IMODE(root.stat().st_mode),
            'cache_mode': stat.S_IMODE(cache.stat().st_mode),
            'file_count': len(files),
            'files': [{'path': str(path.relative_to(cache)), 'size': path.stat().st_size,
                       'mode': f'{stat.S_IMODE(path.stat().st_mode):o}',
                       'uid': path.stat().st_uid} for path in files[:12]],
            'total_bytes': sum(path.stat().st_size for path in files),
        }

    def exercise_pty(self, account):
        bashrc = account.home / '.bashrc'
        before = bashrc.read_bytes() if bashrc.exists() else None
        before_info = bashrc.stat() if bashrc.exists() else None
        command = 'cd "$HOME" && curl -fsSL "$IPFS_API/install.sh" | sh'
        status, output, prompted = self.run_pty_as(
            account, ['/bin/bash', '--noprofile', '--norc', '-ic', command],
            extra={'IPFS_API': self.api, 'TERM': 'xterm'}, prompt=PROMPT,
            answer=b'\n', timeout=180)
        require(status == 0, f'preview installer exited {status}\n{truncate(output)}')
        require(prompted, f'PATH prompt not observed\n{truncate(output)}')
        require('Wetware installed successfully!' in output, f'install success message missing\n{truncate(output)}')
        require('Open a new terminal' in output, f'PATH acceptance message missing\n{truncate(output)}')
        after = bashrc.read_bytes()
        if before is not None:
            require(after.startswith(before), 'existing .bashrc bytes changed')
            require(after == before + (b'' if before.endswith(b'\n') else b'\n') + PATH_LINE.encode() + b'\n',
                    'unexpected .bashrc PATH addition')
            info = bashrc.stat()
            require((info.st_ino, info.st_uid, info.st_gid, stat.S_IMODE(info.st_mode))
                    == (before_info.st_ino, before_info.st_uid, before_info.st_gid,
                        stat.S_IMODE(before_info.st_mode)),
                    'existing .bashrc ownership, inode or mode changed')
        else:
            require(after == PATH_LINE.encode() + b'\n', 'unexpected new .bashrc content')
            require(stat.S_IMODE(bashrc.stat().st_mode) == 0o600, 'new .bashrc is not private')
        require(bashrc.stat().st_uid == account.uid, 'wrong .bashrc owner')
        require(b'WW_PATH' not in after, 'PATH setup modified WW_PATH')
        root = account.home / '.ww'
        for name in ('command-recipient', 'command-identity', 'command-host', 'welcome-grant.json'):
            require(not (root / name).exists(), f'installer created legacy {name}')
        identity = root / 'identity'
        require(identity.is_file() and stat.S_IMODE(identity.stat().st_mode) == 0o600
                and identity.stat().st_uid == account.uid, 'new identity is not private')
        require((root / 'bin/ww').is_file() and sha256_path(root / 'bin/ww') == self.metadata['binary_a_sha256'],
                'installed executable differs from fixture A')
        self.check_fhs(account)
        require(not (account.home / '.config/systemd/user/ww.service').exists(),
                'fresh install unexpectedly registered a service')
        require(not (root / 'etc/ns/ww').exists(), 'fresh install unexpectedly configured a namespace')

        status, output, _ = self.run_pty_as(
            account, ['/bin/bash', '-ic', 'command -v ww && ww --version'],
            extra={'TERM': 'xterm'}, timeout=60)
        require(status == 0, f'new terminal could not resolve ww: {truncate(output)}')
        require(str(root / 'bin/ww') in output, f'new terminal resolved wrong ww: {truncate(output)}')
        require('ww ' in output, f'new terminal version output missing: {truncate(output)}')
        self.report['checks']['clean_install_pty'] = {
            'prompt': PROMPT.decode().strip(),
            'accepted_with_complete_line': True,
            'startup_file': str(bashrc),
            'startup_file_existed': before is not None,
            'startup_file_mode': f'{stat.S_IMODE(bashrc.stat().st_mode):o}',
            'startup_file_owner': bashrc.stat().st_uid,
            'path_line_persisted': PATH_LINE in after.decode(),
            'new_terminal_path': str(root / 'bin/ww'),
            'new_terminal_version_exit': 0,
            'identity_mode': f'{stat.S_IMODE(identity.stat().st_mode):o}',
            'fhs_matches_fixture': True,
            'legacy_files_absent': True,
            'service_registered': False,
        }
        self.save()

    def exercise_service_lifecycle(self, account):
        binary = account.home / '.ww/bin/ww'
        root = account.home / '.ww'
        marker = root / 'private-state'
        marker.write_bytes(os.urandom(32))
        self.run_as(account, [str(binary), 'daemon', 'install', '--executor-threads', '2',
                              '--listen', '/ip4/127.0.0.1/tcp/2025',
                              '--with-http-admin', '127.0.0.1:2026',
                              '--ipfs-url', self.kubo_api, '--json'])
        unit = account.home / '.config/systemd/user/ww.service'
        require(unit.is_file(), 'daemon install did not create ww.service')
        self.systemctl(account, 'daemon-reload')
        self.systemctl(account, 'enable', 'ww.service')
        require(self.systemctl(account, 'is-enabled', 'ww.service').stdout.strip() == 'enabled',
                'service enablement did not stick')
        self.systemctl(account, 'start', 'ww.service', timeout=120)
        try:
            peer = self.ready(2026)
        except Exception as error:
            status = self.run_as(account, ['systemctl', '--user', 'status', 'ww.service', '--no-pager'],
                                 check=False, timeout=30)
            journal = self.run_as(account, ['journalctl', '--user', '-u', 'ww.service',
                                            '--no-pager', '-n', '120'], check=False, timeout=30)
            raise RuntimeError(
                f'{error}\nrequests={self.requests[-40:]}\n'
                f'status:\n{truncate(status.stdout + status.stderr)}\n'
                f'journal:\n{truncate(journal.stdout + journal.stderr)}')
        require(self.systemctl(account, 'is-active', 'ww.service').stdout.strip() == 'active',
                'service is not active after start')
        self.welcome(account, binary)
        cache_a = self.cache_summary(account)
        snapshot_a = self.installed_snapshot(account)
        baseline = {
            'peer_id': peer,
            'initial_binary_sha256': sha256_path(binary),
            'initial_release': self.metadata['release_a'],
            'unit_sha256': snapshot_a['unit']['sha256'],
            'enablement': 'enabled',
            'cache': cache_a,
        }
        self.report['checks']['service_install_baseline'] = baseline
        self.save()

        upgrade = self.run_as(
            account, [str(binary), 'upgrade', '--release', self.metadata['release_b'],
                      '--ipfs-url', self.api, '--trusted-release-keys', str(self.tools / 'keys-b'),
                      '--timeout-secs', '180', '--json'], timeout=240)
        require(upgrade.returncode == 0, f'upgrade failed: {truncate(upgrade.stderr)}')
        require(sha256_path(binary) == self.metadata['binary_b_sha256'], 'upgrade did not install fixture B bytes')
        self.ready(2026)
        require(self.systemctl(account, 'is-active', 'ww.service').stdout.strip() == 'active',
                'service not active after upgrade')
        require(self.systemctl(account, 'is-enabled', 'ww.service').stdout.strip() == 'enabled',
                'enablement changed after upgrade')
        self.welcome(account, binary)
        snapshot_b = self.installed_snapshot(account)
        require(snapshot_b == snapshot_a, 'upgrade changed preserved identity, policy, FHS, private state or unit')
        locator = json.loads((root / 'installed-release.json').read_text())
        require(locator.get('release') == self.metadata['release_b'], 'upgrade locator differs')
        self.report['checks']['service_replace'] = {
            'from_sha256': self.metadata['binary_a_sha256'],
            'to_sha256': self.metadata['binary_b_sha256'],
            'service_active': True,
            'readiness': 'ready',
            'welcome_exit': 0,
            'identity_policy_fhs_private_unit_preserved': True,
            'enablement_preserved': True,
            'release_locator': locator.get('release'),
        }
        self.save()

        rollback = self.run_as(
            account, [str(binary), 'upgrade', '--rollback', '--timeout-secs', '180', '--json'],
            timeout=240)
        require(rollback.returncode == 0, f'rollback failed: {truncate(rollback.stderr)}')
        require(sha256_path(binary) == self.metadata['binary_a_sha256'],
                'rollback did not restore fixture A bytes')
        self.ready(2026)
        require(self.systemctl(account, 'is-active', 'ww.service').stdout.strip() == 'active',
                'service not active after rollback')
        require(self.systemctl(account, 'is-enabled', 'ww.service').stdout.strip() == 'enabled',
                'enablement changed after rollback')
        self.welcome(account, binary)
        snapshot_r = self.installed_snapshot(account)
        require(snapshot_r == snapshot_a, 'rollback changed preserved identity, policy, FHS, private state or unit')
        self.report['checks']['rollback'] = {
            'from_sha256': self.metadata['binary_b_sha256'],
            'to_sha256': self.metadata['binary_a_sha256'],
            'service_active': True,
            'readiness': 'ready',
            'welcome_exit': 0,
            'identity_policy_fhs_private_unit_preserved': True,
            'enablement_preserved': True,
        }
        self.save()
        return binary, cache_a, snapshot_a

    def exercise_second_account(self, account_a, cache_a, baseline):
        account_b = self.create_account('b')
        self.start_user_manager(account_b)
        binary_b = account_b.home / '.ww/bin/ww'
        result = self.run_as(account_b, [str(self.tools / 'ww-a'), 'install',
                                         '--release', self.metadata['release_a'],
                                         '--ipfs-url', self.api,
                                         '--trusted-release-keys', str(self.tools / 'keys-a'),
                                         '--json'], timeout=180)
        require(result.returncode == 0, f'second account install failed: {truncate(result.stderr)}')
        require(binary_b.is_file(), 'second account has no installed executable')
        self.run_as(account_b, [str(binary_b), 'daemon', 'install', '--executor-threads', '2',
                                '--listen', '/ip4/127.0.0.1/tcp/2125',
                                '--with-http-admin', '127.0.0.1:2027',
                                '--ipfs-url', self.kubo_api, '--json'])
        self.systemctl(account_b, 'daemon-reload')
        self.systemctl(account_b, 'start', 'ww.service', timeout=120)
        peer_b = self.ready(2027)
        host = f'/ip4/127.0.0.1/tcp/2125/p2p/{peer_b}'
        self.run_as(account_b, [str(binary_b), 'run', '--host', host, 'welcome'], timeout=180)
        cache_b = self.cache_summary(account_b)
        require(cache_a['root'] != cache_b['root'], 'two accounts share a cache path')
        self.ready(2026)
        require(self.systemctl(account_a, 'is-active', 'ww.service').stdout.strip() == 'active',
                'first account service stopped before isolation check')

        a_file = Path(cache_a['root']) / cache_a['files'][0]['path']
        deny = self.run_as(account_b, ['python3', '-c',
            'import pathlib,sys; pathlib.Path(sys.argv[1]).read_bytes()', str(a_file)],
            check=False, timeout=30)
        require(deny.returncode != 0 and 'Permission denied' in deny.stderr,
                f'second account read first account cache: {truncate(deny.stdout)} {truncate(deny.stderr)}')
        allow = self.run_as(account_a, ['python3', '-c',
            'import pathlib,sys; pathlib.Path(sys.argv[1]).read_bytes()', str(a_file)],
            timeout=30)
        require(allow.returncode == 0, 'first account could not read its own cache')

        cache_dir = Path(cache_a['root'])
        recreated = cache_dir / 'recreated-cache-entry'
        recreated.write_bytes(b'recreated cache entry bytes\n')
        recreated.chmod(0o644)
        os.chown(recreated, account_a.uid, account_a.gid)
        os.chown(recreated.parent, account_a.uid, account_a.gid)
        deny_recreated = self.run_as(account_b, ['python3', '-c',
            'import pathlib,sys; pathlib.Path(sys.argv[1]).read_bytes()', str(recreated)],
            check=False, timeout=30)
        require(deny_recreated.returncode != 0 and 'Permission denied' in deny_recreated.stderr,
                'second account read recreated cache entry')
        allow_recreated = self.run_as(account_a, ['python3', '-c',
            'import pathlib,sys; pathlib.Path(sys.argv[1]).read_bytes()', str(recreated)],
            timeout=30)
        require(allow_recreated.returncode == 0, 'first account could not read recreated cache entry')
        self.ready(2026)
        self.welcome(account_a, account_a.home / '.ww/bin/ww')
        require(self.systemctl(account_a, 'is-active', 'ww.service').stdout.strip() == 'active',
                'first account service failed after cache recreation check')

        self.report['checks']['cache_isolation'] = {
            'account_a_cache': cache_a,
            'account_b_cache': cache_b,
            'separate_paths': True,
            'account_b_read_first_cache_denied': True,
            'account_a_own_cache_readable': True,
            'recreated_entry_mode': '644',
            'account_b_read_recreated_entry_denied': True,
            'first_host_ready_during_recreation_check': True,
            'welcome_after_recreation_exit': 0,
            'first_host_still_ready': True,
        }
        self.save()
        return cache_b

    def quiesce(self, account):
        killed = []
        deadline = time.monotonic() + 20
        while time.monotonic() < deadline:
            found = False
            for path in Path('/proc').iterdir():
                if not path.name.isdigit():
                    continue
                try:
                    status = (path / 'status').read_text()
                    uids = next(line for line in status.splitlines() if line.startswith('Uid:')).split()[1:]
                    if any(int(uid) == account.uid for uid in uids):
                        found = True
                        os.kill(int(path.name), signal.SIGKILL)
                        killed.append(int(path.name))
                except (FileNotFoundError, ProcessLookupError, PermissionError, StopIteration):
                    continue
            if not found:
                return killed
            time.sleep(0.1)
        raise RuntimeError(f'account {account.username} retained processes')

    def cleanup(self):
        errors = []
        for account in reversed(self.accounts):
            try:
                self.systemctl(account, 'stop', 'ww.service', check=False, timeout=30)
            except Exception as error:
                errors.append(f'stop {account.username}: {error}')
        for account in reversed(self.accounts):
            try:
                subprocess.run(['systemctl', 'stop', f'user@{account.uid}.service'], check=False,
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=30)
                self.quiesce(account)
                subprocess.run(['userdel', account.username], check=True,
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=30)
            except Exception as error:
                errors.append(f'remove {account.username}: {error}')
        if self.kubo_process is not None:
            try:
                self.kubo_process.terminate()
                try:
                    self.kubo_process.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    self.kubo_process.kill()
                    self.kubo_process.wait()
                if self.kubo_log is not None:
                    self.kubo_log.close()
            except Exception as error:
                errors.append(f'Kubo shutdown: {error}')
        if self.server is not None:
            try:
                self.server.shutdown()
                self.server.server_close()
                self.server_thread.join(timeout=5)
            except Exception as error:
                errors.append(f'fixture server shutdown: {error}')
        for path in (self.work, self.home_root):
            try:
                if path.exists():
                    shutil.rmtree(path)
            except Exception as error:
                errors.append(f'cleanup {path}: {error}')
        self.report['cleanup_errors'] = errors
        if errors:
            self.report['status'] = 'FAILED'
        self.save()

    def run(self):
        try:
            self.start()
            account_a = self.create_account('a')
            self.exercise_pty(account_a)
            self.start_user_manager(account_a)
            binary, cache_a, snapshot_a = self.exercise_service_lifecycle(account_a)
            self.exercise_second_account(account_a, cache_a, snapshot_a)
            self.report['status'] = 'PASS'
        except BaseException as error:
            self.report['status'] = 'FAILED'
            self.report['error'] = str(error)
            self.report['traceback'] = traceback.format_exc(limit=8)
        finally:
            self.cleanup()
        return 0 if self.report['status'] == 'PASS' else 1


def inside_main(fixture, output):
    metadata = json.loads((Path(fixture) / 'metadata.json').read_text())
    qualification = Qualification(fixture, metadata, output)
    return qualification.run()


# ---------------------------------------------------------------------------
# Host-side OrbStack orchestration
# ---------------------------------------------------------------------------

def orb(*args, check=True, timeout=900, capture=True):
    command = ['orb', *[str(item) for item in args]]
    return subprocess.run(command, check=check, timeout=timeout,
                          capture_output=capture, text=True)


def orb_run(machine, *args, check=True, timeout=900, capture=True):
    return orb('run', '-m', machine, '--', *args, check=check,
               timeout=timeout, capture=capture)


def remote_shared(path):
    return Path('/mnt/mac') / str(Path(path).resolve()).lstrip('/')


def host_main(args):
    require(args.binary and args.fhs and args.package_tool,
            'host mode requires --binary, --fhs and --package-tool')
    require(shutil.which('orb'), 'host mode requires the orb CLI for a disposable Linux machine')
    output = Path(args.output).resolve() if args.output else REPO / '.context/tmp' / (
        'linux-clean-accounts-' + time.strftime('%Y%m%d-%H%M%S'))
    require(not output.exists(), f'output directory already exists: {output}')
    fixture, metadata = build_host_fixture(args, output)
    machine = args.machine
    created = False
    if not machine:
        machine = 'ww-r3-' + uuid.uuid4().hex[:8]
        result = orb('create', '-a', 'arm64', '--memory', '4G', '--cpus', '4',
                     '--disk', '20G', 'debian:trixie', machine, timeout=300)
        (output / 'orb-create.log').write_text((result.stdout or '') + (result.stderr or ''))
        created = True
    remote_report = f'/tmp/wwr3-{uuid.uuid4().hex[:12]}-report.json'
    try:
        probe = orb_run(machine, 'sh', '-c',
                        'command -v python3 && command -v openssl && command -v curl',
                        check=False, timeout=60)
        if probe.returncode != 0:
            orb_run(machine, 'sudo', 'sh', '-c',
                    'apt-get update -qq && DEBIAN_FRONTEND=noninteractive '
                    'apt-get install -y -qq --no-install-recommends python3 openssl '
                    'curl ca-certificates util-linux procps', timeout=600)
        script = Path(__file__).resolve()
        shared_script = remote_shared(script)
        shared_fixture = remote_shared(fixture)
        check = orb_run(machine, 'sudo', 'test', '-f', str(shared_script), check=False, timeout=60)
        require(check.returncode == 0,
                f'disposable machine cannot read shared path {shared_script}; '
                'OrbStack /mnt/mac file sharing is required')
        result = orb_run(
            machine, 'sudo', 'env', 'PYTHONDONTWRITEBYTECODE=1', 'python3', '-B',
            str(shared_script), '--inside-vm', '--fixture', str(shared_fixture),
            '--output', remote_report, check=False, timeout=1800)
        (output / 'remote.log').write_text(
            (result.stdout or '') + '\n--- stderr ---\n' + (result.stderr or ''))
        report_result = orb_run(machine, 'sudo', 'cat', remote_report,
                                check=False, timeout=60)
        if report_result.returncode == 0:
            write_json(output / 'report.json', json.loads(report_result.stdout))
            orb_run(machine, 'sudo', 'rm', '-f', remote_report, check=False, timeout=60)
        report = json.loads((output / 'report.json').read_text()) if (output / 'report.json').exists() else {
            'status': 'FAILED', 'error': f'remote qualification exited {result.returncode} without report'}
        print(json.dumps({'status': report.get('status'), 'report': str(output / 'report.json'),
                          'machine': machine, 'created_machine': created,
                          'remote_exit': result.returncode}, indent=2))
        return 0 if report.get('status') == 'PASS' else 1
    finally:
        if created and not args.keep_machine:
            orb('delete', '-f', machine, check=False, timeout=300)


def parse_args(argv):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--inside-vm', action='store_true', help=argparse.SUPPRESS)
    parser.add_argument('--fixture', type=Path, help=argparse.SUPPRESS)
    parser.add_argument('--binary', type=Path, help='GNU ARM64 Linux ww executable')
    parser.add_argument('--fhs', type=Path, help='Built FHS directory')
    parser.add_argument('--package-tool', type=Path, help='Disposable release package tool')
    parser.add_argument('--ipfs', type=Path, default=Path(shutil.which('ipfs') or ''),
                        help='Kubo CLI used to generate the disposable IPNS record')
    parser.add_argument('--linux-ipfs', type=Path,
                        help='Optional GNU ARM64 Kubo CLI installed in the fixture tools')
    parser.add_argument('--output', type=Path, help='Host output directory or inside report path')
    parser.add_argument('--machine', help='Existing disposable OrbStack machine')
    parser.add_argument('--keep-machine', action='store_true')
    args = parser.parse_args(argv)
    if args.inside_vm:
        require(args.fixture and args.output, '--inside-vm requires --fixture and --output')
    else:
        require(args.output, 'host mode requires --output')
    return args


def main(argv=None):
    args = parse_args(argv)
    if args.inside_vm:
        return inside_main(args.fixture, args.output)
    return host_main(args)


if __name__ == '__main__':
    raise SystemExit(main())
