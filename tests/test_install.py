#!/usr/bin/env python3
"""Real Host installer tests. Only IPFS transport uses a local fixture."""
import argparse
import base64
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import stat
import subprocess
import tempfile
import unittest
from release_auth_fixture import (bootstrap_arguments, cid_text, generate_key,
                                  manifest_root, package_file_cid, package_release,
                                  pin_fixture_verifiers, pin_inventory_verifiers, R1_ROOT,
                                  ReleaseMetadataServer, sign_manifest)

REPO = Path(__file__).resolve().parents[1]
parser = argparse.ArgumentParser()
parser.add_argument('--binary', type=Path, required=True)
parser.add_argument('--fhs', type=Path, required=True)
parser.add_argument('--package-tool', type=Path, required=True)
args, remaining = parser.parse_known_args()
BINARY = args.binary.resolve(strict=True)
FHS = args.fhs.resolve(strict=True)
PACKAGE_TOOL = args.package_tool.resolve(strict=True)
HOST_PATH = 'bin/ww/{}/{}/ww'.format(
    'macos' if platform.system() == 'Darwin' else 'linux',
    'aarch64' if platform.machine() in ('arm64', 'aarch64') else 'x86_64')
VERIFIER_ROOT = cid_text(b'independent verifier fixture')
PAYLOADS = [HOST_PATH, *sorted('fhs/' + p.relative_to(FHS).as_posix()
                              for p in FHS.rglob('*') if p.is_file())]


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


