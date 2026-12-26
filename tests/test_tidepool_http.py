#!/usr/bin/env python3
"""Qualify the installed Rust Tidepool handler through an operator test PID0 overlay.

This fixture exercises the existing installed Host, --http-listen and
HttpListener.listen contract. It mounts a test-only PID0 overlay, a generic
test compositor Cell and the Tidepool application Cell from the operator FHS
mounts. It does not use or qualify stock application provisioning.

The compositor receives network.http.listener and a pre-bound handler Executor
through an explicit child Membrane. The Tidepool Cell uses the canonical
fixture bytes from tests/fixtures/tidepool/.
"""
import argparse
from contextlib import contextmanager
import hashlib
import http.client
import json
import os
from pathlib import Path
import signal
import socket
import subprocess
import sys
import tempfile
import time

REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(REPO / 'tests'))

from kubo_fixture import isolated_kubo
from release_auth_fixture import bootstrap_arguments

CANONICAL_FIXTURE = REPO / 'tests/fixtures/tidepool'
FIXTURE_CASES = (
    ('/', 'index.html', 200),
    ('/about', 'about.html', 200),
    ('/docs', 'docs.html', 200),
    ('/contact', 'contact.html', 200),
    ('/missing', 'missing.html', 404),
)
QUERY_CASES = (
    ('/docs', 'docs.html', 200, 'path=/about'),
    ('/about', 'about.html', 200, 'path=/docs'),
)
EXTRA_PATHS = (
    ('/docs/', 'missing.html', 404),
    ('/not-a-page', 'missing.html', 404),
)
MAX_BODY = 64 * 1024


def digest(data):
    return hashlib.sha256(data).hexdigest()


def file_digest(path):
    return digest(Path(path).read_bytes())


def port():
    with socket.socket() as listener:
        listener.bind(('127.0.0.1', 0))
        return listener.getsockname()[1]


def tail(path, limit=8192):
    try:
        data = Path(path).read_bytes()
    except OSError:
        return ''
    return data[-limit:].decode('utf-8', 'replace')


def verify_canonical_fixture():
    sums = {}
    for line in (CANONICAL_FIXTURE / 'SHA256SUMS').read_text().splitlines():
        expected, name = line.split()
        actual = file_digest(CANONICAL_FIXTURE / name)
        if actual != expected:
            raise RuntimeError(f'canonical fixture digest mismatch: {name}')
        sums[name] = expected
    bodies = {name: (CANONICAL_FIXTURE / name).read_bytes() for name in sums}
    return bodies, sums


def request(port_number, path, query=''):
    target = path if not query else f'{path}?{query}'
    connection = http.client.HTTPConnection('127.0.0.1', port_number, timeout=10)
    try:
        connection.request('GET', target)
        response = connection.getresponse()
        body = response.read(MAX_BODY + 1)
        if len(body) > MAX_BODY:
            raise RuntimeError(f'response body exceeded {MAX_BODY} bytes for {target}')
        headers = {name.lower(): value for name, value in response.getheaders()}
        return response.status, headers, body
    finally:
        connection.close()


def wait_ready(port_number, process, log_path, timeout):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if process.poll() is not None:
            raise RuntimeError(
                f'Host exited with status {process.returncode}:\n{tail(log_path)}')
        try:
            status, _, body = request(port_number, '/readyz')
            if status == 200:
                ready = json.loads(body)
                if ready.get('ready') is True:
                    return ready
        except (OSError, http.client.HTTPException, json.JSONDecodeError):
            pass
        time.sleep(0.2)
    raise RuntimeError(f'Host did not become ready:\n{tail(log_path)}')


