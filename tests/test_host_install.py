#!/usr/bin/env python3
"""Offline executable installer contracts. Requires WW_TEST_BINARY and WW_TEST_FHS."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest
from release_auth_fixture import bootstrap_arguments


class HostInstall(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.home = Path(self.tmp.name) / "home"
        self.home.mkdir()
        self.binary = Path(os.environ["WW_TEST_BINARY"]).resolve()
        self.payload = Path(os.environ["WW_TEST_FHS"]).resolve()
        self.destination = self.home / ".ww/bin/ww"
        self.shim = self.home / ".ww/bin/glia"
        self.env = {key: value for key, value in os.environ.items()
                    if not key.startswith(("WW_", "IPFS_"))}
        self.env.update(HOME=str(self.home), IPFS_API="http://127.0.0.1:1",
                        IPFS_ROUTING_API="http://127.0.0.1:1",
                        WW_CWASM_DIR=str(Path(self.tmp.name) / "cwasm"))

    def install(self, *flags, binary=None, umask=-1):
        selected = binary or self.binary
        bootstrap = bootstrap_arguments(Path(self.tmp.name) / 'bootstrap', selected, self.payload)
        return subprocess.run([str(selected), "install", *bootstrap, *flags], env=self.env,
                              capture_output=True, text=True, timeout=120, umask=umask)

    def test_fresh_install_creates_private_directories_with_group_writable_umask(self):
        result = self.install(umask=0o002)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assert_installed()
        for path in (self.home / '.ww').rglob('*'):
            if path.is_dir():
                self.assertEqual(path.stat().st_mode & 0o022, 0, str(path))
        self.assertEqual((self.home / '.ww').stat().st_mode & 0o022, 0)
        identity = (self.home / '.ww/identity').read_bytes()
        result = self.install(umask=0o002)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((self.home / '.ww/identity').read_bytes(), identity)

    def test_fresh_install_uses_single_private_identity_without_legacy_grants(self):
        root = self.home / '.ww'
        legacy = [root / 'command-recipient', root / 'command-identity',
                  root / 'command-host', root / 'welcome-grant.json']
        check = self.install('--check', '--json')
        self.assertEqual(check.returncode, 0, check.stderr)
        plan = json.loads(check.stdout)
        self.assertNotIn('caller_verifying_key', plan)
        self.assertIn(str(root / 'identity'), plan['changed_paths'])
        self.assertIn(str(root / 'bin/glia'), plan['changed_paths'])
        for path in legacy:
            self.assertFalse(path.exists())
        first = self.install('--json', umask=0)
        self.assertEqual(first.returncode, 0, first.stderr)
        report = json.loads(first.stdout)
        self.assertNotIn('caller_verifying_key', report)
        self.assertNotIn('Caller verifying key:', first.stderr)
        for path in legacy:
            self.assertFalse(path.exists(), path)
        self.assertEqual((root / 'identity').stat().st_mode & 0o777, 0o600)
        auth = root / 'fhs/boot/auth.wasm'
        self.assertTrue(auth.is_file())
        self.assertEqual(auth.read_bytes(), (self.payload / 'boot/auth.wasm').read_bytes())
        before = self.snapshot()
        second = self.install('--json')
        self.assertEqual(second.returncode, 0, second.stderr)
        self.assertEqual(json.loads(second.stdout)['changed_paths'], [])
        self.assertEqual(self.snapshot(), before)
        for path in (root / 'identity',):
            for result in (first, second):
                self.assertNotIn(path.read_text().strip(), result.stdout + result.stderr)

    def test_existing_legacy_command_files_are_preserved_without_effect(self):
        root = self.home / '.ww'
        root.mkdir()
        legacy = {
            root / 'command-recipient': b'legacy caller key bytes',
            root / 'command-identity': b'legacy caller setting\n',
            root / 'command-host': b'/ip4/127.0.0.1/tcp/1/p2p/fixture\n',
            root / 'welcome-grant.json': b'{"legacy":true}',
        }
        for path, content in legacy.items():
            path.write_bytes(content)
            path.chmod(0o600)
        result = self.install('--json')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn('caller_verifying_key', json.loads(result.stdout))
        self.assertNotIn('Caller verifying key:', result.stderr)
        for path, content in legacy.items():
            self.assertEqual(path.read_bytes(), content, path)
        self.assertTrue((root / 'identity').is_file())
        self.assertTrue((root / 'fhs/boot/auth.wasm').is_file())

    def test_existing_operator_authorization_policy_is_preserved_and_refused(self):
        policy = self.home / '.ww/fhs/boot/auth.wasm'
        policy.parent.mkdir(parents=True)
        policy.write_bytes(b'custom operator authorization policy')
        policy.chmod(0o600)
        result = self.install()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('unrecognized or altered installation file', result.stderr)
        self.assertIn(str(policy), result.stderr)
        self.assertEqual(policy.read_bytes(), b'custom operator authorization policy')
        self.assertEqual(policy.stat().st_mode & 0o777, 0o600)
        self.assertFalse(self.destination.exists())
        self.assertFalse((self.home / '.ww/identity').exists())

    def test_welcome_ownership_and_repair(self):
        welcome = self.home / '.ww/fhs/bin/welcome.wasm'
        welcome.parent.mkdir(parents=True)
        welcome.write_bytes(b'operator data')
        self.assertNotEqual(self.install().returncode, 0)
        self.assertEqual(welcome.read_bytes(), b'operator data')
        welcome.unlink()
        self.assertEqual(self.install().returncode, 0)
        welcome.unlink()
        self.assertEqual(self.install().returncode, 0)
        self.assert_installed()
        welcome.write_bytes(b'changed')
        self.assertNotEqual(self.install().returncode, 0)
        self.assertEqual(welcome.read_bytes(), b'changed')

    def test_auth_policy_ownership_and_repair(self):
        auth = self.home / '.ww/fhs/boot/auth.wasm'
        auth.parent.mkdir(parents=True)
        auth.write_bytes(b'operator data')
        self.assertNotEqual(self.install().returncode, 0)
        self.assertEqual(auth.read_bytes(), b'operator data')
        auth.unlink()
        self.assertEqual(self.install().returncode, 0)
        auth.unlink()
        self.assertEqual(self.install().returncode, 0)
        self.assert_installed()
        auth.write_bytes(b'changed')
        self.assertNotEqual(self.install().returncode, 0)
        self.assertEqual(auth.read_bytes(), b'changed')

    def test_historical_package_does_not_claim_operator_welcome(self):
        old = Path(self.tmp.name) / 'historic'
        shutil.copytree(self.payload, old)
        (old / 'bin/welcome.wasm').unlink()
        self.payload = old
        welcome = self.home / '.ww/fhs/bin/welcome.wasm'
        welcome.parent.mkdir(parents=True)
        welcome.write_bytes(b'operator data')
        result = self.install()
        self.assertEqual(result.returncode, 0, result.stderr)
        receipt = json.loads((self.home / '.ww/installation.json').read_text())
        self.assertNotIn('welcome', receipt['fhs'])
        self.assertFalse((self.home / '.ww/welcome-grant.json').exists())
        self.assertEqual(welcome.read_bytes(), b'operator data')

    def test_existing_group_writable_directory_is_preserved_and_refused(self):
        root = self.home / '.ww'
        root.mkdir()
        root.chmod(0o775)
        marker = root / 'private-state'
        marker.write_bytes(b'operator-owned state')
        result = self.install(umask=0o002)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('without symlinks or other-user writes', result.stderr)
        self.assertEqual(root.stat().st_mode & 0o777, 0o775)
        self.assertEqual(marker.read_bytes(), b'operator-owned state')
        self.assertFalse((root / 'identity').exists())
        self.assertFalse(self.destination.exists())

    def snapshot(self):
        return {str(path.relative_to(self.home)): path.read_bytes()
                for path in self.home.rglob('*') if path.is_file() and not path.is_symlink()}

    def assert_installed(self):
        self.assertTrue((self.home / ".ww/identity").is_file())
        self.assertTrue(self.destination.is_file())
        self.assertFalse(self.destination.is_symlink())
        self.assertEqual(hashlib.sha256(self.destination.read_bytes()).digest(),
                         hashlib.sha256(self.binary.read_bytes()).digest())
        self.assertTrue(self.shim.is_file())
        self.assertFalse(self.shim.is_symlink())
        self.assertEqual(self.shim.stat().st_mode & 0o777, 0o755)
        self.assertIn(str(self.destination).encode(), self.shim.read_bytes())
        for name in ("boot/kernel.wasm", "boot/auth.wasm", "boot/discovery.wasm",
                     "bin/status.wasm", "bin/welcome.wasm"):
            self.assertEqual((self.home / ".ww/fhs" / name).read_bytes(),
                             (self.payload / name).read_bytes())
        result = subprocess.run([str(self.destination), "--version"], env=self.env,
                                capture_output=True, timeout=15)
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_fresh_preflight_and_repeat_install_are_offline_and_do_not_register(self):
        self.destination.parent.mkdir(parents=True)
        check = self.install("--check", "--json")
        self.assertEqual(check.returncode, 0, check.stderr)
        report = json.loads(check.stdout)
        self.assertEqual(report['version'], 1)
        self.assertEqual(report['operation'], 'install')
        self.assertTrue(report['check'])
        self.assertFalse(report['activation'])
        self.assertFalse((self.home / ".ww/identity").exists())
        result = self.install()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assert_installed()
        self.assertFalse((self.home / '.ww/etc/ns/ww').exists())
        self.assertEqual(list(self.home.rglob('*.plist')), [])
        self.assertEqual(list(self.home.rglob('*.service')), [])
        for name in ('ipns-watermark', 'signed-ipns-record', 'namespace-credential'):
            (self.home / '.ww' / name).write_bytes(b'private authority state')
        before = self.snapshot()
        result = self.install('--json')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(result.stdout)['changed_paths'], [])
        self.assertEqual(self.snapshot(), before)

    def test_same_path_executable_stays_regular(self):
        self.destination.parent.mkdir(parents=True)
        shutil.copy2(self.binary, self.destination)
        result = self.install(binary=self.destination)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assert_installed()

    def test_native_bootstrap_rejects_invalid_signature_without_mutation(self):
        result = self.install()
        self.assertEqual(result.returncode, 0, result.stderr)
        before = self.snapshot()
        bootstrap = bootstrap_arguments(Path(self.tmp.name) / 'bootstrap', self.binary, self.payload)
        signature = Path(bootstrap[bootstrap.index('--signature') + 1])
        signature.write_bytes(b'0' * 64)
        result = subprocess.run([str(self.binary), 'install', *bootstrap], env=self.env,
                                capture_output=True, text=True, timeout=30)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(self.snapshot(), before)

    def test_unsigned_payload_handoff_is_a_usage_error(self):
        result = subprocess.run([str(self.binary), 'install', '--payload', str(self.payload)],
                                env=self.env, capture_output=True, text=True, timeout=15)
        self.assertEqual(result.returncode, 2, result.stderr)
        self.assertEqual(list(self.home.iterdir()), [])

    def test_exact_recorded_install_needs_no_new_release_selection(self):
        result = self.install()
        self.assertEqual(result.returncode, 0, result.stderr)
        before = self.snapshot()
        result = subprocess.run([str(self.destination), 'install', '--json'], env=self.env,
                                capture_output=True, text=True, timeout=30)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(result.stdout)['changed_paths'], [])
        self.assertEqual(self.snapshot(), before)

    def test_malformed_identity_is_not_replaced(self):
        identity = self.home / '.ww/identity'
        identity.parent.mkdir()
        identity.write_bytes(b'malformed identity')
        identity.chmod(0o600)
        result = self.install()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('identity', result.stderr)
        self.assertEqual(identity.read_bytes(), b'malformed identity')
        self.assertFalse(self.destination.exists())

    def test_unknown_payload_collision_refuses_before_executable(self):
        kernel = self.home / '.ww/fhs/boot/kernel.wasm'
        kernel.parent.mkdir(parents=True)
        kernel.write_bytes(b'custom kernel')
        result = self.install()
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(kernel.read_bytes(), b'custom kernel')
        self.assertFalse(self.destination.exists())
        self.assertFalse((self.home / '.ww/identity').exists())

    def test_valid_existing_identity_is_preserved(self):
        identity = self.home / '.ww/identity'
        identity.parent.mkdir()
        generated = subprocess.run([str(self.binary), 'keygen', '--output', str(identity)],
                                   env=self.env, capture_output=True, timeout=15)
        self.assertEqual(generated.returncode, 0, generated.stderr)
        original = identity.read_bytes()
        result = self.install()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(identity.read_bytes(), original)

    def test_unknown_binary_is_not_replaced(self):
        self.destination.parent.mkdir(parents=True)
        self.destination.write_bytes(b'custom executable')
        result = self.install()
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(self.destination.read_bytes(), b'custom executable')
        self.assertFalse((self.home / '.ww/identity').exists())

    def test_symlinked_destination_directory_is_not_followed(self):
        outside = Path(self.tmp.name) / 'outside'
        outside.mkdir()
        (self.home / '.ww').symlink_to(outside, target_is_directory=True)
        result = self.install()
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(list(outside.iterdir()), [])

    def test_dangling_identity_is_not_regenerated(self):
        identity = self.home / '.ww/identity'
        identity.parent.mkdir()
        identity.symlink_to('missing-private-key')
        result = self.install()
        self.assertNotEqual(result.returncode, 0)
        self.assertTrue(identity.is_symlink())
        self.assertFalse((identity.parent / 'missing-private-key').exists())

    def test_custom_service_dropin_and_namespace_survive_fresh_and_repeat_install(self):
        private = {
            'Library/LaunchAgents/io.wetware.ww.plist': b'custom launchd identity/listen/image/routing',
            '.config/systemd/user/ww.service': b'custom systemd identity/listen/image/routing',
            '.config/systemd/user/ww.service.d/kernel.conf': b'Environment=WW_KERNEL=custom',
            '.ww/etc/ns/ww': b'custom signed namespace configuration',
        }
        for name, content in private.items():
            path = self.home / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(content)
        for _ in range(2):
            result = self.install()
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assert_installed()
            for name, content in private.items():
                self.assertEqual((self.home / name).read_bytes(), content)

    def test_incomplete_managed_install_recovers_exact_recorded_payload(self):
        result = self.install()
        self.assertEqual(result.returncode, 0, result.stderr)
        metadata = self.home / '.ww/installation.json'
        state = json.loads(metadata.read_text())
        state['complete'] = False
        metadata.write_text(json.dumps(state))
        (self.home / '.ww/fhs/bin/status.wasm').unlink()
        result = self.install()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assert_installed()
        self.assertTrue(json.loads(metadata.read_text())['complete'])

    def test_install_refuses_different_fhs_without_changing_state(self):
        result = self.install()
        self.assertEqual(result.returncode, 0, result.stderr)
        before = self.snapshot()
        updated = Path(self.tmp.name) / 'updated-fhs'
        shutil.copytree(self.payload, updated)
        status = updated / 'bin/status.wasm'
        status.write_bytes(status.read_bytes() + b'\x00\x05\x04newx')
        self.payload = updated
        result = self.install()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('ww image upgrade', result.stderr)
        self.assertEqual(self.snapshot(), before)

    def test_install_does_not_repair_altered_native_bytes(self):
        result = self.install()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.destination.write_bytes(b'externally replaced Host')
        before = self.snapshot()
        result = self.install()
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(self.snapshot(), before)

    def test_invalid_payload_does_not_replace_installed_files(self):
        result = self.install()
        self.assertEqual(result.returncode, 0, result.stderr)
        before = self.snapshot()
        bad = Path(self.tmp.name) / 'bad-fhs'
        shutil.copytree(self.payload, bad)
        (bad / 'boot/kernel.wasm').write_bytes(b'corrupt wasm')
        self.payload = bad
        result = self.install()
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(self.snapshot(), before)

    def test_missing_owned_identity_refuses_regeneration(self):
        result = self.install()
        self.assertEqual(result.returncode, 0, result.stderr)
        identity = self.home / '.ww/identity'
        identity.unlink()
        before = self.snapshot()
        result = self.install()
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(self.snapshot(), before)
        self.assertFalse(identity.exists())

    def test_home_spaces_and_xml_characters_do_not_create_service_files(self):
        home = self.home.with_name('home space & chars')
        self.home.rename(home)
        self.home = home
        self.destination = home / '.ww/bin/ww'
        self.shim = home / '.ww/bin/glia'
        self.env['HOME'] = str(home)
        result = self.install()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assert_installed()
        self.assertEqual(list(home.rglob('*.plist')), [])
        self.assertEqual(list(home.rglob('*.service')), [])

    def test_glia_shim_collision_or_symlink_is_refused_and_preserved(self):
        self.shim.parent.mkdir(parents=True)
        self.shim.write_bytes(b'operator-owned shim')
        self.shim.chmod(0o755)
        result = self.install()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('unrecognized or altered installation file', result.stderr)
        self.assertIn(str(self.shim), result.stderr)
        self.assertEqual(self.shim.read_bytes(), b'operator-owned shim')
        self.assertFalse(self.destination.exists())
        self.assertFalse((self.home / '.ww/identity').exists())
        self.shim.unlink()
        outside = self.home / 'outside'
        outside.write_bytes(b'operator target')
        self.shim.symlink_to(outside)
        result = self.install()
        self.assertNotEqual(result.returncode, 0)
        self.assertTrue(self.shim.is_symlink())
        self.assertEqual(outside.read_bytes(), b'operator target')
        self.assertFalse(self.destination.exists())

    def test_glia_shim_reinstall_repairs_missing_and_mode_without_rewriting_owned_bytes(self):
        result = self.install()
        self.assertEqual(result.returncode, 0, result.stderr)
        expected = self.shim.read_bytes()
        self.assert_installed()
        self.shim.unlink()
        result = self.install('--json')
        self.assertEqual(result.returncode, 0, result.stderr)
        report = json.loads(result.stdout)
        self.assertIn(str(self.shim), report['changed_paths'])
        self.assert_installed()
        self.assertEqual(self.shim.read_bytes(), expected)
        self.shim.chmod(0o644)
        result = self.install('--json')
        self.assertEqual(result.returncode, 0, result.stderr)
        report = json.loads(result.stdout)
        self.assertIn(str(self.shim), report['changed_paths'])
        self.assert_installed()
        self.shim.chmod(0o644)
        result = self.install('--json')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(str(self.shim), json.loads(result.stdout)['changed_paths'])
        self.assert_installed()
        result = self.install('--json')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(result.stdout)['changed_paths'], [])
        self.assert_installed()

    def test_hardlinked_owned_glia_shim_is_refused_and_preserved(self):
        result = self.install()
        self.assertEqual(result.returncode, 0, result.stderr)
        alias = self.home / '.ww/bin/glia-alias'
        os.link(self.shim, alias)
        before = self.snapshot()
        result = self.install()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('hardlinks', result.stderr)
        self.assertIn(str(self.shim), result.stderr)
        self.assertEqual(self.snapshot(), before)
        self.assertEqual(alias.read_bytes(), self.shim.read_bytes())

    def test_altered_owned_glia_shim_is_refused(self):
        result = self.install()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.shim.write_bytes(b'altered shim')
        before = self.snapshot()
        result = self.install()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('unrecognized or altered installation file', result.stderr)
        self.assertIn(str(self.shim), result.stderr)
        self.assertEqual(self.snapshot(), before)

    def test_missing_installed_ww_gives_bounded_shim_error(self):
        result = self.install()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.destination.rename(self.home / 'saved-ww')
        result = subprocess.run([str(self.shim), 'compile', '--help'], env=self.env,
                                capture_output=True, text=True, timeout=15)
        self.assertEqual(result.returncode, 127, result.stderr)
        self.assertEqual(result.stdout, '')
        self.assertEqual(result.stderr.count('\n'), 1, result.stderr)
        self.assertIn('glia: installed ww is missing or not executable:', result.stderr)
        self.assertIn(str(self.destination), result.stderr)

    def test_legacy_perform_operations_are_usage_errors_without_mutation(self):
        for action in ('install', 'update', 'upgrade', 'uninstall'):
            with self.subTest(action=action):
                result = subprocess.run([str(self.binary), 'perform', action], env=self.env,
                                        capture_output=True, text=True, timeout=15)
                self.assertEqual(result.returncode, 2, result.stderr)
                self.assertEqual(list(self.home.iterdir()), [])


if __name__ == '__main__':
    unittest.main()
