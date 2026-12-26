#!/usr/bin/env python3
"""Fixture controls only; these do not qualify native startup or systemd."""
from contextlib import contextmanager, redirect_stderr, redirect_stdout
from http.server import BaseHTTPRequestHandler, HTTPServer
import hashlib
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
import time
from types import SimpleNamespace
import unittest
from unittest.mock import patch
import urllib.request

import release_auth_fixture as auth
import test_installed_boot as boot


class InstalledBootProbe(unittest.TestCase):
    @contextmanager
    def listener(self, status, body=b'', location=None):
        requests = []

        class Handler(BaseHTTPRequestHandler):
            def do_GET(self):
                requests.append(self.path)
                self.send_response(status)
                if location:
                    self.send_header('Location', location)
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, *args):
                pass

        with HTTPServer(('127.0.0.1', 0), Handler) as server:
            thread = threading.Thread(target=server.serve_forever, kwargs={'poll_interval': 0.02})
            thread.start()
            try:
                yield server.server_port, requests
            finally:
                server.shutdown()
                thread.join()

    def test_proxy_cannot_substitute_ready_response(self):
        with self.listener(200, b'{"ready":true}') as (proxy, proxy_requests), \
                self.listener(503) as (origin, origin_requests):
            proxy = f'http://127.0.0.1:{proxy}'
            env = dict(http_proxy=proxy, https_proxy=proxy, HTTP_PROXY=proxy,
                       HTTPS_PROXY=proxy, no_proxy='example.invalid', NO_PROXY='example.invalid')
            with patch.dict(os.environ, env), tempfile.NamedTemporaryFile() as log:
                with self.assertRaisesRegex(RuntimeError, 'no readiness'):
                    boot.wait_http(origin, '/readyz', SimpleNamespace(poll=lambda: None),
                                   Path(log.name), timeout=0.5)
            self.assertIn('/readyz', origin_requests)
            self.assertEqual(proxy_requests, [])

    def test_redirect_cannot_substitute_ready_response(self):
        with self.listener(200, b'{"ready":true}') as (target, target_requests), \
                self.listener(302, location=f'http://127.0.0.1:{target}/readyz') as (origin, origin_requests):
            with patch.dict(os.environ, {'no_proxy': '*'}), tempfile.NamedTemporaryFile() as log:
                with self.assertRaisesRegex(RuntimeError, 'redirect'):
                    boot.wait_http(origin, '/readyz', SimpleNamespace(poll=lambda: None),
                                   Path(log.name), timeout=1)
            self.assertEqual(origin_requests, ['/readyz'])
            self.assertEqual(target_requests, [])


