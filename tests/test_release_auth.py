#!/usr/bin/env python3
"""Exercise real shell authentication with ephemeral keys and isolated transport."""
import base64
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import time
import unittest

from release_auth_fixture import (cid_bytes, cid_text, generate_key, manifest_root,
                                  pb_field, pin_fixture_verifiers, pin_inventory_verifiers,
                                  R1_ROOT, ReleaseMetadataServer, sign_manifest, varint)

from test_install_path import piped_terminal

REPO = Path(__file__).resolve().parents[1]
TERMINAL_CAPTURES = REPO / 'tests/fixtures/installer-output'
INSTALLER = REPO / 'scripts/install.sh'
R1_SPKI_SHA256 = 'c15cb2b5a66ab54bba27e39c79da23a3d927b52032b91df3456c8d4146f5b348'
RELEASE_NAME = 'k51qzi5uqu5dgbw6eyddak3ozm2p2zwet8skgn8qzbwzb90d5obsnnwimvp14i'
PLATFORMS = [('Linux', 'x86_64', 'linux/x86_64'),
             ('Linux', 'aarch64', 'linux/aarch64'),
             ('Darwin', 'x86_64', 'macos/x86_64'),
             ('Darwin', 'arm64', 'macos/aarch64')]


class ReleaseAuthentication(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix='ww-release-auth-')
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.private, self.keys = generate_key(self.root / 'keys')
        self.other_private, self.other_keys = generate_key(self.root / 'other-keys')
        self.release = self.root / 'release'
        self.release.mkdir()
        self.manifest = self.release / 'CHECKSUMS.txt'
        self.signature = self.release / 'CHECKSUMS.txt.sig'
        self.home = self.root / 'home'
        self.home.mkdir()
        (self.home / 'sentinel').write_text('existing installation state')
        self.calls = self.root / 'executions'
        self.transport = self.root / 'transport-calls'
        self.probes = self.root / 'platform-probes'
        self.stubs = self.root / 'bin'
        self.stubs.mkdir()
        self.script('uname', '''printf '%s\n' "$*" >> "$TEST_PLATFORM_PROBES"
case "$1" in
-s) echo "$TEST_OS" ;;
-m) echo "$TEST_ARCH" ;;
*) exit 90 ;;
esac
''')
        self.script('ipfs', '''printf '%s\n' "$*" >> "$TEST_TRANSPORT"
case "$1" in
id) exit "${TEST_ID_STATUS:-0}" ;;
swarm) [ "$2" = peers ] || exit 91; exit "${TEST_ID_STATUS:-0}" ;;
name)
  [ "$*" = "name get $TEST_RELEASE_NAME" ] || exit 91
  cat "$TEST_DISCOVERY"
  exit "${TEST_RESOLVE_STATUS:-0}" ;;
--offline)
  [ -n "$IPFS_PATH" ] || exit 91
  shift
  case "$*" in
    "name inspect --verify=${TEST_RELEASE_NAME:-} --dump=false --enc=json") cat ;;
    "init --profile=test") mkdir "$IPFS_PATH" ;;
    "block put --cid-codec=dag-cbor")
      cmp -s - "$TEST_DESCRIPTOR_BLOCK" || exit 91
      cat "$TEST_RELEASE/RELEASE-DESCRIPTOR" ;;
    "dag get $TEST_DESCRIPTOR_CID") cat "$TEST_DESCRIPTOR_JSON" ;;
    *) exit 91 ;;
  esac ;;
block)
  [ "$2" = get ] || exit 91
  if [ "$3" = "${TEST_DESCRIPTOR_CID:-}" ]; then cat "$TEST_DESCRIPTOR_BLOCK"; exit; fi
  [ "$3" = "$TEST_CID" ] || exit 91
  [ "${FAIL_FETCH:-}" != root ] || exit 1
  cat "$TEST_ROOT_BLOCK" ;;
cat)
  case "$2" in
    "/ipfs/$TEST_VERIFIER_ROOT/"*) cat "$TEST_VERIFIERS/${2#"/ipfs/$TEST_VERIFIER_ROOT/"}"; exit ;;
  esac
  prefix=/ipfs/${TEST_CID:-test-release}/
  case "$2" in "$prefix"*) ;; *) exit 91 ;; esac
  path=${2#"$prefix"}
  if [ "${FAIL_FETCH:-}" = "$path" ]; then printf truncated; exit 1; fi
  cat "$TEST_RELEASE/$path" ;;
*) exit 92 ;;
esac
''')
        # The frozen legacy installer still invokes perform. This executable
        # fixture also records the first execution of the installed Host.
        binary = b'''#!/bin/sh
set -eu
printf '%s\n' "$*" >> "$TEST_EXECUTIONS"
if [ -n "${TEST_NATIVE_PROBE:-}" ] && [ "$1" = upgrade ]; then "$TEST_NATIVE_PROBE"; fi
case "$*" in
'--version') echo 'ww fixture version' ;;
'upgrade --recover-only '*) exit "${TEST_RECOVERY_EXIT:-0}" ;;
*--check*) exit 0 ;;
'install '*|'perform install '*) mkdir -p "$HOME/.ww/bin"; cp "$0" "$HOME/.ww/bin/ww" ;;
esac
'''
        verifiers = {}
        verifier_root = self.root / 'verifiers'
        for _, _, path in PLATFORMS:
            verifier = verifier_root / 'bin/ww' / path / 'ww'
            verifier.parent.mkdir(parents=True)
            verifier.write_text(f'''#!/bin/sh
set -eu
printf 'verifier %s\n' "$*" >> "$TEST_VERIFIER_CALLS"
[ "$1" = install ] || exit 91
if [ -n "${{TEST_NATIVE_PROBE:-}}" ]; then "$TEST_NATIVE_PROBE"; fi
if [ -n "${{TEST_VERIFIER_FAILURE:-}}" ]; then
  echo "$TEST_VERIFIER_FAILURE" >&2
  exit 27
fi
if [ -n "${{TEST_CAPTURE_KEY:-}}" ]; then
  while [ "$1" != --trusted-release-keys ]; do shift; done
  cp -p "$2" "$TEST_CAPTURE_KEY"
fi
mkdir -p "$HOME/.ww/bin"
cp "$TEST_RELEASE/bin/ww/{path}/ww" "$HOME/.ww/bin/ww"
chmod +x "$HOME/.ww/bin/ww"
if [ -n "${{TEST_INSTALL_REPORT:-}}" ]; then
  echo "$TEST_INSTALL_REPORT"
else
  echo '{{"warnings":[]}}'
fi
''')
            verifiers[path] = verifier
            target = self.release / 'bin/ww' / path / 'ww'
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(binary)
        for name in ('fhs/boot/kernel.wasm', 'fhs/bin/status.wasm'):
            target = self.release / name
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(b'fixture WASM')
        self.env = {key: value for key, value in os.environ.items()
                    if not key.startswith(('WW_', 'IPFS_', 'GITHUB_'))}
        if os.environ.get('WW_RELEASE_PACKAGE'):
            self.env['WW_RELEASE_PACKAGE'] = os.environ['WW_RELEASE_PACKAGE']
        self.env.update(HOME=str(self.home), PATH=str(self.stubs) + os.pathsep + os.environ['PATH'],
                        TEST_OS='Linux', TEST_ARCH='x86_64', TEST_RELEASE=str(self.release),
                        TEST_EXECUTIONS=str(self.calls), TEST_TRANSPORT=str(self.transport),
                        TEST_PLATFORM_PROBES=str(self.probes), TEST_ROOT_BLOCK=str(self.root / 'root.block'))
        self.verifier_calls = self.root / 'verifier-calls'
        self.env.update(TEST_VERIFIER_ROOT=R1_ROOT, TEST_VERIFIERS=str(verifier_root),
                        TEST_VERIFIER_CALLS=str(self.verifier_calls))
        self.installer = pin_fixture_verifiers(INSTALLER, self.root / 'fixture-install.sh', verifiers)
        self.write_manifest()

    def script(self, name, body):
        path = self.stubs / name
        path.write_text('#!/bin/sh\nset -eu\n' + body)
        path.chmod(0o755)

    def write_manifest(self):
        records = []
        for path in sorted(self.release.rglob('*')):
            if path.is_file() and path.name not in ('CHECKSUMS.txt', 'CHECKSUMS.txt.sig'):
                records.append(hashlib.sha256(path.read_bytes()).hexdigest() + '  '
                               + path.relative_to(self.release).as_posix() + '\n')
        self.manifest.write_text('# sha256\n' + ''.join(records))
        self.sign()

    def sign(self, private=None):
        sign_manifest(private or self.private, self.manifest)
        self.set_root(manifest_root(self.manifest.read_bytes()))

    def set_root(self, data):
        (self.root / 'root.block').write_bytes(data)
        self.release_cid = cid_text(data)
        self.env['TEST_CID'] = self.release_cid

    def run_installer(self, verify=False, success=False, keys=None, legacy=False):
        installer = REPO / 'tests/fixtures/release-auth/legacy-install.sh' if legacy else self.installer
        args = ['sh', str(installer)]
        if not legacy:
            args += ['--trusted-release-keys', str(keys or self.keys)]
        if verify:
            args += ['--verify-manifest', str(self.manifest), '--signature', str(self.signature)]
        else:
            args += ['--version', 'test-release'] if legacy else ['--release', self.release_cid]
        before = {str(path.relative_to(self.home)): path.read_bytes()
                  for path in self.home.rglob('*') if path.is_file()}
        previous_calls = len(self.calls.read_text().splitlines()) if self.calls.exists() else 0
        env = dict(self.env, TEST_CID='test-release') if legacy else self.env
        result = subprocess.run(args, env=env, capture_output=True, text=True, timeout=30)
        if success:
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            if not verify and not legacy:
                calls = self.calls.read_text().splitlines()[previous_calls:]
                self.assertEqual(calls, ['--version'])
                verifier_call = self.verifier_calls.read_text().splitlines()[-1]
                self.assertIn(f'install --release {self.release_cid} ', verifier_call)
                self.assertIn('--trusted-release-keys ', verifier_call)
        else:
            self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertFalse(self.calls.exists(), 'unauthenticated candidate executed')
            after = {str(path.relative_to(self.home)): path.read_bytes()
                     for path in self.home.rglob('*') if path.is_file()}
            self.assertEqual(after, before)
        if verify:
            self.assertFalse(self.transport.exists(), 'verify-only mode contacted IPFS')
        return result

    def test_valid_release_all_platforms(self):
        for os_name, arch, _ in PLATFORMS:
            with self.subTest(os=os_name, arch=arch):
                self.env.update(TEST_OS=os_name, TEST_ARCH=arch)
                self.run_installer(success=True)
                self.assertEqual(self.calls.read_text().splitlines(), ['--version'])
                self.calls.unlink()

    def test_selects_later_openssl_for_manifest_verification(self):
        self.script('openssl', "echo 'LibreSSL 3.3.6'\n")
        self.run_installer(verify=True, success=True)

    def test_selects_later_openssl_for_install(self):
        self.script('openssl', "echo 'LibreSSL 3.3.6'\n")
        self.run_installer(success=True)

    def test_rejects_openssl_that_accepts_invalid_signatures(self):
        self.script('openssl', """if [ "$1" = version ]; then echo 'OpenSSL 3.0.0'; fi
exit 0
""")
        self.run_installer(verify=True, success=True)

    def substituted_release(self, original_root):
        # A and B are different releases signed by the SAME trusted publisher.
        # Authentication of either manifest succeeds independently.
        self.run_installer(verify=True, success=True)
        requested = self.release_cid
        root_a = (self.root / 'root.block').read_bytes()
        for _, _, path in PLATFORMS:
            binary = self.release / 'bin/ww' / path / 'ww'
            binary.write_bytes(binary.read_bytes() + b'\n# distinct valid release B\n')
        self.write_manifest()
        self.run_installer(verify=True, success=True)
        self.assertNotEqual(requested, self.release_cid)
        self.release_cid = self.env['TEST_CID'] = requested
        if original_root:
            (self.root / 'root.block').write_bytes(root_a)
        for mode in ('install', 'explicit-recovery', 'locator-recovery'):
            with self.subTest(mode=mode):
                if mode == 'install':
                    result = self.run_installer()
                else:
                    self.prepare_recovery(b'{"version":1,"release":"'
                                          + requested.encode() + b'"}')
                    flags = ['--release', requested] if mode == 'explicit-recovery' else []
                    result = self.run_recovery(flags, expected_exit=1)
                    self.assertFalse(self.calls.exists(), 'substituted candidate executed')
                self.assertIn('manifest binding' if original_root else 'root CID mismatch',
                              result.stderr)
                self.assertNotIn('Release manifest verified', result.stderr)
                self.assertNotIn('/bin/ww/', self.transport.read_text(),
                                 'binding failure reached candidate download')

    def test_other_valid_release_root_never_executes(self):
        self.substituted_release(original_root=False)

    def test_other_valid_manifest_under_requested_root_never_executes(self):
        self.substituted_release(original_root=True)

    def test_substituted_bootstrap_verifier_never_executes(self):
        verifier = Path(self.env['TEST_VERIFIERS']) / 'bin/ww/linux/x86_64/ww'
        verifier.write_bytes(verifier.read_bytes() + b'\n# corrupted verifier\n')
        result = self.run_installer()
        self.assertIn('Kubo response exceeds byte limit', result.stderr)
        self.assertFalse(self.verifier_calls.exists())

    def test_exact_r2_root_uses_independent_candidate_verifier_pin(self):
        candidate = (self.release / 'bin/ww/linux/x86_64/ww').read_bytes()
        content = self.installer.read_text()
        content, count = re.subn(r'^R2_VERIFIER_CID=b[a-z2-7]+$',
                                 f'R2_VERIFIER_CID={self.release_cid}', content, flags=re.MULTILINE)
        self.assertEqual(count, 1)
        pattern = r'("\$R2_VERIFIER_CID"/linux/x86_64\) )verifier_size=\d+; verifier_hash=[0-9a-f]{64}'

        def pin(digest):
            pinned, count = re.subn(pattern, rf'\g<1>verifier_size={len(candidate)}; verifier_hash={digest}', content)
            self.assertEqual(count, 1)
            self.installer.write_text(pinned)

        pin('0' * 64)
        self.assertIn('Bootstrap verifier checksum mismatch', self.run_installer().stderr)
        pin(hashlib.sha256(candidate).hexdigest())
        result = subprocess.run(['sh', str(self.installer), '--release', self.release_cid,
                                 '--trusted-release-keys', str(self.keys)], env=self.env,
                                capture_output=True, text=True, timeout=30)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(self.calls.read_text().splitlines(), [
            f'install --release {self.release_cid} --trusted-release-keys {self.keys} --json',
            '--version',
        ])
        self.assertFalse(self.verifier_calls.exists())

    def test_root_bytes_must_match_requested_cid_before_candidate_fetch(self):
        root = self.root / 'root.block'
        root.write_bytes(root.read_bytes() + b'\x00')
        result = self.run_installer()
        self.assertIn('root CID mismatch', result.stderr)
        self.assertNotIn('/bin/ww/', self.transport.read_text())
        self.prepare_recovery()
        result = self.run_recovery(['--release', self.release_cid], expected_exit=1)
        self.assertIn('root CID mismatch', result.stderr)
        self.assertFalse(self.calls.exists())

    def test_unsupported_root_cid_profiles_and_noncanonical_padding(self):
        for cid in (cid_text(b'raw root', 0x55), cid_text(b'cbor root', 0x71),
                    'Qm' + 'a' * 44, self.release_cid.upper()):
            with self.subTest(cid=cid):
                self.refuse_before_transport(['--release', cid])
        alphabet = 'abcdefghijklmnopqrstuvwxyz234567'
        # A 36-byte CID has two unused low bits in its last base32 digit.
        index = alphabet.index(self.release_cid[-1])
        self.assertEqual(index % 4, 0)
        self.release_cid = self.env['TEST_CID'] = self.release_cid[:-1] + alphabet[index + 1]
        result = self.run_installer()
        self.assertIn('root CID mismatch', result.stderr)
        self.assertFalse(self.calls.exists())

    def test_malformed_root_membership_never_executes(self):
        manifest = self.manifest.read_bytes()
        raw_hash = cid_bytes(manifest)
        data = pb_field(10, b'\x08\x01')

        def link(name=b'CHECKSUMS.txt', cid=raw_hash, size=None):
            return (pb_field(10, cid) + pb_field(18, name)
                    + b'\x18' + varint(len(manifest) if size is None else size))

        valid_link = link()
        wrapped_link = pb_field(18, valid_link)
        cases = {
            'empty': b'',
            'missing-manifest': pb_field(18, link(b'OTHER')) + data,
            'wrong-manifest-digest': pb_field(18, link(cid=cid_bytes(b'other'))) + data,
            'unixfs-manifest-wrapper': pb_field(18, link(cid=cid_bytes(manifest, 0x70))) + data,
            'wrong-cid-version': pb_field(18, link(cid=b'\x02' + raw_hash[1:])) + data,
            'wrong-multihash': pb_field(18, link(cid=raw_hash[:2] + b'\x13' + raw_hash[3:])) + data,
            'truncated-cid': pb_field(18, link(cid=raw_hash[:-1])) + data,
            'wrong-manifest-size': pb_field(18, link(size=len(manifest) + 1)) + data,
            'duplicate-link': wrapped_link * 2 + data,
            'empty-name': pb_field(18, link(b'')) + data,
            'dot-name': pb_field(18, link(b'.')) + wrapped_link + data,
            'path-name': pb_field(18, link(b'../CHECKSUMS.txt')) + data,
            'nul-name': pb_field(18, link(b'CHECKSUMS.txt\x00')) + data,
            'non-ascii-name': pb_field(18, link(b'\xff')) + wrapped_link + data,
            'unsorted-links': pb_field(18, link(b'Z')) + wrapped_link + data,
            'missing-directory-data': wrapped_link,
            'wrong-directory-data': wrapped_link + pb_field(10, b'\x08\x02'),
            'duplicate-directory-data': wrapped_link + data * 2,
            'interleaved-data': wrapped_link + data + pb_field(18, link(b'Z')),
            'unknown-node-field': wrapped_link + data + b'\x18\x00',
            'unknown-link-field': pb_field(18, valid_link + b'\x20\x00') + data,
            'duplicate-hash': pb_field(18, pb_field(10, raw_hash) + valid_link) + data,
            'duplicate-name': pb_field(18, valid_link + pb_field(18, b'OTHER')) + data,
            'missing-size': pb_field(18, valid_link[:-len(varint(len(manifest))) - 1]) + data,
            'overlong-size': pb_field(18, link(b'0', size=0)[:-1] + b'\x80\x00') + wrapped_link + data,
            'overflow-size': pb_field(18, link(b'0', size=0)[:-1] + b'\xff' * 9 + b'\x02') + wrapped_link + data,
            'nonminimal-length': b'\x12' + bytes([len(valid_link) | 128, 0]) + valid_link + data,
            'overflow-length': b'\x12' + b'\xff' * 10 + b'\x00' + valid_link + data,
            'truncated-link': wrapped_link[:-1],
            'trailing-byte': wrapped_link + data + b'\x00',
            'nested-decoy-link': pb_field(10, wrapped_link) + data,
            'too-many-links': b''.join(pb_field(18, link(f'{i:04d}'.encode()))
                                     for i in range(1024)) + wrapped_link + data,
            'oversized-root': b'\x00' * (2097152 + 1),
        }
        self.prepare_recovery()
        for name, block in cases.items():
            with self.subTest(case=name):
                # The requested CID is genuine for each malformed root. Root
                # hashing alone must not make an ambiguous membership valid.
                self.set_root(block)
                result = self.run_installer()
                self.assertIn('Kubo response exceeds byte limit' if name == 'oversized-root'
                              else 'manifest binding', result.stderr)
                self.run_recovery(['--release', self.release_cid], expected_exit=1)
                self.assertFalse(self.calls.exists())
                self.assertNotIn('/bin/ww/', self.transport.read_text())

    def test_directory_orders_and_opaque_u64_artifact_sizes(self):
        root = manifest_root(self.manifest.read_bytes())
        # Native consumers also accept Data before all Links.
        self.set_root(root[-4:] + root[:-4])
        self.run_installer(success=True)
        self.calls.unlink()
        # The parser must not round or reject canonical unrelated u64 sizes.
        link = (pb_field(10, cid_bytes(b'other')) + pb_field(18, b'Z')
                + b'\x18' + varint(2**64 - 1))
        self.set_root(root[:-4] + pb_field(18, link) + root[-4:])
        self.run_installer(success=True)

    def test_maximum_manifest_remains_a_raw_block(self):
        manifest = self.manifest.read_bytes()
        # Fill with unique short entries, then one entry to reach the bound.
        records = []
        remaining = 1048576 - len(manifest)
        index = 0
        while remaining > 200:
            record = b'0' * 64 + f'  unused/{index}\n'.encode()
            records.append(record)
            remaining -= len(record)
            index += 1
        records.append(b'0' * 64 + b'  ' + b'z' * (remaining - 67) + b'\n')
        self.manifest.write_bytes(manifest + b''.join(records))
        self.assertEqual(self.manifest.stat().st_size, 1048576)
        self.sign()
        self.run_installer(success=True)

    def test_recovery_modified_executable_never_executes(self):
        self.prepare_recovery()
        (self.release / 'bin/ww/linux/x86_64/ww').write_bytes(b'tampered Host')
        result = self.run_recovery(['--release', self.release_cid], expected_exit=1)
        self.assertIn('Checksum mismatch', result.stderr)
        self.assertFalse(self.calls.exists())

    def refuse_before_transport(self, flags):
        before = {str(path.relative_to(self.home)): path.read_bytes()
                  for path in self.home.rglob('*') if path.is_file()}
        result = subprocess.run(['sh', str(INSTALLER), *flags,
                                 '--trusted-release-keys', str(self.keys)],
                                env=self.env, capture_output=True, text=True, timeout=10)
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertFalse(self.transport.exists(), 'refusal contacted IPFS')
        self.assertFalse(self.probes.exists(), 'refusal probed the platform')
        self.assertFalse(self.calls.exists(), 'refusal executed a candidate')
        after = {str(path.relative_to(self.home)): path.read_bytes()
                 for path in self.home.rglob('*') if path.is_file()}
        self.assertEqual(after, before)
        return result

    def automatic_descriptor(self, channel, sizes=None, inventory=None):
        # Encode the small DAG-CBOR fixture and serve the same value as DAG-JSON
        # through the offline Kubo stub. The shell checks the signed CID first.
        def artifact(path):
            data = (self.release / path).read_bytes()
            size = (sizes or {}).get(path, len(data))
            entry = {'path': path, 'size': size, 'root': {'/': cid_text(data, 0x55)}}
            if inventory is not None:
                digest = base64.b64encode(hashlib.sha256(data).digest()).decode().rstrip('=')
                entry['sha256'] = {'/': {'bytes': digest}}
            return entry

        hosts = [{'artifact': artifact(f'bin/ww/{path}/ww')} for _, _, path in PLATFORMS]
        fields = {'schema': 1, 'channel': channel, 'hosts': hosts, 'deployment': {
            'kernel': artifact('fhs/boot/kernel.wasm'), 'status': artifact('fhs/bin/status.wasm')}}
        if inventory is not None:
            fields['schema'] = 2
            fields['deployment'] = {'root': {'/': cid_text(b'fhs')},
                                    'compatibility': 'wetware-host-pid0-p3-v1',
                                    'files': [artifact(path) for path in inventory]}

        def header(major, value):
            if value < 24:
                return bytes([major * 32 + value])
            if value <= 255:
                return bytes([major * 32 + 24, value])
            if value <= 65535:
                return bytes([major * 32 + 25]) + value.to_bytes(2, 'big')
            return bytes([major * 32 + 26]) + value.to_bytes(4, 'big')

        def encode(value):
            if isinstance(value, int):
                return header(0, value)
            if isinstance(value, str):
                text = value.encode()
                return header(3, len(text)) + text
            if isinstance(value, list):
                return header(4, len(value)) + b''.join(map(encode, value))
            if set(value) == {'/'}:
                if isinstance(value['/'], dict):
                    raw = base64.b64decode(value['/']['bytes'] + '=')
                    return header(2, len(raw)) + raw
                cid = value['/'][1:].upper()
                raw = b'\0' + base64.b32decode(cid + '=' * (-len(cid) % 8))
                return header(6, 42) + header(2, len(raw)) + raw
            keys = sorted(value, key=lambda key: (len(key), key))
            return header(5, len(keys)) + b''.join(encode(key) + encode(value[key]) for key in keys)

        block = encode([1, fields])
        cid = cid_text(block, 0x71)
        descriptor = self.root / 'descriptor.cbor'
        descriptor.write_bytes(block)
        dag_json = self.root / 'descriptor.json'
        dag_json.write_text(json.dumps([1, fields]))
        (self.release / 'RELEASE-DESCRIPTOR').write_text(cid + '\n')
        self.env.update(TEST_DESCRIPTOR_CID=cid, TEST_DESCRIPTOR_JSON=str(dag_json),
                        TEST_DESCRIPTOR_BLOCK=str(descriptor))
        self.write_manifest()
        self.set_root(manifest_root(self.manifest.read_bytes(), block))

    def automatic_fixture(self, channel=RELEASE_NAME, inventory=None):
        self.automatic_descriptor(channel, inventory=inventory)
        # Provision ephemeral test trust in a private installer copy.
        content = self.installer.read_text()
        r1_key = (REPO / 'doc/release-keys').read_text().strip()
        self.assertEqual(hashlib.sha256(base64.b64decode(r1_key, validate=True)).hexdigest(),
                         R1_SPKI_SHA256)
        for production, fixture in [(r1_key, self.keys.read_text().strip()),
                                    ('/etc/wetware/release-keys', str(self.root / 'system-keys'))]:
            self.assertIn(production, content)
            content = content.replace(production, fixture)
        installer = self.root / 'install.sh'
        installer.write_text(content)
        self.discovery = self.root / 'resolved'
        self.inspection = {"Entry": {"Value": f"/ipfs/{self.release_cid}"},
                           "Validation": {"Valid": True, "Name": RELEASE_NAME}}
        self.discovery.write_text(json.dumps(self.inspection))
        self.env['TEST_RELEASE_NAME'] = RELEASE_NAME
        self.env['TEST_DISCOVERY'] = str(self.discovery)
        return installer

    def auto_install(self, installer, *args, success=False):
        result = subprocess.run(['sh', str(installer), *args], env=self.env,
                                capture_output=True, text=True, timeout=30)
        if success:
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        else:
            self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertFalse(self.calls.exists(), 'rejected candidate executed')
        return result

    def test_automatic_install_uses_discovered_root_and_embedded_key_all_platforms(self):
        installer = self.automatic_fixture()
        for os_name, arch, path in PLATFORMS:
            with self.subTest(os=os_name, arch=arch):
                self.env.update(TEST_OS=os_name, TEST_ARCH=arch)
                self.auto_install(installer, success=True)
                transport = self.transport.read_text().splitlines()
                self.assertEqual(transport[:2], ['swarm peers', f'name get {RELEASE_NAME}'])
                self.assertIn(f'cat /ipfs/{self.release_cid}/bin/ww/{path}/ww --progress=false', transport)
                calls = self.calls.read_text().splitlines()
                self.assertEqual(calls, ['--version'])
                self.assertIn(f'cat /ipfs/{R1_ROOT}/bin/ww/{path}/ww --progress=false', transport)
                self.assertIn(f'install --release {self.release_cid}', self.verifier_calls.read_text())
                self.calls.unlink()
                self.transport.unlink()

    def test_inventory_requires_independent_verifier_and_fetches_every_file(self):
        extra = self.release / 'fhs/share/example.txt'
        extra.parent.mkdir()
        extra.write_bytes(b'additional signed payload')
        installer = self.automatic_fixture(inventory=[
            'fhs/bin/status.wasm', 'fhs/boot/kernel.wasm', 'fhs/share/example.txt'])
        # A missing pin must never select the legacy verifier.
        installer.write_text(re.sub(r'^INVENTORY_VERIFIER_CID=.*$', 'INVENTORY_VERIFIER_CID=',
                                    installer.read_text(), flags=re.MULTILINE))
        self.assertIn('No independent inventory verifier pinned', self.auto_install(installer).stderr)
        root = self.env['TEST_VERIFIER_ROOT'] = cid_text(b'inventory-verifiers')
        verifiers = {path: Path(self.env['TEST_VERIFIERS']) / 'bin/ww' / path / 'ww'
                     for _, _, path in PLATFORMS}
        pin_inventory_verifiers(installer, root, verifiers)
        verifier = verifiers['linux/x86_64']
        original = verifier.read_bytes()
        verifier.write_bytes(original[:-1] + b'x')
        self.assertIn('Bootstrap verifier checksum mismatch', self.auto_install(installer).stderr)
        self.assertFalse(self.verifier_calls.exists())
        verifier.write_bytes(original)
        for os_name, arch, path in PLATFORMS:
            with self.subTest(path=path):
                self.env.update(TEST_OS=os_name, TEST_ARCH=arch)
                self.transport.unlink()
                self.auto_install(installer, success=True)
                self.assertIn(f'cat /ipfs/{root}/bin/ww/{path}/ww ', self.transport.read_text())
                self.assertIn(f'cat /ipfs/{self.release_cid}/fhs/share/example.txt ', self.transport.read_text())

    def test_inventory_rejects_duplicate_missing_and_unlisted_files(self):
        files = ['fhs/bin/status.wasm', 'fhs/boot/kernel.wasm']
        for paths, message in [(files[:1] * 2, 'incomplete FHS inventory'),
                               ([files[0], *files], 'Invalid authenticated artifact size'),
                               (files[::-1], 'Unsorted')]:
            with self.subTest(paths=paths):
                self.automatic_descriptor(RELEASE_NAME, inventory=paths)
                self.assertIn(message, self.run_installer().stderr)
        (self.release / 'fhs/bin/unlisted').write_bytes(b'extra')
        self.automatic_descriptor(RELEASE_NAME, inventory=files)
        self.assertIn('Unlisted FHS payload', self.run_installer().stderr)
        self.assertFalse(self.verifier_calls.exists())

    def test_inventory_rejects_unsafe_paths_and_sizes_before_download(self):
        files = ['fhs/bin/status.wasm', 'fhs/boot/kernel.wasm']
        for name in ['fhs/bin/.hidden', 'fhs/bin/alias.', 'fhs/bin/Uppercase', 'fhs/bin/' + 'a' * 248]:
            with self.subTest(path=name):
                path = self.release / name
                path.write_bytes(b'file')
                self.automatic_descriptor(RELEASE_NAME, inventory=sorted(files + [name]))
                self.assertIn('Unsafe FHS path', self.run_installer().stderr)
                path.unlink()
        for size in [0, 268435457]:
            with self.subTest(size=size):
                self.automatic_descriptor(RELEASE_NAME, sizes={files[0]: size}, inventory=files)
                self.assertIn('Invalid authenticated artifact size', self.run_installer().stderr)
        self.assertNotIn('/fhs/', self.transport.read_text())
        self.assertFalse(self.verifier_calls.exists())

    def test_full_installer_terminal_captures(self):
        # The signed fixture supplies Kubo transport and the native verifier.
        # The PTY captures echo, combined output and spacing in emission order.
        installer = self.automatic_fixture()
        env = dict(self.env, INSTALL_TEST=str(installer), SHELL='/bin/zsh', TERM='xterm')
        for name in ('CI', 'NO_COLOR', 'NONINTERACTIVE', 'WW_NONINTERACTIVE', 'ZDOTDIR'):
            env.pop(name, None)
        config = self.home / '.zshrc'
        output = piped_terminal(env, timeout=30)
        self.assertIn('Wetware installed successfully!', output)
        self.assertNotIn('Add Wetware to your shell PATH?', output)
        self.assertFalse(config.exists())
        env['WW_CONFIGURE_PATH'] = '1'
        for name in ('accepted', 'bash-with-tcsh', 'declined', 'already-on-path', 'noninteractive'):
            with self.subTest(name=name):
                config.write_bytes(b'# existing config')
                config.chmod(0o600)
                if name == 'noninteractive':
                    result = subprocess.run(['sh'], input=installer.read_bytes(),
                                            env=env, start_new_session=True,
                                            stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                                            timeout=30, check=True)
                    output = result.stdout.decode()
                elif name == 'accepted':
                    if not Path('/bin/zsh').exists():
                        self.skipTest('Zsh unavailable')
                    output = piped_terminal(env, b'y\n', timeout=30, caller='/bin/zsh')
                elif name == 'bash-with-tcsh':
                    output = piped_terminal(dict(env, SHELL='/bin/tcsh'), b'y\n', timeout=30)
                    self.assertIn(b'# Wetware PATH', (self.home / '.cshrc').read_bytes())
                elif name == 'already-on-path':
                    path = str(self.home / '.ww/bin') + os.pathsep + env['PATH']
                    output = piped_terminal(dict(env, PATH=path), timeout=30)
                else:
                    output = piped_terminal(env, b'n\n', timeout=30)
                self.assertEqual(output, (TERMINAL_CAPTURES / (name + '.txt')).read_text())
                if name == 'accepted':
                    self.assertIn(b'# Wetware PATH', config.read_bytes())
                else:
                    self.assertEqual(config.read_bytes(), b'# existing config')

    def test_plain_startup_stages_in_limited_terminals(self):
        installer = self.automatic_fixture()
        env = dict(self.env, INSTALL_TEST=str(installer), SHELL='/bin/zsh', TERM='xterm', CI='1')
        env.pop('NO_COLOR', None)
        stages = (TERMINAL_CAPTURES / 'noninteractive.txt').read_text().split('\n\n', 1)[0]
        for columns, overrides in ((40, {}), (100, {'NO_COLOR': ''}), (100, {'TERM': 'dumb'})):
            with self.subTest(columns=columns, overrides=overrides):
                output = piped_terminal(dict(env, **overrides), timeout=30, columns=columns)
                self.assertEqual(output.split('\n\n', 1)[0], stages)

    def test_native_warning_and_failure_remain_visible(self):
        note = ('Host, baseline FHS, and identity only. '
                'Register a daemon separately with ww daemon install.')
        self.env['TEST_INSTALL_REPORT'] = json.dumps({'warnings': [note, 'fixture install warning']})
        result = self.run_installer(success=True)
        self.assertNotIn('Resolving signed release', result.stderr)
        self.assertIn('fixture install warning', result.stderr)
        self.assertNotIn(note, result.stderr)
        self.assertNotIn('{"warnings"', result.stdout)
        self.assertNotIn('ww fixture version', result.stdout)
        self.calls.unlink()
        self.env['TEST_VERIFIER_FAILURE'] = 'fixture verifier failure'
        result = self.run_installer()
        self.assertEqual(result.returncode, 27)
        self.assertIn('fixture verifier failure', result.stderr)
        self.assertNotIn('Next steps', result.stdout)

    def test_embedded_key_permissions_with_group_writable_umask(self):
        installer = self.automatic_fixture()
        observed = self.root / 'observed-key'
        result = subprocess.run(['sh', str(installer)], umask=0o002,
                                env=dict(self.env, TEST_CAPTURE_KEY=str(observed)),
                                capture_output=True, text=True, timeout=30)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(observed.stat().st_mode & 0o777, 0o600)

    def test_invalid_ipns_and_malformed_targets_never_fetch_release_content(self):
        installer = self.automatic_fixture()
        valid = self.discovery.read_bytes()
        malformed = [b'', b'{', b'x' * 10241]
        for changes in ({"Valid": False, "Reason": "record is expired"},
                        {"Valid": False, "Reason": "signature verification failed"},
                        {"Valid": 1}, {"Name": "wrong signer"}):
            verdict = dict(self.inspection["Validation"], **changes)
            malformed.append(json.dumps(dict(self.inspection, Validation=verdict)).encode())
        for path in ("/ipns/" + RELEASE_NAME, "/ipfs/" + self.release_cid + "/child",
                     "/ipfs/" + self.release_cid + "\n", "/ipfs/" + self.release_cid[:-1] + "b"):
            malformed.append(json.dumps(dict(self.inspection, Entry={"Value": path})).encode())
        for index, data in enumerate(malformed):
            with self.subTest(case=index):
                self.discovery.write_bytes(data)
                result = self.auto_install(installer)
                self.assertNotIn('Verifying release manifest', result.stderr)
                self.assertFalse(any(op.startswith(('cat ', 'block '))
                                     for op in self.transport.read_text().splitlines()))
                self.transport.unlink()
        self.discovery.write_bytes(valid)
        self.env['TEST_RESOLVE_STATUS'] = '1'
        result = self.auto_install(installer)
        self.assertEqual(result.stderr.splitlines(), [
            'Installing Wetware...', 'Resolving signed release...',
            'Error: Cannot fetch ww-release. Check Kubo connectivity and support for ipfs name get.',
        ])
        self.assertNotIn('cat ', self.transport.read_text())

    def test_signed_release_for_another_channel_cannot_start_verifier(self):
        installer = self.automatic_fixture(channel='k' * 62)
        self.auto_install(installer)
        self.assertFalse(self.verifier_calls.exists())

    def test_large_existing_transport_log_does_not_limit_metadata_fetch(self):
        installer = self.automatic_fixture()
        self.transport.write_bytes(b'x' * (1024 * 1024 + 1))
        self.auto_install(installer, success=True)

    def test_oversized_descriptor_binding_refused_before_verifier(self):
        installer = self.automatic_fixture()
        (self.release / 'RELEASE-DESCRIPTOR').write_bytes(b'x' * 129)
        result = self.auto_install(installer)
        self.assertIn('Kubo response exceeds byte limit', result.stderr)
        self.assertFalse(self.verifier_calls.exists())

    def test_shell_enforces_signed_artifact_size_before_execution(self):
        self.automatic_descriptor(RELEASE_NAME)
        path = self.release / 'bin/ww/linux/x86_64/ww'
        original = path.read_bytes()
        for data, reason in ((original + b'x', 'Kubo response exceeds byte limit'),
                             (original[:-1], 'Authenticated size mismatch')):
            with self.subTest(reason=reason):
                path.write_bytes(data)
                result = self.run_installer()
                self.assertIn(reason, result.stderr)
                self.assertFalse(self.verifier_calls.exists())

    def test_shell_refuses_signed_size_above_local_host_limit_before_fetch(self):
        path = 'bin/ww/linux/x86_64/ww'
        self.automatic_descriptor(RELEASE_NAME, sizes={path: 1073741825})
        result = self.run_installer()
        self.assertIn('Invalid authenticated artifact size for ' + path, result.stderr)
        self.assertNotIn('/' + path, self.transport.read_text())

    def test_shell_enforces_signature_byte_limit(self):
        self.signature.write_bytes(self.signature.read_bytes() + b'x')
        result = self.run_installer()
        self.assertIn('Kubo response exceeds byte limit', result.stderr)
        self.assertNotIn('block get', self.transport.read_text())

    def slow_manifest(self, deadline=None):
        stage = self.root / 'temp'
        stage.mkdir()
        self.env['TMPDIR'] = str(stage)
        self.env['TEST_PID'] = str(self.root / 'ipfs.pid')
        if deadline:
            # Shorten only the fixture transfer. Kubo preflight and unrelated
            # reads still use the normal deadline on a loaded test machine.
            setting = {'total': 'total_seconds = 300', 'idle': 'idle_seconds = 30'}[deadline]
            self.installer.write_text(self.installer.read_text().replace(
                setting, setting + f'\nif sys.argv[4:6] == ["cat", "/ipfs/{self.release_cid}/CHECKSUMS.txt"]:\n'
                f'    {deadline}_seconds = 1', 1))
        responder = self.root / 'manifest.py'
        responder.write_text(
            'import fcntl, os, time\n'
            'from pathlib import Path\n'
            'marker = Path(os.environ["TEST_PID"])\n'
            'lock = marker.with_suffix(".lock").open("w")\n'
            'fcntl.flock(lock, fcntl.LOCK_EX)\n'
            'if os.fork() == 0:\n'
            '    time.sleep(20)\n'
            '    os._exit(0)\n'
            'marker.write_text(str(os.getpid()))\n'
            'while True:\n'
            '    if os.environ.get("TEST_TRICKLE"): os.write(1, b"x")\n'
            '    time.sleep(0.05)\n')
        original = self.stubs / 'fixture-ipfs'
        (self.stubs / 'ipfs').rename(original)
        self.env.update(TEST_ORIGINAL_IPFS=str(original), TEST_RESPONDER=str(responder))
        self.script('ipfs', """
if [ "$1" = cat ] && [ "$2" = "/ipfs/$TEST_CID/CHECKSUMS.txt" ]; then
  exec python3 "$TEST_RESPONDER"
fi
exec "$TEST_ORIGINAL_IPFS" "$@"
""")

    def assert_transfer_cleanup(self):
        self.assertEqual(list(Path(self.env['TMPDIR']).iterdir()), [])
        marker = Path(self.env['TEST_PID'])
        with self.assertRaises(ProcessLookupError):
            os.kill(int(marker.read_text()), 0)
        # Both the command and its helper held this open file description.
        with marker.with_suffix('.lock').open() as released:
            fcntl.flock(released, fcntl.LOCK_EX | fcntl.LOCK_NB)
        self.assertFalse(self.verifier_calls.exists())

    def test_shell_idle_deadline_reaps_kubo_and_removes_staging(self):
        self.slow_manifest('idle')
        result = self.run_installer()
        self.assertIn('no-progress deadline', result.stderr)
        self.assertIn('IPFS daemon is running and connected', result.stderr)
        self.assert_transfer_cleanup()

    def test_shell_total_deadline_reaps_progressing_kubo_and_removes_staging(self):
        self.slow_manifest('total')
        self.env['TEST_TRICKLE'] = '1'
        self.assertIn('total deadline', self.run_installer().stderr)
        self.assert_transfer_cleanup()

    def test_cancelled_shell_reaps_kubo_and_removes_staging(self):
        self.slow_manifest()
        with subprocess.Popen(['sh', str(self.installer), '--release', self.release_cid,
                               '--trusted-release-keys', str(self.keys)], env=self.env,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE) as installer:
            try:
                end = time.monotonic() + 10
                while not Path(self.env['TEST_PID']).exists():
                    self.assertIsNone(installer.poll())
                    self.assertLess(time.monotonic(), end)
                    time.sleep(.025)
                installer.terminate()
                installer.communicate(timeout=5)
                self.assertNotEqual(installer.returncode, 0)
            finally:
                installer.kill()
        self.assert_transfer_cleanup()
        self.assertEqual(list(self.home.iterdir()), [self.home / 'sentinel'])

    def test_changed_descriptor_cannot_start_verifier(self):
        installer = self.automatic_fixture()
        block = Path(self.env['TEST_DESCRIPTOR_BLOCK'])
        block.write_bytes(bytes(len(block.read_bytes())))
        self.auto_install(installer)
        self.assertFalse(self.verifier_calls.exists())

    def test_explicit_install_and_verify_require_external_keyring(self):
        installer = self.automatic_fixture()
        self.auto_install(installer, '--release', self.release_cid)
        self.assertNotIn('name get', self.transport.read_text())
        self.auto_install(installer, '--verify-manifest', str(self.manifest),
                          '--signature', str(self.signature))

    def test_openssl_lookup_before_kubo(self):
        installer = self.isolated_installer()
        self.env['TEST_ID_STATUS'] = '1'
        self.script('openssl', "echo 'LibreSSL 3.3.6'")
        real = shutil.which('openssl')
        for prefix in ('usr', 'opt/local/libexec/openssl3', 'brew/opt/openssl@3'):
            with self.subTest(prefix=prefix):
                directory = self.root / prefix / 'bin'
                directory.mkdir(parents=True)
                (directory / 'openssl').symlink_to(real)
                if prefix.startswith('brew/'):
                    self.env['PATH'] = str(self.stubs)
                    self.script('brew', """[ "$*" = "--prefix openssl@3" ] || exit 1
echo "$TEST_PREFIX" """)
                    self.env['TEST_PREFIX'] = str(directory.parent)
                else:
                    self.env['PATH'] = os.pathsep.join((str(self.stubs), str(directory)))
                self.auto_install(installer)
                self.assertEqual(self.transport.read_text().splitlines(), ['swarm peers'])
                self.transport.unlink()

    def isolated_installer(self):
        installer = self.automatic_fixture()
        # Isolate PATH and Homebrew fallbacks even on developer machines.
        script = installer.read_text()
        for prefix in ('/opt/homebrew', '/usr/local'):
            script = script.replace(prefix + '/opt/openssl@3', str(self.root / 'absent'))
        installer.write_text(script)
        for name in ('sh', 'mktemp', 'rm', 'python3'):
            (self.stubs / name).symlink_to(shutil.which(name))
        self.env['PATH'] = str(self.stubs)
        return installer

    def test_prerequisites_stop_before_discovery(self):
        installer = self.isolated_installer()
        repo = self.root / 'custom-repo'
        self.env['IPFS_PATH'] = str(repo)
        self.env['TEST_ID_STATUS'] = '1'

        def check(message, fix, calls=()):
            result = self.auto_install(installer)
            self.assertIn(message, result.stderr)
            self.assertIn(fix, result.stderr)
            self.assertIn('rerun', result.stderr)
            self.assertNotIn('Resolving signed release', result.stderr)
            actual = self.transport.read_text().splitlines() if self.transport.exists() else []
            self.assertEqual(actual, list(calls))
            self.transport.unlink(missing_ok=True)
            self.assertFalse(self.verifier_calls.exists())
            self.assertFalse((self.home / '.ww').exists())

        check('OpenSSL not found', 'Install OpenSSL 3')
        self.script('openssl', "echo 'LibreSSL 3.3.6'")
        check('Incompatible OpenSSL', 'Ed25519')
        self.script('openssl', """if [ "$1" = version ]; then echo 'OpenSSL 3.0.0'; fi
exit 0""")
        check('Incompatible OpenSSL', 'Ed25519')
        (self.stubs / 'openssl').unlink()
        (self.stubs / 'openssl').symlink_to(shutil.which('openssl'))
        ipfs = self.stubs / 'ipfs'
        saved = ipfs.rename(self.root / 'ipfs')
        check('Kubo not found', 'https://docs.ipfs.tech/install/command-line/')
        saved.rename(ipfs)
        check('Kubo repository is not initialized', 'ipfs init --empty-repo', ['swarm peers'])
        self.assertFalse(repo.exists())
        repo.mkdir()
        (repo / 'config').touch()
        check('Cannot reach the Kubo daemon', 'ipfs daemon', ['swarm peers'])

    def test_automatic_discovery_requires_supported_platform(self):
        installer = self.automatic_fixture()
        self.env.update(TEST_ID_STATUS='0', TEST_ARCH='riscv64')
        result = self.auto_install(installer)
        self.assertIn('Unsupported architecture', result.stderr)
        self.assertFalse(self.transport.exists())

    def test_automatic_discovery_refuses_existing_consumer_state(self):
        installer = self.automatic_fixture()
        state = self.home / '.ww/release-consumer'
        state.parent.mkdir()
        state.mkdir()
        self.auto_install(installer)
        state.rmdir()
        state.symlink_to('missing')
        self.auto_install(installer)
        self.assertTrue(state.is_symlink())

    def test_configured_keyring_excludes_embedded_authority(self):
        installer = self.automatic_fixture()
        system_keys = self.root / 'system-keys'
        system_keys.write_bytes(self.other_keys.read_bytes())
        self.auto_install(installer)
        self.auto_install(installer, '--trusted-release-keys', str(self.keys), success=True)
        self.calls.unlink()
        system_keys.unlink()
        system_keys.symlink_to('missing')
        self.auto_install(installer)
        system_keys.unlink()
        self.auto_install(installer, '--trusted-release-keys', str(system_keys))

    def test_automatic_install_rejects_missing_signature_and_substituted_bytes(self):
        installer = self.automatic_fixture()
        signature = self.signature.read_bytes()
        self.signature.unlink()
        self.auto_install(installer)
        sign_manifest(self.other_private, self.manifest)
        (self.release / 'release-keys').write_bytes(self.other_keys.read_bytes())
        result = self.auto_install(installer)
        self.assertEqual(result.stderr.splitlines(), [
            'Installing Wetware...', 'Resolving signed release...', 'Verifying release manifest...',
            'Error: Release manifest authentication failed',
        ])
        self.signature.write_bytes(signature)
        binary = self.release / 'bin/ww/linux/x86_64/ww'
        binary.write_bytes(bytes(binary.stat().st_size))
        result = self.auto_install(installer)
        self.assertIn('Checksum mismatch', result.stderr)
        self.assertNotIn('/release-keys', self.transport.read_text())

    def test_release_rejects_paths_and_malformed_cids_before_transport(self):
        for value in ('test-release', '/ipfs/' + self.release_cid, '/ipns/untrusted',
                      self.release_cid + '/other', self.release_cid + '?query',
                      self.release_cid[:-1], self.release_cid + 'a', self.release_cid[:-1] + '0',
                      self.release_cid + '\n' + self.release_cid, ' ', '--recover'):
            with self.subTest(value=value):
                self.refuse_before_transport(['--release', value])

    def test_retired_version_option_has_no_alias(self):
        self.refuse_before_transport(['--version', 'test-release'])

    def test_recovery_requires_pending_journal_before_transport(self):
        for flags in (['--recover', '--timeout-secs', '15'], ['--recover', '--timeout-secs', '15', '--release', 'test-release']):
            with self.subTest(flags=flags):
                result = self.refuse_before_transport(flags)
                self.assertIn('pending Host upgrade', result.stderr)

    def test_recovery_requires_positive_timeout_before_transport(self):
        self.prepare_recovery()
        for flags in ([], ['--timeout-secs', '0'], ['--timeout-secs', '-1'],
                      ['--timeout-secs', 'NaN'], ['--timeout-secs', '1.5'],
                      ['--timeout-secs', '4294967296'],
                      ['--timeout-secs', '18446744073709551616'],
                      ['--timeout-secs']):
            with self.subTest(flags=flags):
                result = self.refuse_before_transport(['--recover', '--release', self.release_cid, *flags])
                self.assertIn('--timeout-secs', result.stderr)

    def native_endpoint(self, resource='CHECKSUMS.txt'):
        server = ReleaseMetadataServer()
        self.addCleanup(server.close)
        request = ('/api/v0/cat', f'/ipfs/{self.release_cid}/{resource}')
        self.env['TEST_NATIVE_RESOURCE'] = resource
        server.routes[request] = b'fixture'
        probe = self.stubs / 'probe'
        probe.write_text("""#!/usr/bin/env python3
import os, urllib.request
path = '/api/v0/cat?arg=/ipfs/' + os.environ['TEST_CID'] + '/' + os.environ['TEST_NATIVE_RESOURCE']
req = urllib.request.Request(os.environ['IPFS_API'] + path, method='POST')
with urllib.request.urlopen(req, timeout=10) as response:
    assert response.read() == b'fixture'
""")
        probe.chmod(0o755)
        self.env['TEST_NATIVE_PROBE'] = str(probe)
        return server, request

    def test_install_forwards_configured_ipfs_endpoint(self):
        server, request = self.native_endpoint()
        self.env['IPFS_API'] = server.endpoint
        self.run_installer(success=True)
        self.assertEqual(server.requests, [request])

    def test_native_reread_rejects_oversize_and_cleans_up(self):
        server, request = self.native_endpoint('CHECKSUMS.txt.sig')
        stage = self.root / 'native-stage'
        stage.mkdir()
        self.env.update(IPFS_API=server.endpoint, TMPDIR=str(stage))
        server.routes[request] = b'x' * 65
        self.assertIn('native Kubo response exceeds byte limit', self.run_installer().stderr)
        self.assertEqual(list(stage.iterdir()), [])
        server.routes[request] = b'fixture'
        self.run_installer(success=True)
        self.assertEqual(server.requests, [request, request])

    def test_native_reread_stall_and_total_deadlines(self):
        from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
        from threading import Thread

        # The pinned verifier reads the same immutable resource through a
        # separate endpoint after shell staging has completed.
        self.native_endpoint()
        self.installer.write_text(self.installer.read_text().replace(
            'total_seconds, idle_seconds = 300, 30', 'total_seconds, idle_seconds = 2, 1'))
        for progressing in (False, True):
            with self.subTest(progressing=progressing):
                class Handler(BaseHTTPRequestHandler):
                    def do_POST(self):
                        self.send_response(200)
                        self.end_headers()
                        try:
                            for _ in range(80):
                                if progressing:
                                    self.wfile.write(b'x')
                                time.sleep(0.06)
                        except OSError:
                            pass

                    def log_message(self, *_):
                        pass

                with ThreadingHTTPServer(('127.0.0.1', 0), Handler) as server:
                    thread = Thread(target=server.serve_forever)
                    thread.start()
                    try:
                        self.env['IPFS_API'] = f'http://127.0.0.1:{server.server_port}'
                        result = self.run_installer()
                        deadline = 'total' if progressing else 'no-progress'
                        self.assertIn(f'native Kubo transfer exceeded {deadline} deadline', result.stderr)
                    finally:
                        server.shutdown()
                        thread.join()

    def prepare_recovery(self, pointer=None):
        root = self.home / '.ww'
        root.mkdir(exist_ok=True)
        (root / 'host-upgrade.json').write_bytes(b'pending generation sentinel')
        if pointer is not None:
            (root / 'installed-release.json').write_bytes(pointer)

    def test_recovery_requires_canonical_local_locator_or_explicit_release(self):
        self.prepare_recovery()
        cases = [None, b'', b'{}', b'{"version":1,"release":""}',
                 b'{"version":2,"release":"' + self.release_cid.encode() + b'"}',
                 b'{"version":1,"release":"' + self.release_cid.encode() + b'"}\n',
                 b'{"release":"' + self.release_cid.encode() + b'","version":1}',
                 b'{"version":1,"release":"/ipns/untrusted"}',
                 b'{"version":1,"release":"' + self.release_cid.encode() + b'","extra":true}',
                 b'X' * 1025, b'{"version":1,"release":"' + self.release_cid.encode() + b'"}\x00']
        pointer = self.home / '.ww/installed-release.json'
        for contents in cases:
            with self.subTest(contents=contents):
                if contents is not None:
                    pointer.write_bytes(contents)
                result = self.refuse_before_transport(['--recover', '--timeout-secs', '15'])
                self.assertIn('--release', result.stderr)
        pointer.unlink()
        pointer.symlink_to(self.manifest)
        self.refuse_before_transport(['--recover', '--timeout-secs', '15'])

    def test_recovery_rejects_symlinked_journal_before_transport(self):
        self.prepare_recovery()
        journal = self.home / '.ww/host-upgrade.json'
        journal.unlink()
        journal.symlink_to(self.manifest)
        self.refuse_before_transport(['--recover', '--timeout-secs', '15', '--release', self.release_cid])

    def run_recovery(self, flags=(), expected_exit=0):
        self.env['TEST_CID'] = self.release_cid
        before = {str(path.relative_to(self.home)): path.read_bytes()
                  for path in self.home.rglob('*') if path.is_file()}
        result = subprocess.run(['sh', str(INSTALLER), '--recover', '--timeout-secs', '15', *flags,
                                 '--trusted-release-keys', str(self.keys)],
                                env=self.env, capture_output=True, text=True, timeout=30)
        self.assertEqual(result.returncode, expected_exit, result.stdout + result.stderr)
        after = {str(path.relative_to(self.home)): path.read_bytes()
                 for path in self.home.rglob('*') if path.is_file()}
        self.assertEqual(after, before)
        self.assertFalse((self.home / '.ww/bin').exists(), 'recovery invoked install')
        return result

    def test_recovery_handoff_fetches_only_authenticated_host_all_platforms(self):
        self.prepare_recovery(b'{"version":1,"release":"' + self.release_cid.encode() + b'"}')
        for os_name, arch, path in PLATFORMS:
            with self.subTest(os=os_name, arch=arch):
                self.env.update(TEST_OS=os_name, TEST_ARCH=arch)
                self.run_recovery()
                self.assertEqual(self.calls.read_text().splitlines(), [
                    f'upgrade --recover-only --release {self.release_cid} '
                    f'--timeout-secs 15 --trusted-release-keys {self.keys}'])
                self.assertEqual(self.transport.read_text().splitlines(), [
                    'swarm peers', f'cat /ipfs/{self.release_cid}/CHECKSUMS.txt --progress=false',
                    f'cat /ipfs/{self.release_cid}/CHECKSUMS.txt.sig --progress=false',
                    f'block get {self.release_cid}',
                    f'cat /ipfs/{self.release_cid}/bin/ww/{path}/ww --progress=false'])
                self.calls.unlink()
                self.transport.unlink()

    def test_recovery_explicit_release_propagates_native_refusal_and_endpoint(self):
        self.prepare_recovery(b'invalid pointer bypassed by explicit selection')
        self.env['TEST_RECOVERY_EXIT'] = '43'
        server, request = self.native_endpoint()
        self.run_recovery(['--release', self.release_cid, '--ipfs-url', server.endpoint],
                          expected_exit=43)
        self.assertEqual(server.requests, [request])
        self.assertEqual(len(self.calls.read_text().splitlines()), 1)

    def test_recovery_explicit_release_uses_ipfs_api_without_local_pointer(self):
        self.prepare_recovery()
        server, request = self.native_endpoint()
        self.env['IPFS_API'] = server.endpoint
        self.run_recovery(['--release', self.release_cid])
        self.assertEqual(server.requests, [request])

    def test_recovery_authentication_failure_does_not_execute(self):
        self.prepare_recovery()
        self.signature.write_bytes(b'\x01' * 64)
        self.run_recovery(['--release', self.release_cid], expected_exit=1)
        self.assertFalse(self.calls.exists())

    def test_recovery_conflicts_with_manifest_verification(self):
        result = self.refuse_before_transport(['--recover', '--verify-manifest', str(self.manifest),
                                              '--signature', str(self.signature)])
        self.assertIn('cannot combine', result.stderr)

    def test_inherited_temporary_directory_is_never_removed(self):
        directory = self.root / 'unrelated-state'
        directory.mkdir()
        sentinel = directory / 'sentinel'
        sentinel.write_bytes(b'private unrelated state')
        self.env['WW_TMPDIR'] = str(directory)
        self.refuse_before_transport(['--recover', '--timeout-secs', '15'])
        self.assertTrue(directory.exists(), 'cleanup removed inherited WW_TMPDIR')
        self.assertEqual(sentinel.read_bytes(), b'private unrelated state')

    def test_legacy_consumer_accepts_signed_tree(self):
        # Frozen pre-authentication installer ignores the new detached signature.
        # This proves producer-first compatibility, not legacy consumer security.
        self.run_installer(success=True, legacy=True)
        self.assertEqual(len(self.calls.read_text().splitlines()), 3)

    def test_small_order_keys_and_signature_points_fail(self):
        ys = [
            '00' * 32,
            '01' + '00' * 31,
            '26e8958fc2b227b045c3f489f2ef98f0d5dfac05d3c63339b13802886d53fc05',
            'c7176a703d4dd84fba3c0b760d10670f2a2053fa2c39ccc64ec7fd7792ac037a',
            'ec' + 'ff' * 30 + '7f',
            'ed' + 'ff' * 30 + '7f',
            'ee' + 'ff' * 30 + '7f',
        ]
        original_key = self.keys.read_bytes()
        original_signature = self.signature.read_bytes()
        # R=identity, S=0 is a universal forgery for an identity public key
        # under OpenSSL alone. The installer must reject that provisioned key.
        forgery = bytes.fromhex('01' + '00' * 63)
        for y in ys:
            for sign_bit in (0, 128):
                point = bytes.fromhex(y)
                point = point[:-1] + bytes([point[-1] | sign_bit])
                with self.subTest(point=point.hex()):
                    self.keys.write_bytes(base64.b64encode(
                        bytes.fromhex('302a300506032b6570032100') + point) + b'\n')
                    # A valid R isolates rejection of the keyring, including a
                    # weak second key after an otherwise successful signature.
                    self.signature.write_bytes(original_signature)
                    result = self.run_installer(verify=True)
                    self.assertIn('Weak Ed25519 release point', result.stderr)
                    self.keys.write_bytes(original_key + self.keys.read_bytes())
                    result = self.run_installer(verify=True)
                    self.assertIn('Weak Ed25519 release point', result.stderr)
                    self.keys.write_bytes(original_key)
                    self.signature.write_bytes(point + original_signature[32:])
                    result = self.run_installer(verify=True)
                    self.assertIn('Weak Ed25519 release point', result.stderr)
        self.keys.write_bytes(base64.b64encode(
            bytes.fromhex('302a300506032b6570032100') + bytes.fromhex('01' + '00' * 31)) + b'\n')
        self.signature.write_bytes(forgery)
        self.run_installer(verify=True)

    def test_verify_only_authenticates_without_transport(self):
        self.run_installer(verify=True, success=True)
        self.assertFalse(self.calls.exists())

    def test_manifest_modification(self):
        self.manifest.write_bytes(self.manifest.read_bytes().replace(b'fhs', b'FHS'))
        self.run_installer()

    def test_modified_artifact(self):
        (self.release / 'bin/ww/linux/x86_64/ww').write_bytes(b'evil')
        self.run_installer()

    def test_attacker_generated_checksums(self):
        (self.release / 'bin/ww/linux/x86_64/ww').write_bytes(b'evil')
        self.write_manifest()
        self.sign(self.other_private)
        self.run_installer()

    def test_wrong_trusted_key(self):
        self.run_installer(keys=self.other_keys)

    def test_fetched_public_key_is_not_a_trust_anchor(self):
        (self.release / 'release-keys').write_bytes(self.other_keys.read_bytes())
        self.sign(self.other_private)
        self.run_installer()
        calls = self.transport.read_text() if self.transport.exists() else ''
        self.assertNotIn('/release-keys', calls)

    def test_missing_manifest_and_signature(self):
        for path in (self.manifest, self.signature):
            with self.subTest(path=path.name):
                data = path.read_bytes()
                path.unlink()
                self.run_installer()
                path.write_bytes(data)

    def test_malformed_signature(self):
        original = self.signature.read_bytes()
        for data in (b'', original[:-1], original + b'\n', b'X' * 64,
                     base64.b64encode(original), b'\0' * 64):
            with self.subTest(length=len(data)):
                self.signature.write_bytes(data)
                self.run_installer()
        self.signature.write_bytes(original)

    def test_missing_platform_entry_and_payload(self):
        original = self.manifest.read_bytes()
        self.manifest.write_bytes(b''.join(line for line in original.splitlines(keepends=True)
                                          if b'bin/ww/linux/x86_64/ww' not in line))
        self.sign()
        self.run_installer()
        self.manifest.write_bytes(original)
        self.sign()
        (self.release / 'bin/ww/linux/x86_64/ww').unlink()
        self.run_installer()

    def test_signed_digest_mismatch_and_malformed_manifests(self):
        original = self.manifest.read_bytes()
        record = original.splitlines(keepends=True)[1]
        digest = b'0' * 64
        cases = [original.replace(b'# sha256', b'# blake3'),
                 original.replace(b'# sha256', b'# SHA256'),
                 original[9:], original + record, original[:-1],
                 original.replace(b'\n', b'\r\n'), b'# sha256\n',
                 b'# sha256\n' + digest + b'  ../escape\n',
                 b'# sha256\n' + digest + b'  /absolute\n',
                 b'# sha256\n' + digest + b'  fhs\n',
                 b'# sha256\n' + digest + b'  fhs//name\n',
                 b'# sha256\n' + digest + b'  fhs/./name\n',
                 b'# sha256\n' + digest + b'  fhs/../name\n',
                 b'# sha256\n' + digest + b'  fhs/name with space\n',
                 b'# sha256\n' + digest + b'  fhs/name\x00\n',
                 b'# sha256\n' + b'A' * 64 + b'  fhs/name\n',
                 b'# sha256\n' + digest + b' *fhs/name\n',
                 b'# sha256\n' + b'x' * (1024 * 1024)]
        for index, data in enumerate(cases):
            with self.subTest(case=index):
                self.manifest.write_bytes(data)
                self.sign()
                self.run_installer(verify=True)

    def test_rotation_overlap_and_retirement(self):
        overlap = self.root / 'overlap'
        overlap.write_bytes(self.keys.read_bytes() + self.other_keys.read_bytes())
        self.run_installer(verify=True, success=True, keys=overlap)
        self.sign(self.other_private)
        self.run_installer(verify=True, success=True, keys=overlap)
        self.run_installer(verify=True, success=True, keys=self.other_keys)
        self.run_installer(verify=True, keys=self.keys)
        self.sign()
        self.run_installer(verify=True, keys=self.other_keys)

    def test_malformed_keyrings(self):
        original = self.keys.read_bytes()
        wrong_der = base64.b64encode(b'X' * 44) + b'\n'
        for data in (b'', original[:-1], original + original,
                     original + self.other_keys.read_bytes() + original,
                     b'not base64\n', wrong_der, original + b'\n',
                     original.replace(b'\n', b'\r\n'), b' ' + original):
            with self.subTest(keyring=data):
                self.keys.write_bytes(data)
                self.run_installer(verify=True)
        self.keys.unlink()
        self.run_installer(verify=True)

    def test_failed_transport_never_executes(self):
        for path in ('CHECKSUMS.txt', 'CHECKSUMS.txt.sig', 'root', 'fhs/bin/status.wasm'):
            with self.subTest(path=path):
                self.env['FAIL_FETCH'] = path
                self.run_installer()



if __name__ == '__main__':
    unittest.main(verbosity=2)
