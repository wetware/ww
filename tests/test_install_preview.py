#!/usr/bin/env python3
"""Exercise the POSIX preview with a local signed release and no Python on PATH.

Python runs the fixture server outside the installer environment. Pass the
verifier and the Host payload separately to keep the trust sources independent.
"""
import argparse
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import platform
import shutil
import subprocess
import tempfile
import threading
import time
import unittest
from urllib.parse import parse_qs, urlsplit

from release_auth_fixture import cid_text, generate_key, package_file_cid, package_release

TEMPLATE = Path(__file__).resolve().parents[1] / 'scripts/install-preview.sh'
INSTALL = r'''
if command -v python3 || command -v python; then exit 78; fi
echo no-python
curl -fsSL "$IPFS_API/install.sh" | WW_CONFIGURE_PATH=1 sh
rc=$?
if test -x "$HOME/.ww/bin/ww"; then
    echo installed
    "$HOME/.ww/bin/ww" --version || exit 79
    test -s "$HOME/.ww/fhs/bin/welcome.wasm" || exit 80
fi
exit "$rc"
'''


def digest(path):
    with path.open('rb') as f:
        return hashlib.file_digest(f, 'sha256').hexdigest()


def release_fixture(args, root):
    linux = args.linux_image or platform.system() == 'Linux'
    target = 'aarch64-unknown-linux-gnu' if linux else 'aarch64-apple-darwin'
    label = 'LINUX' if linux else 'MAC'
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
    verifier_root = cid_text(b'independent verifier fixture')
    values = {'CHANNEL': channel, 'KEY': keys.read_text().strip(), 'ROOT': verifier_root,
              label + '_SIZE': str(args.verifier.stat().st_size), label + '_SHA': digest(args.verifier)}
    script = TEMPLATE.read_text()
    for name, value in values.items():
        script = script.replace('@' + name + '@', value)

    verifier = ('cat', f'/ipfs/{verifier_root}/{host}')
    routes = {('swarm/peers', ''): b'{"Peers":[]}', ('name/get', channel): record,
              verifier: args.verifier}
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
        if key == server.verifier:
            return self.reply(data, server.fault)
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
            for name in 'awk chmod curl ipfs mktemp openssl rm sh sleep uname wc'.split():
                path = shutil.which(name)
                if not path:
                    raise RuntimeError(f'missing test prerequisite {name}')
                (cls.bin / name).symlink_to(path)
        cls.fixture = release_fixture(args, cls.root)

    def run_install(self, fault=None):
        with ThreadingHTTPServer(('127.0.0.1', 0), Handler) as server:
            server.script, server.routes, server.verifier, server.payload, server.root = self.fixture
            server.requests, server.fault, server.stop = [], fault, threading.Event()
            thread = threading.Thread(target=server.serve_forever, args=(0.05,), daemon=True)
            thread.start()
            hostname = 'host.docker.internal' if args.linux_image else '127.0.0.1'
            api = f'http://{hostname}:{server.server_port}'
            try:
                with tempfile.TemporaryDirectory(dir=self.root) as home:
                    if args.linux_image:
                        command = ['docker', 'run', '--rm', '--pull=never', '-e', 'IPFS_API=' + api,
                                   args.linux_image, '/bin/sh', '-c', INSTALL]
                        env = None
                    else:
                        command = ['/bin/sh', '-c', INSTALL]
                        env = dict(PATH=str(self.bin), HOME=home, IPFS_API=api)
                    start = time.monotonic()
                    result = subprocess.run(command, env=env, cwd=home, timeout=120,
                                            text=True, capture_output=True)
                    elapsed = time.monotonic() - start
                    if not fault and not args.linux_image:
                        self.assertEqual(digest(Path(home) / '.ww/bin/ww'), digest(args.binary))
            finally:
                server.stop.set()
                server.shutdown()
                thread.join()
        output = result.stdout + result.stderr
        self.assertIn('no-python', output, output)
        if fault:
            self.assertNotEqual(result.returncode, 0, output)
            self.assertNotIn('installed', result.stdout, output)
        else:
            self.assertEqual(result.returncode, 0, output)
            self.assertIn('Wetware installed successfully!', output)
            self.assertIn('installed\nww ', result.stdout)
        return output, server.requests, elapsed

    def test_signed_install(self):
        self.run_install()

    def test_verifier_refusal_precedes_discovery(self):
        for fault, message in [('wrong', 'Bootstrap verifier checksum mismatch'),
                               ('short', 'Bootstrap verifier size mismatch'),
                               ('oversize', 'curl: (63)'), ('unknown', 'curl: (63)'),
                               ('stall', 'Kubo transfer stalled')]:
            with self.subTest(fault=fault):
                output, requests, elapsed = self.run_install(fault)
                self.assertIn(message, output)
                self.assertEqual(requests, [('swarm/peers', ''), self.fixture[2]])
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


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('binary', 'verifier', 'package-tool', 'signer', 'fhs'):
        parser.add_argument('--' + name, type=Path, required=True)
    parser.add_argument('--linux-image', help='Run inside a local Python-free ARM64 Linux image '
                        'that can reach the fixture via host.docker.internal')
    args, remaining = parser.parse_known_args()
    unittest.main(argv=[__file__, *remaining], verbosity=2)