class AuthenticatedBootFixture(unittest.TestCase):
    def test_authenticated_supervision_preserves_context_and_uses_a_private_group(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            evidence = boot.BootEvidence(root / 'evidence')
            env = dict(os.environ, GUARD_TEST_VALUE='exact-context')
            code = ('import json,os; print(json.dumps(dict(cwd=os.getcwd(), '
                    'value=os.environ["GUARD_TEST_VALUE"], stdin=os.read(0,1).decode(), '
                    'pid=os.getpid(), group=os.getpgrp(), session=os.getsid(0))))')
            value = json.loads(evidence.run('context', [sys.executable, '-c', code], root, env, 5))
            self.assertEqual(value['cwd'], str(root))
            self.assertEqual(value['value'], 'exact-context')
            self.assertEqual(value['stdin'], '')
            self.assertEqual(value['group'], value['pid'])
            self.assertEqual(value['session'], value['pid'])

    def test_authenticated_command_output_overflow_is_capped_and_refused(self):
        self.assertTrue(hasattr(boot, 'MAX_COMMAND_OUTPUT'), 'bounded command capture is missing')
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            evidence = boot.BootEvidence(root / 'evidence')
            command = [sys.executable, '-c', 'import os,time; os.write(1,b"x"*100000); time.sleep(30)']
            with patch.object(boot, 'MAX_COMMAND_OUTPUT', 4096):
                with self.assertRaisesRegex(RuntimeError, 'output exceeds'), evidence:
                    evidence.run('overflow', command, root, dict(os.environ), 5)
            self.assertEqual((evidence.path / 'overflow.stdout').stat().st_size, 4096)
            record = evidence.report['commands'][0]
            self.assertEqual(record['status'], 'failed')
            self.assertIsNotNone(record['returncode'])

    def test_authenticated_timeout_kills_descendants_even_after_the_leader_exits(self):
        self.assertTrue(hasattr(boot, 'BoundedProcess'), 'process-group supervision is missing')
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            # The descendant inherits the capture pipes. It must never reach its
            # delayed write after either a live-leader timeout or early leader exit.
            for exits in (False, True):
                with self.subTest(leader_exits=exits):
                    sentinel = root / f'escaped-{exits}'
                    code = ('import os,time\n'
                            'pid=os.fork()\n'
                            'if pid == 0:\n'
                            ' time.sleep(1.0)\n'
                            f' open({str(sentinel)!r},"w").write("escaped")\n'
                            ' os._exit(0)\n'
                            + ('os._exit(0)\n' if exits else 'time.sleep(30)\n'))
                    child = boot.BoundedProcess([sys.executable, '-c', code], root, dict(os.environ),
                                                root / f'{exits}.stdout', root / f'{exits}.stderr',
                                                timeout=0.2, limit=4096)
                    if exits:
                        self.assertEqual(child.wait(), 0)
                    else:
                        with self.assertRaises(subprocess.TimeoutExpired):
                            child.wait()
                    self.assertIsNotNone(child.returncode)
            time.sleep(1.1)
            self.assertEqual(list(root.glob('escaped-*')), [])

    def test_authenticated_host_capture_stays_bounded_while_caller_is_busy(self):
        self.assertTrue(hasattr(boot, 'BoundedProcess'), 'background Host capture is missing')
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            log = root / 'host.log'
            child = boot.BoundedProcess(
                [sys.executable, '-c', 'import os,time; os.write(2,b"x"*100000); time.sleep(30)'],
                root, dict(os.environ), log, None, timeout=5, limit=4096)
            time.sleep(0.15)
            with self.assertRaisesRegex(RuntimeError, 'output exceeds'):
                child.stop()
            self.assertEqual(log.stat().st_size, 4096)
            self.assertIsNotNone(child.returncode)

    def test_authenticated_package_failures_retain_bounded_diagnostics(self):
        self.assertTrue(hasattr(boot, 'BoundedProcess'), 'authenticated package supervision is missing')
        for stage in ('prepare', 'finalize'):
            with self.subTest(stage=stage), tempfile.TemporaryDirectory() as directory:
                root = Path(directory).resolve()
                evidence = boot.BootEvidence(root / 'evidence')
                with tempfile.TemporaryDirectory() as temporary:
                    fixture_root = Path(temporary).resolve()
                    binary, tool, sidecar = [fixture_root / name for name in ('ww', 'tool', 'PROVENANCE.json')]
                    binary.write_bytes(b'not executed')
                    payload = fixture_root / 'fhs'
                    payload.mkdir()
                    sidecar.write_text(json.dumps({'repository': 'https://github.com/wetware/ww',
                        'revision': 'd' * 40,
                        'builder': 'github-actions:42648050888:1:aarch64-unknown-linux-gnu'}))
                    tool.write_text(f'#!{sys.executable}\n'
                        'import pathlib,sys\n'
                        f'if sys.argv[1] == {stage!r}:\n'
                        ' print("package stdout diagnostic", flush=True)\n'
                        ' print("package stderr diagnostic", file=sys.stderr, flush=True)\n'
                        ' sys.exit(7)\n'
                        'tree=pathlib.Path(sys.argv[sys.argv.index("--tree")+1])\n'
                        '(tree/"CHECKSUMS.txt").write_text("fixture checksums")\n')
                    args = SimpleNamespace(binary=binary, fhs=payload, package_tool=tool,
                                           producer_provenance=sidecar)
                    with self.assertRaises(subprocess.CalledProcessError), evidence:
                        boot.install_authenticated(args, fixture_root, fixture_root / 'home', dict(os.environ), evidence)
                    self.assertFalse((fixture_root / 'bootstrap/keys/private.pem').exists())
                self.assertEqual((evidence.path / f'package-{stage}.stdout').read_text(), 'package stdout diagnostic\n')
                self.assertEqual((evidence.path / f'package-{stage}.stderr').read_text(), 'package stderr diagnostic\n')
                record = evidence.report['package_commands'][-1]
                self.assertEqual(record['status'], 'failed')
                self.assertEqual(record['returncode'], 7)

    def test_authenticated_options_are_explicit_and_positive(self):
        self.assertTrue(hasattr(boot, 'parse_args'), 'authenticated parser is missing')
        options = ['ww', 'fhs', '--authenticated', '--package-tool', 'package',
                   '--producer-provenance', 'PROVENANCE.json',
                   '--startup-timeout-secs', '300', '--evidence', 'evidence']
        args = boot.parse_args(options)
        self.assertEqual((args.binary, args.fhs), (Path('ww'), Path('fhs')))
        self.assertEqual(args.startup_timeout_secs, 300)
        self.assertTrue(args.authenticated)
        self.assertFalse(boot.parse_args(['ww', 'fhs']).authenticated)
        for profile in ('development', 'release'):
            current = boot.parse_args(options + ['--current-build-receipt', 'BUILD-RECEIPT.json',
                                                '--build-profile', profile])
            self.assertEqual(current.build_profile, profile)
        for invalid in (['ww', 'fhs', '--authenticated'], options[:-2],
                        options + ['--expect-uninitialized-refusal'],
                        options + ['--current-build-receipt', 'BUILD-RECEIPT.json'],
                        options + ['--build-profile', 'development'],
                        [part for part in options if part != '--authenticated'],
                        [part if part != '300' else '0' for part in options],
                        [part if part != '300' else '-1' for part in options]):
            with self.subTest(invalid=invalid), redirect_stderr(io.StringIO()):
                with self.assertRaises(SystemExit):
                    boot.parse_args(invalid)



    def test_boot_environment_drops_injection_and_keeps_real_user_bus(self):
        self.assertTrue(hasattr(boot, 'boot_environment'), 'authenticated sanitization is missing')
        supplied = {'HOME': '/home/fixture', 'PATH': '/usr/bin',
                    'XDG_RUNTIME_DIR': '/run/user/1001',
                    'DBUS_SESSION_BUS_ADDRESS': 'unix:path=/run/user/1001/bus',
                    'LD_PRELOAD': '/inject.so', 'DYLD_INSERT_LIBRARIES': '/inject.dylib',
                    'HTTP_PROXY': 'http://proxy', 'https_proxy': 'http://proxy',
                    'TEST_INJECT': '1', 'WW_TEST_PID0_RESULT_RACE': '1'}
        actual = boot.boot_environment(supplied)
        self.assertEqual(actual, {'HOME': '/home/fixture', 'PATH': '/usr/bin',
                                 'XDG_RUNTIME_DIR': '/run/user/1001',
                                 'DBUS_SESSION_BUS_ADDRESS': 'unix:path=/run/user/1001/bus',
                                 'WW_COMPILE_WORKERS': '2'})

    def test_package_provenance_is_opt_in_and_default_stays_synthetic(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            tree = root / 'release'
            tree.mkdir()
            provenance = {'repository': 'https://github.com/wetware/ww',
                          'revision': 'd' * 40,
                          'builder': 'github-actions:42648050888:1:aarch64-unknown-linux-gnu'}
            result = subprocess.CompletedProcess([], 0, stdout='{"root":"bafyfixture"}')
            with patch.object(auth.subprocess, 'run', return_value=result), \
                    patch.object(auth, 'sign_manifest'):
                auth.package_release('tool', tree, root / 'spool', root / 'key',
                                     root / 'trust', ['aarch64-unknown-linux-gnu'])
                default = json.loads((root / 'metadata.json').read_text())
                self.assertEqual(default['source']['revision'], 'a' * 40)
                self.assertEqual(default['source']['builder'], 'installer-test-fixture')
                auth.package_release('tool', tree, root / 'spool', root / 'key',
                                     root / 'trust', ['aarch64-unknown-linux-gnu'],
                                     provenance=provenance)
            metadata = json.loads((root / 'metadata.json').read_text())
            self.assertEqual(metadata['source'], provenance)
            self.assertEqual(metadata['hosts'], {'aarch64-unknown-linux-gnu': provenance})
            self.assertEqual((tree / 'REVISION').read_text(), 'd' * 40 + '\n')

    def test_bootstrap_copies_readonly_inputs_and_serves_complete_metadata(self):
        self.assertTrue(hasattr(auth, 'packaged_bootstrap'), 'complete bootstrap is missing')
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            binary, tool = root / 'original-ww', root / 'original-package'
            binary.write_bytes(b'original Host bytes')
            tool.write_bytes(b'original package tool bytes')
            binary.chmod(0o400)
            tool.chmod(0o400)
            payload = root / 'fhs'
            (payload / 'boot').mkdir(parents=True)
            (payload / 'bin').mkdir()
            (payload / 'boot/kernel.wasm').write_bytes(b'kernel')
            (payload / 'bin/status.wasm').write_bytes(b'status')
            (payload / 'bin/welcome.wasm').write_bytes(b'welcome')
            provenance = {'repository': 'https://github.com/wetware/ww',
                          'revision': 'd' * 40,
                          'builder': 'github-actions:42648050888:1:aarch64-unknown-linux-gnu'}
            sidecar = root / 'PROVENANCE.json'
            sidecar.write_text(json.dumps(provenance))
            observed = {}

            def package(package_tool, tree, spool, private, trusted_keys, targets, **kwargs):
                observed.update(provenance=kwargs['provenance'], targets=targets,
                                private=private, trusted_keys=trusted_keys, tree=tree)
                self.assertEqual(package_tool.read_bytes(), tool.read_bytes())
                self.assertTrue(os.access(package_tool, os.X_OK))
                self.assertEqual((tree / 'bin/ww/linux/aarch64/ww').read_bytes(), binary.read_bytes())
                self.assertTrue(private.is_file())
                self.assertNotIn(tree, trusted_keys.parents)
                for name, raw in [('CHECKSUMS.txt', b'# sha256\nfixture'),
                                  ('CHECKSUMS.txt.sig', b's' * 64),
                                  ('RELEASE-DESCRIPTOR', b'bafydescriptor\n'),
                                  ('RELEASE-DESCRIPTOR.cbor', b'descriptor')]:
                    (tree / name).write_bytes(raw)
                (spool / 'blocks').mkdir(parents=True)
                (spool / 'blocks/bafyroot').write_bytes(b'root')
                return {'root': 'bafyroot'}

            with patch.object(auth, 'package_release', side_effect=package), \
                    patch.object(auth, 'package_file_cid', return_value='bafyroot'):
                with auth.packaged_bootstrap(root / 'fixture', binary, payload, tool, sidecar) as fixture:
                    self.assertFalse(observed['private'].exists())
                    self.assertTrue(observed['trusted_keys'].exists())
                    self.assertEqual(observed['provenance'], provenance)
                    self.assertEqual(observed['targets'], ['aarch64-unknown-linux-gnu'])
                    self.assertEqual(fixture['arguments'], [
                        '--payload', str(fixture['payload']),
                        '--manifest', str(observed['tree'] / 'CHECKSUMS.txt'),
                        '--signature', str(observed['tree'] / 'CHECKSUMS.txt.sig'),
                        '--trusted-release-keys', str(observed['trusted_keys']),
                        '--bootstrap-release', 'bafyroot'])
                    expected = {
                        ('/api/v0/cat', '/ipfs/bafyroot/CHECKSUMS.txt'): b'# sha256\nfixture',
                        ('/api/v0/cat', '/ipfs/bafyroot/CHECKSUMS.txt.sig'): b's' * 64,
                        ('/api/v0/cat', '/ipfs/bafyroot/RELEASE-DESCRIPTOR'): b'bafydescriptor\n',
                        ('/api/v0/block/get', 'bafydescriptor'): b'descriptor',
                        ('/api/v0/block/get', 'bafyroot'): b'root'}
                    self.assertEqual(fixture['metadata'].routes, expected)
                    request = urllib.request.Request(
                        fixture['metadata'].endpoint + '/api/v0/block/get?arg=bafyroot', data=b'')
                    with urllib.request.urlopen(request, timeout=2) as response:
                        self.assertEqual(response.read(), b'root')
                self.assertFalse(fixture['metadata'].thread.is_alive())
            self.assertEqual(binary.stat().st_mode & 0o777, 0o400)
            self.assertEqual(tool.stat().st_mode & 0o777, 0o400)

    def test_failure_evidence_survives_temporary_state_cleanup(self):
        with tempfile.TemporaryDirectory() as directory:
            evidence = boot.BootEvidence(Path(directory) / 'evidence')
            with tempfile.TemporaryDirectory() as state:
                env = {'HOME': state, 'WW_COMPILE_WORKERS': '2', 'SECRET': 'do-not-publish'}
                command = ['/owned/ww', 'boot', '--executor-threads', '1']

                def fail(argv, cwd, env, stdout, stderr, timeout, limit):
                    stderr.write_bytes(b'actual startup failure')
                    return SimpleNamespace(wait=lambda: 1, returncode=1, bytes={})

                with patch.object(boot, 'BoundedProcess', side_effect=fail):
                    with self.assertRaises(subprocess.CalledProcessError), evidence:
                        evidence.run('boot-bare', command, Path(state), env, 120)
            report_text = (evidence.path / 'report.json').read_text()
            report = json.loads(report_text)
            self.assertEqual(report['status'], 'failed')
            self.assertEqual(report['commands'][0]['status'], 'failed')
            self.assertEqual(report['commands'][0]['returncode'], 1)
            self.assertNotIn('do-not-publish', report_text)
            self.assertEqual((evidence.path / 'boot-bare.stderr').read_bytes(), b'actual startup failure')

    def test_authenticated_install_checks_selected_artifact_and_retained_proof(self):
        self.assertTrue(hasattr(boot, 'verify_authenticated_install'), 'authenticated installation check is missing')
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            home, tree = root / 'home', root / 'release'
            state = home / '.ww/bin/.ww-host-upgrade'
            (state / 'proofs').mkdir(parents=True)
            for name, raw in [('boot/kernel.wasm', b'kernel'), ('bin/status.wasm', b'status'), ('bin/welcome.wasm', b'welcome')]:
                for destination in (tree / 'fhs' / name, home / '.ww/fhs' / name):
                    destination.parent.mkdir(parents=True, exist_ok=True)
                    destination.write_bytes(raw)
            binary = tree / 'ww'
            binary.write_bytes(b'Host bytes')
            (home / '.ww/bin/ww').write_bytes(binary.read_bytes())
            proof = state / 'proofs/bafyroot'
            proof.write_bytes(b'authenticated proof')
            trust = root / 'trusted-keys'
            trust.write_bytes(b'independent public key')
            startup = {'version': 3, 'previous': None, 'current': {'verification_keys': list(trust.read_bytes()), 'transport_root': 'bafyroot', 'descriptor': 'bafydescriptor',
                                  'artifact': {'algorithm': 'sha256',
                                               'digest': hashlib.sha256(binary.read_bytes()).hexdigest(),
                                               'size': binary.stat().st_size},
                                  'proof': {'sha256': hashlib.sha256(proof.read_bytes()).hexdigest(),
                                            'size': proof.stat().st_size}}}
            statefile = home / '.ww/host-upgrade-retained.json'
            statefile.write_text(json.dumps(startup))
            (home / '.ww/installed-release.json').write_text('{"version":1,"release":"bafyroot"}')
            fixture = {'trusted_keys': trust, 'binary': binary, 'payload': tree / 'fhs',
                       'root': 'bafyroot', 'descriptor': 'bafydescriptor'}
            self.assertEqual(boot.verify_authenticated_install(home, fixture), startup)
            proof.write_bytes(b'tampered proof')
            with self.assertRaises(AssertionError):
                boot.verify_authenticated_install(home, fixture)
            proof.write_bytes(b'authenticated proof')
            startup['current']['artifact']['digest'] = '0' * 64
            statefile.write_text(json.dumps(startup))
            with self.assertRaises(AssertionError):
                boot.verify_authenticated_install(home, fixture)

    def test_all_five_authenticated_modes_launch_directly_with_identical_context(self):
        self.assertTrue(hasattr(boot, 'install_authenticated'), 'authenticated boot path is missing')
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            binary, fhs = root / 'ww', root / 'fhs'
            binary.write_bytes(b'Host bytes')
            (fhs / 'boot').mkdir(parents=True)
            (fhs / 'boot/kernel.wasm').write_bytes(b'kernel')
            evidence = root / 'evidence'
            launch_records, launches, stopped = [], [], []
            current = {}

            def install(args, fixture_root, home, env, receipts):
                (home / '.ww/bin').mkdir(parents=True)
                (home / '.ww/fhs/boot').mkdir(parents=True)
                (home / '.ww/bin/ww').write_bytes(binary.read_bytes())
                (home / '.ww/fhs/boot/kernel.wasm').write_bytes(b'kernel')
                (home / '.ww/identity').write_bytes(b'identity')
                (home / '.ww/host-upgrade-retained.json').write_text('{}')
                return binary.resolve(), fhs.resolve()

            record_launch = boot.record_launch

            def record(command, cwd, env, receipts, mode):
                self.assertEqual(len(stopped), len(launches))
                launch_records.append((command[:], cwd, env.copy(), mode))
                current.update(command=command, cwd=cwd, env=env, mode=mode)
                record_launch(command, cwd, env, receipts, mode)

            def launch(command, cwd, env, stdout, stderr, timeout, limit):
                self.assertEqual(command, current['command'])
                self.assertEqual(cwd, current['cwd'])
                self.assertIs(env, current['env'])
                self.assertEqual(env['WW_COMPILE_WORKERS'], '2')
                self.assertEqual(command[command.index('--executor-threads') + 1], '1')
                launches.append(command[:])
                return SimpleNamespace(returncode=0, bytes={}, error=None, check=lambda: None,
                                       stop=lambda: stopped.append(command))

            def http(port, path, process, log):
                if path == '/readyz':
                    value = {'ready': True, 'phase': 'ready'}
                elif path == '/status':
                    value = {'status': 'ok', 'version': 'test', 'peer_id': 'stable-peer',
                             'listen_addrs': ['/ip4/127.0.0.1/tcp/123'], 'peer_count': 0}
                else:
                    value = {'kernel_effective_root': 'bafyeffective', 'kernel_source_cid': 'bafysource',
                             'kernel_epoch_seq': 1, 'kernel_source': '/ipfs/bafyeffective/boot/kernel.wasm',
                             'kernel_cid': 'override' if current['mode'] in ('local-target', 'immutable-target') else 'default'}
                return json.dumps(value).encode()

            def ipfs_output(command, **kwargs):
                if 'add' in command:
                    current['override'] = Path(command[-1]).read_bytes()
                    return 'bafysource\n'
                return current['override'] if current['mode'] in ('local-target', 'immutable-target') else b'kernel'

            @contextmanager
            def kubo():
                yield {'IPFS_API': 'http://127.0.0.1:14321', 'IPFS_ROUTING_API': 'http://127.0.0.1:14322'}

            options = [str(binary), str(fhs), '--authenticated', '--package-tool', str(binary),
                       '--producer-provenance', str(binary), '--startup-timeout-secs', '300',
                       '--evidence', str(evidence)]
            with patch.object(boot, 'install_authenticated', side_effect=install), \
                    patch.object(boot.tempfile, 'tempdir', '/tmp'), \
                    patch.object(boot, 'record_launch', side_effect=record), \
                    patch.object(boot, 'isolated_kubo', kubo), \
                    patch.object(boot.shutil, 'which', return_value='/bin/ipfs'), \
                    patch.object(boot, 'BoundedProcess', side_effect=launch), \
                    patch.object(boot.subprocess, 'check_output', side_effect=ipfs_output), \
                    patch.object(boot.subprocess, 'run', return_value=SimpleNamespace(returncode=1)), \
                    patch.object(boot, 'wait_http', side_effect=http), \
                    redirect_stdout(io.StringIO()) as output:
                boot.main(options)
            self.assertEqual([call[3] for call in launch_records],
                             ['configured', 'bare', 'local-target', 'immutable-target', 'explicit-root'])
            self.assertEqual(len(launches), 5)
            self.assertEqual(output.getvalue().count('PASS: installed '), 5)
            self.assertNotIn('--namespace-root', launches[1])
            self.assertTrue(launches[2][-1].endswith('override.wasm:/boot/kernel.wasm'))
            self.assertEqual(launches[3][-1], '/ipfs/bafysource:/boot/kernel.wasm')
            self.assertEqual(launches[4][-2:], ['--fhs-root', str(fhs.resolve())])
            report = json.loads((evidence / 'report.json').read_text())
            self.assertEqual(report['status'], 'completed')
            self.assertEqual(len(report['modes']), 5)
            for mode in report['modes'].values():
                self.assertEqual(mode['status'], 'completed')
                self.assertTrue(mode['ready']['ready'])



    def test_default_invocation_retains_unmanaged_bootstrap_and_propagates_failure(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            binary, fhs = root / 'ww', root / 'fhs'
            binary.write_bytes(b'Host bytes')
            fhs.mkdir()
            installed_commands = []

            def install(command, **kwargs):
                if command[1] == 'keygen':
                    path = Path(command[command.index('--output') + 1])
                    path.parent.mkdir(parents=True, exist_ok=True)
                    path.write_bytes(b'key')
                    return SimpleNamespace(returncode=0)
                installed_commands.append(command)
                home = Path(kwargs['env']['HOME'])
                self.assertNotIn('WW_COMPILE_WORKERS', kwargs['env'])
                (home / '.ww/bin').mkdir(parents=True)
                (home / '.ww/bin/ww').write_bytes(binary.read_bytes())
                (home / '.ww/identity').write_bytes(b'identity')
                (home / '.ww/fhs/boot').mkdir(parents=True)
                (home / '.ww/fhs/boot/kernel.wasm').write_bytes(b'kernel')
                return SimpleNamespace(returncode=0)

            def launch(command, **kwargs):
                self.assertNotIn('stdin', kwargs)
                return SimpleNamespace(returncode=1)

            @contextmanager
            def kubo():
                yield {'IPFS_API': 'http://127.0.0.1:14321', 'IPFS_ROUTING_API': 'http://127.0.0.1:14322'}

            with patch.object(boot, 'bootstrap_arguments', return_value=['--payload', str(fhs)]), \
                    patch.object(boot, 'check_welcome'), \
                    patch.object(boot, 'install_authenticated', side_effect=AssertionError('unexpected authenticated install')), \
                    patch.object(boot, 'isolated_kubo', kubo), \
                    patch.object(boot.shutil, 'which', return_value='/bin/ipfs'), \
                    patch.object(boot.subprocess, 'run', side_effect=install), \
                    patch.object(boot.subprocess, 'Popen', side_effect=launch), \
                    patch.object(boot.subprocess, 'check_output', return_value='bafysource'), \
                    patch.object(boot, 'wait_http', side_effect=RuntimeError('ordinary startup failed')), \
                    patch.object(boot, 'stop'):
                with self.assertRaisesRegex(RuntimeError, 'ordinary startup failed'):
                    boot.main([str(binary), str(fhs)])
            self.assertEqual(installed_commands,
                             [[str(binary), 'install', '--payload', str(fhs)]])

    def test_existing_evidence_and_symlinks_are_not_overwritten(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            evidence = root / 'evidence'
            evidence.mkdir(mode=0o700)
            receipt = evidence / 'previous-receipt'
            receipt.write_text('retained')
            with self.assertRaises(AssertionError):
                boot.BootEvidence(evidence)
            alias = root / 'alias'
            alias.symlink_to(evidence)
            with self.assertRaises(AssertionError):
                boot.BootEvidence(alias)
            self.assertEqual(receipt.read_text(), 'retained')


if __name__ == '__main__':
    unittest.main()