def stop(process):
    if process.poll() is not None:
        return
    try:
        os.killpg(process.pid, signal.SIGINT)
    except ProcessLookupError:
        pass
    try:
        process.wait(timeout=15)
    except subprocess.TimeoutExpired:
        try:
            os.killpg(process.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        process.wait(timeout=5)


@contextmanager
def boot(installed, home, env, log_path, mounts, startup_timeout):
    admin_port, http_port = port(), port()
    while admin_port == http_port:
        http_port = port()
    command = [
        str(installed), 'boot',
        '--listen', '/ip4/127.0.0.1/tcp/0',
        '--with-http-admin', f'127.0.0.1:{admin_port}',
        '--http-listen', f'127.0.0.1:{http_port}',
        '--executor-threads', '1',
        *mounts,
    ]
    with log_path.open('wb') as log:
        process = subprocess.Popen(
            command, cwd=home, env=env, stdin=subprocess.DEVNULL,
            stdout=log, stderr=subprocess.STDOUT, start_new_session=True)
        try:
            wait_ready(admin_port, process, log_path, startup_timeout)
            yield http_port
        finally:
            stop(process)


def verify_response(observation, expected_path, expected_query, expected_file,
                    expected_status, fixture_bodies):
    status, headers, body = request(observation['http_port'], expected_path, expected_query)
    expected_body = fixture_bodies[expected_file]
    failures = []
    if status != expected_status:
        failures.append(f'status {status} != {expected_status}')
    if headers.get('content-type') != 'text/html; charset=utf-8':
        failures.append(f'content-type {headers.get("content-type")!r}')
    if headers.get('x-tidepool-path') != expected_path:
        failures.append(f'X-Tidepool-Path {headers.get("x-tidepool-path")!r} != {expected_path!r}')
    if headers.get('x-tidepool-query') != expected_query:
        failures.append(f'X-Tidepool-Query {headers.get("x-tidepool-query")!r} != {expected_query!r}')
    if body != expected_body:
        failures.append(f'body mismatch sha256={digest(body)}')
    if not headers.get('x-wetware-cell'):
        failures.append('missing X-Wetware-Cell')
    if failures:
        raise AssertionError(f'{expected_path}?{expected_query}: ' + '; '.join(failures))
    observation['requests'].append({
        'path': expected_path,
        'query': expected_query,
        'status': status,
        'content_type': headers.get('content-type'),
        'x_tidepool_path': headers.get('x-tidepool-path'),
        'x_tidepool_query': headers.get('x-tidepool-query'),
        'body_sha256': digest(body),
        'x_wetware_cell': headers.get('x-wetware-cell'),
    })


def qualify(args):
    binary = args.binary.resolve(strict=True)
    fhs = args.fhs.resolve(strict=True)
    fixture_dir = args.fixture_dir.resolve(strict=True)
    for name in ('kernel.wasm', 'compositor.wasm', 'handler.wasm'):
        if not (fixture_dir / name).is_file():
            raise SystemExit(f'missing fixture artifact: {fixture_dir / name}')
    if args.report is not None:
        args.report = args.report.resolve()
        args.report.parent.mkdir(parents=True, exist_ok=True)

    fixture_bodies, fixture_hashes = verify_canonical_fixture()
    report = {
        'version': 1,
        'provisioning': 'operator-mounted test PID0 overlay',
        'stock_application_provisioning': False,
        'production_runtime_changes': [],
        'installed_host': {},
        'overlay': {
            'kernel_sha256': file_digest(fixture_dir / 'kernel.wasm'),
            'compositor_sha256': file_digest(fixture_dir / 'compositor.wasm'),
            'handler_sha256': file_digest(fixture_dir / 'handler.wasm'),
            'canonical_fixture_sha256': fixture_hashes,
            'mounts': [
                'test-pid0:/boot/kernel.wasm',
                'compositor:/bin/tidepool-compositor.wasm',
                'handler:/bin/tidepool.wasm',
                'config:/etc/tidepool-http.json',
            ],
            'route_prefix': '/',
            'replacement_exercise': 'shadow status route at / replaced by handler route',
        },
        'requests': [],
        'experimental': {},
        'stock_reboot': {},
    }

    with tempfile.TemporaryDirectory(prefix='ww-tidepool-http-') as temporary:
        root = Path(temporary).resolve()
        home = root / 'home'
        home.mkdir()
        log_dir = args.report.parent if args.report is not None else root
        experimental_log = log_dir / 'host-test-overlay.log'
        stock_log = log_dir / 'host-stock.log'

        install_env = {
            key: value for key, value in os.environ.items()
            if not key.startswith(('WW_', 'IPFS_', 'TEST_'))
        }
        install_env.update(
            HOME=str(home), NO_COLOR='1',
            IPFS_API='http://127.0.0.1:1', IPFS_ROUTING_API='http://127.0.0.1:1',
            WW_CWASM_DIR=str(root / 'cwasm'),
        )
        bootstrap = bootstrap_arguments(root / 'bootstrap', binary, fhs)
        result = subprocess.run(
            [str(binary), 'install', *bootstrap], cwd=home, env=install_env,
            capture_output=True, text=True, timeout=120)
        if result.returncode != 0:
            raise RuntimeError(f'ww install failed:\n{result.stdout}{result.stderr}')
        installed = home / '.ww/bin/ww'
        installed_fhs = home / '.ww/fhs'
        if not installed.is_file() or installed.is_symlink():
            raise AssertionError('installed Host binary is missing or a symlink')
        if file_digest(installed) != file_digest(binary):
            raise AssertionError('installed Host bytes differ from supplied binary')
        for name in ('boot/kernel.wasm', 'bin/status.wasm'):
            if (installed_fhs / name).read_bytes() != (fhs / name).read_bytes():
                raise AssertionError(f'installed FHS changed {name}')
        report['installed_host'] = {
            'binary_sha256': file_digest(installed),
            'fhs_kernel_sha256': file_digest(installed_fhs / 'boot/kernel.wasm'),
            'fhs_status_sha256': file_digest(installed_fhs / 'bin/status.wasm'),
        }

        config_path = root / 'tidepool-http.json'
        config_path.write_text(json.dumps({
            'compositor': '/bin/tidepool-compositor.wasm',
            'handler': '/bin/tidepool.wasm',
            'prefix': '/',
            'replace': True,
        }) + '\n')
        mounts = [
            f'{fixture_dir / "kernel.wasm"}:/boot/kernel.wasm',
            f'{fixture_dir / "compositor.wasm"}:/bin/tidepool-compositor.wasm',
            f'{fixture_dir / "handler.wasm"}:/bin/tidepool.wasm',
            f'{config_path}:/etc/tidepool-http.json',
        ]

        with isolated_kubo() as kubo:
            host_env = {
                key: value for key, value in os.environ.items()
                if not key.startswith(('WW_', 'IPFS_', 'TEST_'))
                and key.lower() not in ('http_proxy', 'https_proxy', 'all_proxy', 'no_proxy')
            }
            host_env.update(
                HOME=str(home), NO_COLOR='1', WW_CWASM_DIR=str(root / 'cwasm'),
                WW_COMPILE_WORKERS='2', **kubo,
            )
            with boot(installed, home, host_env, experimental_log, mounts,
                      args.startup_timeout) as http_port:
                observation = {'http_port': http_port, 'requests': []}
                for round_name, query in (
                    ('plain', ''),
                    ('query', 'probe=two&target=/about'),
                ):
                    for path, filename, status in FIXTURE_CASES:
                        verify_response(observation, path, query, filename, status, fixture_bodies)
                for path, filename, status, query in QUERY_CASES:
                    verify_response(observation, path, query, filename, status, fixture_bodies)
                for path, filename, status in EXTRA_PATHS:
                    verify_response(observation, path, '', filename, status, fixture_bodies)

                status, headers, body = request(http_port, '/status')
                if status != 200:
                    raise AssertionError(f'/status returned {status}')
                status_body = json.loads(body)
                if status_body.get('status') != 'ok':
                    raise AssertionError(f'/status body is not ok: {status_body}')
                if not isinstance(status_body.get('peer_id'), str) or not status_body['peer_id']:
                    raise AssertionError(f'/status omitted peer_id: {status_body}')
                if headers.get('content-type') != 'application/json':
                    raise AssertionError(f'/status content-type {headers.get("content-type")!r}')
                if headers.get('x-tidepool-path') is not None:
                    raise AssertionError('/status was served by the Tidepool handler')
                report['requests'] = observation['requests']
                report['experimental'] = {
                    'status_code': status,
                    'status_content_type': headers.get('content-type'),
                    'status_body': status_body,
                    'longest_prefix': '/status preserved over /',
                    'replacement': 'shadow / route replaced by handler / route',
                    'repeated_rounds': 2,
                    'query_separate': True,
                    'path_info_observed': True,
                }
                print('PASS: test-overlay boot served canonical Tidepool responses')
                print('PASS: test-overlay repeated requests, PATH_INFO and separate query strings')
                print('PASS: test-overlay same-prefix shadow replacement and /status precedence')
            print('PASS: test-overlay Host stopped')

            with boot(installed, home, host_env, stock_log, (), args.startup_timeout) as stock_http:
                status, headers, body = request(stock_http, '/status')
                if status != 200:
                    raise AssertionError(f'stock /status returned {status}')
                stock_status = json.loads(body)
                if stock_status.get('status') != 'ok':
                    raise AssertionError(f'stock /status body is not ok: {stock_status}')
                if stock_status.get('peer_id') != report['experimental']['status_body'].get('peer_id'):
                    raise AssertionError('stock reboot changed Host peer_id')
                stock_paths = {}
                for path in ('/', '/about', '/docs', '/contact', '/missing'):
                    code, stock_headers, _ = request(stock_http, path)
                    if code != 404:
                        raise AssertionError(f'stock reboot still served {path}: {code}')
                    if stock_headers.get('x-tidepool-path') is not None:
                        raise AssertionError(f'stock reboot served Tidepool headers at {path}')
                    stock_paths[path] = code
                report['stock_reboot'] = {
                    'status_code': status,
                    'status_body': stock_status,
                    'paths': stock_paths,
                    'peer_id_preserved': True,
                    'experimental_route_absent': True,
                }
                print('PASS: stock reboot preserved /status and removed the experimental route')

        if file_digest(installed) != file_digest(binary):
            raise AssertionError('overlay boot changed the installed Host binary')
        for name in ('boot/kernel.wasm', 'bin/status.wasm'):
            if (installed_fhs / name).read_bytes() != (fhs / name).read_bytes():
                raise AssertionError(f'overlay boot changed the installed FHS {name}')
        report['installed_host']['unchanged_after_overlay_boots'] = True

    if args.report is not None:
        args.report.write_text(json.dumps(report, indent=2) + '\n')
        print(f'REPORT: {args.report}')
    print('PASS: installed Tidepool handler qualification (operator test PID0 overlay; '
          'stock application provisioning not used)')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, default=REPO / 'target/debug/ww')
    parser.add_argument('--fhs', type=Path, default=REPO / 'target/fhs')
    parser.add_argument('--fixture-dir', type=Path, default=REPO / 'target/tidepool-http')
    parser.add_argument('--report', type=Path)
    parser.add_argument('--startup-timeout', type=float, default=180)
    args = parser.parse_args()
    qualify(args)


if __name__ == '__main__':
    main()