class Installation(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tools = tempfile.TemporaryDirectory(prefix='ww-install-tools-')
        cls.addClassCleanup(cls.tools.cleanup)
        cls.package_tool = Path(cls.tools.name) / 'ww-release-package'
        # Artifact download does not retain executable mode. Change only a
        # private fixture copy, preserving the supplied artifact bytes.
        shutil.copyfile(PACKAGE_TOOL, cls.package_tool)
        cls.package_tool.chmod(0o700)
        # Package the unchanged real inputs once. Each case gets independent
        # files below; corrupting one case must not change this signed seed.
        cls.seed = Path(cls.tools.name) / 'seed'
        private, trusted_keys = generate_key(cls.seed / 'release-keys')
        release = cls.seed / 'release'
        (release / HOST_PATH).parent.mkdir(parents=True)
        shutil.copy2(BINARY, release / HOST_PATH)
        target = {'bin/ww/linux/aarch64/ww': 'aarch64-unknown-linux-gnu',
                  'bin/ww/linux/x86_64/ww': 'x86_64-unknown-linux-gnu',
                  'bin/ww/macos/aarch64/ww': 'aarch64-apple-darwin',
                  'bin/ww/macos/x86_64/ww': 'x86_64-apple-darwin'}[HOST_PATH]
        cls.targets = [target]
        if target == 'x86_64-unknown-linux-gnu':
            alias = release / 'bin/ww/linux/musl-x86_64/ww'
            alias.parent.mkdir(parents=True)
            shutil.copy2(BINARY, alias)
            cls.targets.append('x86_64-unknown-linux-musl')
        shutil.copytree(FHS, release / 'fhs')
        package = package_release(cls.package_tool, release, cls.seed / 'spool',
                                  private, trusted_keys, cls.targets,
                                  command_runner=cls.package_command)
        verifiers = {HOST_PATH.removeprefix('bin/ww/').removesuffix('/ww'): BINARY}
        cls.installer = pin_fixture_verifiers(REPO / 'scripts/install.sh',
                                             Path(cls.tools.name) / 'install.sh', verifiers)
        pin_inventory_verifiers(cls.installer, VERIFIER_ROOT, verifiers)
        cls.seed_cid = package['root']
        shutil.copyfile(cls.seed / 'spool/blocks' / cls.seed_cid, cls.seed / 'root.block')

    @staticmethod
    def package_command(stage, command):
        # Finalization authenticates the full debug Host repeatedly. The real
        # CI fixture exceeds 90 seconds; this is setup, not an installer deadline.
        timeout = 300 if stage == 'package-finalize' else 90
        return subprocess.run(command, check=True, capture_output=True, text=True,
                              timeout=timeout).stdout

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix='ww-install-test-')
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.home = self.root / 'home'
        self.home.mkdir()
        shutil.copytree(self.seed / 'release-keys', self.root / 'release-keys')
        self.private = self.root / 'release-keys/private.pem'
        self.trusted_keys = self.root / 'release-keys/trusted-keys'
        self.release = self.root / 'release'
        shutil.copytree(self.seed / 'release', self.release)
        self.metadata = ReleaseMetadataServer()
        self.addCleanup(self.metadata.close)
        self.restore_checksums()
        self.stubs = self.root / 'transport'
        self.stubs.mkdir()
        ipfs = self.stubs / 'ipfs'
        ipfs.write_text('''#!/bin/sh
set -eu
case "$1" in
  swarm) [ "$2" = peers ] || exit 91 ;;
  block)
    [ "$2" = get ] || exit 91
    if [ "$3" = "$(cat "$TEST_RELEASE/RELEASE-DESCRIPTOR")" ]; then
      cat "$TEST_RELEASE/RELEASE-DESCRIPTOR.cbor"
    else
      [ "$3" = "$TEST_RELEASE_CID" ] || exit 91
      cat "$TEST_ROOT_BLOCK"
    fi ;;
  --offline)
    shift
    case "$*" in
      "init --profile=test") mkdir "$IPFS_PATH" ;;
      "block put --cid-codec=dag-cbor")
        cmp -s - "$TEST_RELEASE/RELEASE-DESCRIPTOR.cbor" || exit 91
        cat "$TEST_RELEASE/RELEASE-DESCRIPTOR" ;;
      "dag get $(cat "$TEST_RELEASE/RELEASE-DESCRIPTOR")") cat "$TEST_DESCRIPTOR_JSON" ;;
      *) exit 91 ;;
    esac ;;
  cat)
    if [ "$2" = "/ipfs/$TEST_VERIFIER_ROOT/$TEST_HOST_PATH" ]; then cat "$TEST_VERIFIER"; exit; fi
    prefix=/ipfs/$TEST_RELEASE_CID/
    case "$2" in "$prefix"*) ;; *) exit 91 ;; esac
    p=${2#"$prefix"}
    if [ "${FAIL_FETCH:-}" = "$p" ]; then printf truncated; exit 1; fi
    cat "$TEST_RELEASE/$p" ;;
  *) echo "unexpected IPFS operation: $*" >&2; exit 92 ;;
esac
''')
        ipfs.chmod(0o755)
        for command in ('systemctl', 'launchctl', 'curl'):
            stub = self.stubs / command
            stub.write_text('#!/bin/sh\necho "unexpected external command" >&2\nexit 93\n')
            stub.chmod(0o755)
        self.env = {k: v for k, v in os.environ.items()
                    if not k.startswith(('WW_', 'IPFS_'))}
        self.env.update(HOME=str(self.home), TEST_RELEASE=str(self.release), TEST_RELEASE_CID=self.release_cid,
                        TEST_ROOT_BLOCK=str(self.root / 'root.block'),
                        TEST_DESCRIPTOR_JSON=str(self.root / 'descriptor.json'),
                        TEST_VERIFIER_ROOT=VERIFIER_ROOT, TEST_HOST_PATH=HOST_PATH, TEST_VERIFIER=str(BINARY),
                        PATH=str(self.stubs) + os.pathsep + os.environ['PATH'],
                        NO_COLOR='1', WW_CWASM_DIR=str(self.root / 'cwasm'),
                        IPFS_API=self.metadata.endpoint, IPFS_ROUTING_API='http://127.0.0.1:1')

    def restore_checksums(self):
        for name in ('CHECKSUMS.txt', 'CHECKSUMS.txt.sig'):
            shutil.copyfile(self.seed / 'release' / name, self.release / name)
        shutil.copyfile(self.seed / 'root.block', self.root / 'root.block')
        self.release_cid = self.seed_cid
        self.publish_package(self.seed / 'spool')

    def publish_package(self, spool):
        names = [HOST_PATH, *sorted(p.relative_to(self.release).as_posix()
                                    for p in (self.release / 'fhs').rglob('*') if p.is_file())]
        self.artifact_cids = {name: package_file_cid(spool, self.release_cid, name)
                              for name in names}
        directories = {str(parent) for name in names[1:] for parent in Path(name).parents
                       if parent != Path('.')}
        self.directories = {name: package_file_cid(spool, self.release_cid, name)
                            for name in directories}
        self.spool = spool
        # The offline dag-get fixture describes the package at creation time.
        # Subsequent corruption of any payload must not change its signed size.
        artifacts = []
        for name in names:
            data = self.release / name
            checksum = base64.b64encode(bytes.fromhex(digest(data))).decode().rstrip('=')
            artifacts.append({'path': name, 'root': {'/': self.artifact_cids[name]},
                              'sha256': {'/': {'bytes': checksum}}, 'size': data.stat().st_size})
        fields = {'schema': 2, 'hosts': [{'artifact': artifacts[0]}],
                  'deployment': {'root': {'/': self.directories['fhs']},
                                 'compatibility': 'wetware-host-pid0-p3-v1', 'files': artifacts[1:]}}
        (self.root / 'descriptor.json').write_text(json.dumps([1, fields]))
        self.publish_metadata()

    def checksums(self, valid_payload=True):
        if valid_payload:
            package = package_release(self.package_tool, self.release, self.root / 'spool',
                                      self.private, self.trusted_keys, self.targets,
                                      command_runner=self.package_command)
            self.release_cid = package['root']
            (self.root / 'root.block').write_bytes(
                (self.root / 'spool/blocks' / self.release_cid).read_bytes())
            self.publish_package(self.root / 'spool')
        else:
            # Keep the original signed sizes while signing altered payload hashes.
            # Direct native tests below exercise FHS validation separately.
            manifest = self.release / 'CHECKSUMS.txt'
            records = [line.split('  ', 1)[1] for line in manifest.read_text().splitlines()[1:]]
            manifest.write_text('# sha256\n' + ''.join(
                f'{digest(self.release / name)}  {name}\n' for name in records))
            sign_manifest(self.private, manifest)
            self.bind_manifest()

    def bind_manifest(self, descriptor_link=True):
        descriptor = (self.release / 'RELEASE-DESCRIPTOR.cbor').read_bytes()
        block = manifest_root((self.release / 'CHECKSUMS.txt').read_bytes(),
                              descriptor if descriptor_link else None)
        (self.root / 'root.block').write_bytes(block)
        self.release_cid = cid_text(block)
        self.publish_metadata()

    def publish_metadata(self):
        self.descriptor_cid = (self.release / 'RELEASE-DESCRIPTOR').read_text().strip()
        self.metadata.routes = {
            ('/api/v0/cat', f'/ipfs/{self.release_cid}/{name}'):
                (self.release / name).read_bytes()
            for name in ('CHECKSUMS.txt', 'CHECKSUMS.txt.sig', 'RELEASE-DESCRIPTOR')}
        self.metadata.routes.update({
            ('/api/v0/block/get', self.descriptor_cid):
                (self.release / 'RELEASE-DESCRIPTOR.cbor').read_bytes(),
            ('/api/v0/block/get', self.release_cid): (self.root / 'root.block').read_bytes()})
        for name, cid in self.artifact_cids.items():
            self.metadata.routes['/api/v0/cat', '/ipfs/' + cid] = self.release / name
        for cid in self.directories.values():
            self.metadata.routes['/api/v0/block/get', cid] = self.spool / 'blocks' / cid
        if hasattr(self, 'env'):
            self.env['TEST_RELEASE_CID'] = self.release_cid

    def install(self, success=True):
        before_requests = len(self.metadata.requests)
        result = subprocess.run(['sh', str(self.installer),
                                 '--release', self.release_cid,
                                 '--trusted-release-keys', str(self.trusted_keys)], env=self.env,
                                text=True, capture_output=True, timeout=120)
        if success:
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            expected = [('/api/v0/cat', f'/ipfs/{self.release_cid}/{name}')
                        for name in ('CHECKSUMS.txt', 'CHECKSUMS.txt.sig', 'RELEASE-DESCRIPTOR')]
            expected += [('/api/v0/block/get', self.descriptor_cid),
                         ('/api/v0/block/get', self.release_cid)]
            requests = self.metadata.requests[before_requests:]
            self.assertEqual(requests[:len(expected)], expected)
            self.assertCountEqual(requests[len(expected):len(expected) + len(self.directories)],
                                  [('/api/v0/block/get', cid) for cid in self.directories.values()])
            self.assertEqual(requests[len(expected) + len(self.directories):],
                             [('/api/v0/cat', '/ipfs/' + cid) for cid in self.artifact_cids.values()])
            retention = json.loads((self.home / '.ww/host-upgrade-retained.json').read_text())
            self.assertEqual(retention['version'], 3)
            self.assertIsNone(retention['previous'])
            current = retention['current']
            self.assertEqual(bytes(current['verification_keys']), self.trusted_keys.read_bytes())
            self.assertEqual(current['transport_root'], self.release_cid)
            self.assertEqual(current['descriptor'], self.descriptor_cid)
            proof = self.home / '.ww/bin/.ww-host-upgrade/proofs' / self.release_cid
            self.assertEqual(digest(proof), current['proof']['sha256'])
            self.assertEqual(proof.stat().st_size, current['proof']['size'])
            self.assertFalse((self.home / '.ww/host-upgrade.json').exists())
            self.assertTrue((self.home / '.ww/identity').is_file())
            installed = self.home / '.ww/bin/ww'
            self.assertFalse(installed.is_symlink())
            self.assertEqual(digest(installed), digest(BINARY))
            shim = self.home / '.ww/bin/glia'
            self.assertTrue(shim.is_file())
            self.assertFalse(shim.is_symlink())
            self.assertEqual(shim.stat().st_mode & 0o777, 0o755)
            self.assertIn(str(installed).encode(), shim.read_bytes())
            for name in self.artifact_cids:
                if name.startswith('fhs/'):
                    self.assertEqual((self.home / '.ww' / name).read_bytes(),
                                     (self.release / name).read_bytes())
            subprocess.run([str(installed), '--version'], env=self.env,
                           capture_output=True, check=True, timeout=15)
            locator = json.loads((self.home / '.ww/installed-release.json').read_text())
            self.assertEqual(locator['version'], 1)
            self.assertEqual(locator['release'], self.release_cid)
        else:
            self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        return result

    def snapshot(self):
        return {str(p.relative_to(self.home)): p.read_bytes()
                for p in self.home.rglob('*') if p.is_file() and not p.is_symlink()}

    def assert_native_refusal_preserved(self, before):
        # Native preflight creates persistent mutation/FHS coordination inodes
        # before inspecting installation state. Account for only these new files;
        # retain the full snapshot assertion for every other HOME file.
        after = self.snapshot()
        expected = dict(before)
        for lock_name in ('.ww-installation.lock', '.ww-fhs.lock'):
            if lock_name not in before and os.path.lexists(self.home / lock_name):
                metadata = (self.home / lock_name).lstat()
                self.assertTrue(stat.S_ISREG(metadata.st_mode))
                self.assertEqual(stat.S_IMODE(metadata.st_mode), 0o600)
                self.assertEqual(metadata.st_uid, os.geteuid())
                self.assertEqual(metadata.st_nlink, 1)
                self.assertEqual(metadata.st_size, 0)
                expected[lock_name] = b''
        self.assertEqual(after, expected)

    def test_fresh_precreated_bin_and_rerun(self):
        (self.home / '.ww/bin').mkdir(parents=True)
        first = self.install()
        self.assertNotIn('Caller verifying key', first.stdout + first.stderr)
        root = self.home / '.ww'
        identity = (root / 'identity').read_bytes()
        for name in ('command-recipient', 'command-identity', 'command-host',
                     'welcome-grant.json'):
            self.assertFalse((root / name).exists(), name)
        self.assertEqual((root / 'fhs/boot/auth.wasm').read_bytes(),
                         (self.release / 'fhs/boot/auth.wasm').read_bytes())
        for name in ('ipns-watermark', 'signed-ipns-record', 'namespace-credential'):
            (root / name).write_text('private state')
        (root / 'fhs/custom').write_text('custom content')
        before = self.snapshot()
        self.install()
        self.assertEqual((root / 'identity').read_bytes(), identity)
        self.assertEqual(self.snapshot(), before)
        services = list(self.home.rglob('*.plist')) + list(self.home.rglob('*.service'))
        self.assertEqual(services, [])
        self.assertFalse((self.home / '.ww/etc/ns/ww').exists())

    def test_additional_inventory_file_reaches_installed_fhs(self):
        path = self.release / 'fhs/share/tutorial/banner.txt'
        path.parent.mkdir(parents=True)
        path.write_bytes(b'additional signed payload')
        self.checksums()
        self.install()

    def test_missing_payloads_and_checksums_do_not_replace(self):
        for name in PAYLOADS + ['CHECKSUMS.txt', 'CHECKSUMS.txt.sig']:
            with self.subTest(name=name):
                original = (self.release / name).read_bytes()
                mode = (self.release / name).stat().st_mode
                (self.release / name).unlink()
                before = self.snapshot()
                self.install(False)
                self.assertEqual(self.snapshot(), before)
                (self.release / name).write_bytes(original)
                (self.release / name).chmod(mode)

    def test_truncated_download_does_not_replace(self):
        self.install()
        before = self.snapshot()
        self.env['FAIL_FETCH'] = 'fhs/bin/status.wasm'
        self.install(False)
        self.assertEqual(self.snapshot(), before)

    def test_corrupt_and_empty_payloads_refused(self):
        for name in (path for path in PAYLOADS[1:] if path.endswith('.wasm')):
            for content in (b'', b'corrupt component'):
                with self.subTest(name=name, content=content):
                    original = (self.release / name).read_bytes()
                    try:
                        (self.release / name).write_bytes(content)
                        self.checksums(valid_payload=False)
                        before = self.snapshot()
                        result = self.install(False)
                        self.assertIn('Checksum mismatch: ' + name, result.stderr)
                        self.assert_native_refusal_preserved(before)
                        bootstrap = bootstrap_arguments(self.root / 'corrupt-bootstrap', BINARY,
                                                        self.release / 'fhs')
                        result = subprocess.run([str(BINARY), 'install', *bootstrap], env=self.env,
                                                text=True, capture_output=True, timeout=120)
                        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
                        expected = ('invalid FHS file size' if not content else
                                    'invalid packaged ' + name.removeprefix('fhs/'))
                        self.assertIn(expected, result.stderr)
                        self.assert_native_refusal_preserved(before)
                    finally:
                        (self.release / name).write_bytes(original)
                        self.restore_checksums()

    def test_checksum_mismatch_missing_and_duplicate_entries_refused(self):
        original = (self.release / 'CHECKSUMS.txt').read_text()
        host_row = next(line for line in original.splitlines()
                        if line.endswith('  ' + HOST_PATH))
        cases = [(original.replace(digest(self.release / 'fhs/boot/kernel.wasm'), '0' * 64),
                  'Checksum mismatch: fhs/boot/kernel.wasm'),
                 (''.join(line + '\n' for line in original.splitlines()
                          if not line.endswith('  fhs/bin/status.wasm')),
                  'Missing or duplicate SHA-256 entry: fhs/bin/status.wasm'),
                 (original + host_row + '\n', 'Malformed SHA-256 release manifest')]
        for content, expected in cases:
            (self.release / 'CHECKSUMS.txt').write_text(content)
            sign_manifest(self.private, self.release / 'CHECKSUMS.txt')
            self.bind_manifest()
            result = self.install(False)
            self.assertIn(expected, result.stderr)
            self.assertEqual(self.snapshot(), {})

    def test_malformed_identity_preserved(self):
        (self.home / '.ww').mkdir()
        (self.home / '.ww/identity').write_text('malformed identity')
        (self.home / '.ww/identity').chmod(0o600)
        before = self.snapshot()
        result = self.install(False)
        self.assertIn('cannot use existing identity', result.stderr)
        self.assert_native_refusal_preserved(before)

    def test_unknown_kernel_collision_preserved(self):
        destination = self.home / '.ww/fhs/boot/kernel.wasm'
        destination.parent.mkdir(parents=True)
        destination.write_text('operator kernel')
        before = self.snapshot()
        result = self.install(False)
        self.assertIn('unrecognized or altered installation file', result.stderr)
        self.assertIn(str(destination), result.stderr)
        self.assert_native_refusal_preserved(before)

    def test_installer_cannot_update_the_managed_payload(self):
        self.install()
        before = self.snapshot()
        # A legal custom section changes bytes without changing behavior.
        with (self.release / 'fhs/bin/status.wasm').open('ab') as output:
            output.write(b'\x00\x05\x01xabc')
        self.checksums()
        result = self.install(False)
        self.assertIn('ww image upgrade', result.stderr)
        self.assertEqual(self.snapshot(), before)

    def test_direct_executable_remains_regular(self):
        destination = self.home / '.ww/bin/ww'
        destination.parent.mkdir(parents=True)
        shutil.copy2(BINARY, destination)
        bootstrap = bootstrap_arguments(self.root / 'bootstrap', destination, FHS)
        result = subprocess.run([str(destination), 'install', *bootstrap], env=self.env, text=True,
                                capture_output=True, timeout=120)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertFalse(destination.is_symlink())
        subprocess.run([str(destination), '--version'], env=self.env,
                       check=True, capture_output=True)

    def test_unsigned_fresh_install_refuses_without_writes(self):
        before = self.snapshot()
        result = subprocess.run([str(BINARY), 'install'], env=self.env,
                                text=True, capture_output=True, timeout=120)
        self.assertNotEqual(result.returncode, 0)
        self.assert_native_refusal_preserved(before)

    def test_legacy_upgrade_is_a_usage_error_without_writes(self):
        self.install()
        before = self.snapshot()
        result = subprocess.run([str(self.home / '.ww/bin/ww'), 'perform', 'upgrade'],
                                env=self.env, capture_output=True, text=True, timeout=15)
        self.assertEqual(result.returncode, 2, result.stderr)
        self.assertEqual(self.snapshot(), before)

    def test_native_metadata_transport_failure_preserves_home(self):
        self.env['IPFS_API'] = 'http://127.0.0.1:1'
        before = self.snapshot()
        result = self.install(False)
        self.assertIn('fetch release content', result.stderr)
        self.assertIn('/CHECKSUMS.txt', result.stderr)
        self.assertEqual(self.metadata.requests, [])
        self.assert_native_refusal_preserved(before)

    def test_corrupt_native_artifact_refused_before_install(self):
        # Shell transport supplies intact payloads. The independent verifier
        # must authenticate the bytes that it receives from the native API.
        self.metadata.routes['/api/v0/cat', '/ipfs/' + self.artifact_cids[HOST_PATH]] = b'corrupt'
        before = self.snapshot()
        self.install(False)
        self.assert_native_refusal_preserved(before)
        self.assertFalse((self.home / '.ww/bin/ww').exists())

    def test_native_descriptor_binding_failure_preserves_home(self):
        # The shell's manifest membership proof remains valid. Only native
        # descriptor verification can reject this missing descriptor link.
        self.bind_manifest(descriptor_link=False)
        self.env['TEST_VERIFIER_ROOT'] = R1_ROOT
        before = self.snapshot()
        result = self.install(False)
        self.assertIn('transport root has no descriptor link', result.stderr)
        self.assertEqual(self.metadata.requests[-2:], [
            ('/api/v0/block/get', self.descriptor_cid),
            ('/api/v0/block/get', self.release_cid)])
        self.assert_native_refusal_preserved(before)

    def test_native_metadata_signature_failure_preserves_home(self):
        # Shell transport still serves the valid signature. The native HTTP
        # reread must authenticate independently before reading the descriptor.
        signature = ('/api/v0/cat', f'/ipfs/{self.release_cid}/CHECKSUMS.txt.sig')
        self.metadata.routes[signature] = b'\x00' * 64
        before = self.snapshot()
        result = self.install(False)
        self.assertIn('release manifest signature is not authorized', result.stderr)
        self.assertEqual(self.metadata.requests, [
            ('/api/v0/cat', f'/ipfs/{self.release_cid}/CHECKSUMS.txt'), signature])
        self.assert_native_refusal_preserved(before)


if __name__ == '__main__':
    unittest.main(argv=[__file__] + remaining, verbosity=2)
