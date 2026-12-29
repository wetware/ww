#!/usr/bin/env python3
"""The public producer emits data receipts, never an assembled release."""
import importlib.util
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import textwrap
import unittest

spec = importlib.util.spec_from_file_location('producer', Path(__file__).parents[1] / 'scripts/producer_artifacts.py')
producer = importlib.util.module_from_spec(spec)
spec.loader.exec_module(producer)


def write_inventory(root):
    tree = root / 'fhs'
    entries = [{'path': name, 'size': (tree / name).stat().st_size, 'sha256': digest}
               for name, digest in producer.inventory(tree).items()]
    (root / 'fhs-inventory.json').write_text(json.dumps({'version': 1, 'files': entries}, indent=2))


class WorkflowPackaging(unittest.TestCase):
    """Exercise the real package step across the cache/download boundary."""

    def setUp(self):
        self.repository = Path(__file__).resolve().parents[1]
        workflow = (self.repository / '.github/workflows/rust.yml').read_text()
        job = re.search(r'(?ms)^  build-binaries:\n.*?(?=^  [\w-]+:|\Z)', workflow)
        self.assertIsNotNone(job, 'build-binaries job missing')
        steps = re.split(r'(?m)^    - ', job.group())[1:]

        def step(prefix):
            matches = [(i, value) for i, value in enumerate(steps) if value.startswith(prefix)]
            self.assertEqual(len(matches), 1, prefix)
            return matches[0]

        self.cache_index, _ = step('uses: Swatinem/rust-cache@')
        self.download_index, download = step('uses: actions/download-artifact@')
        self.assertIn('        name: wasm-artifacts\n', download)
        _, package = step('name: Package binary\n')
        self.package_script = textwrap.dedent(package.split('      run: |\n', 1)[1])
        for name, value in {
            'matrix.bin_path': 'bin/linux/musl-x86_64',
            'matrix.target': 'x86_64-unknown-linux-musl',
            'github.sha': 'a' * 40, 'github.run_id': '123', 'github.run_attempt': '2',
        }.items():
            self.package_script = self.package_script.replace('${{ ' + name + ' }}', value)
        self.assertNotIn('${{', self.package_script)

    def package(self, cache, invalid=None):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        root = Path(temporary.name)
        sources = {'boot/kernel.wasm': 'std/kernel/bin/main.wasm',
                   'boot/auth.wasm': 'target/owner-policy.wasm',
                   'boot/discovery.wasm': 'std/discovery/bin/discovery.wasm',
                   'bin/status.wasm': 'std/status/bin/status.wasm',
                   'bin/welcome.wasm': 'examples/welcome/bin/welcome.wasm', 'etc/config': 'config'}
        payloads = {'boot/kernel.wasm': b'kernel', 'boot/auth.wasm': b'auth',
                    'boot/discovery.wasm': b'discovery',
                    'bin/status.wasm': b'status',
                    'bin/welcome.wasm': b'welcome', 'etc/config': b'preserve the complete FHS'}

        def write(name, data):
            path = root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(data)

        for _, operation in sorted(((self.cache_index, 'cache'), (self.download_index, 'download'))):
            if operation == 'cache':
                # rust-cache d1527c8f, src/{restore,cleanup}.ts: a partial
                # match recursively unlinks ordinary files in non-Cargo target
                # directories. Model only this external effect, not the action.
                if cache == 'partial':
                    for path in (root / 'target/fhs').rglob('*'):
                        if path.is_file():
                            path.unlink()
            else:
                for name, data in payloads.items():
                    write('target/fhs/' + name, data)
                    if name in sources:
                        write(sources[name], data)
                write_inventory(root / 'target')
                write('fhs-sources.json', json.dumps({'version': 1, 'files': [
                    {'path': key, 'source': val} for key, val in sorted(sources.items())
                ]}).encode())
                if invalid:
                    name, damage = invalid
                    path = root / 'target/fhs' / name
                    if damage == 'missing':
                        path.unlink()
                    elif damage == 'empty':
                        # Both copies empty: cmp alone must not admit them.
                        path.write_bytes(b'')
                        (root / sources[name]).write_bytes(b'')
                    else:
                        path.write_bytes(b'different payload')

        write('target/x86_64-unknown-linux-musl/release/ww', b'fixture host')
        (root / 'scripts').mkdir()
        shutil.copyfile(self.repository / 'scripts/producer_artifacts.py',
                        root / 'scripts/producer_artifacts.py')
        result = subprocess.run(['bash', '--noprofile', '--norc', '-eo', 'pipefail',
                                 '-c', self.package_script], cwd=root, capture_output=True, text=True)
        return result, root / 'bin/linux/musl-x86_64'

    def test_packaging_survives_cache_cleanup(self):
        for cache in ('miss', 'full', 'partial'):
            with self.subTest(cache=cache):
                result, package = self.package(cache)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                for name, data in {'ww': b'fixture host', 'fhs/boot/kernel.wasm': b'kernel',
                                   'fhs/boot/auth.wasm': b'auth',
                                   'fhs/boot/discovery.wasm': b'discovery',
                                   'fhs/bin/status.wasm': b'status',
                                   'fhs/bin/welcome.wasm': b'welcome',
                                   'fhs/etc/config': b'preserve the complete FHS'}.items():
                    self.assertEqual((package / name).read_bytes(), data)
                producer.validate_fhs(package)
                self.assertEqual(json.loads((package / 'PROVENANCE.json').read_text()), {
                    'repository': 'https://github.com/wetware/ww', 'revision': 'a' * 40,
                    'builder': 'github-actions:123:2:x86_64-unknown-linux-musl'})

    def test_invalid_wasm_refuses_packaging(self):
        for name in ('boot/kernel.wasm', 'boot/auth.wasm', 'boot/discovery.wasm',
                     'bin/status.wasm', 'bin/welcome.wasm'):
            for damage in ('missing', 'empty', 'mismatch'):
                with self.subTest(name=name, damage=damage):
                    result, package = self.package('partial', (name, damage))
                    self.assertNotEqual(result.returncode, 0)
                    self.assertFalse((package / 'ww').exists())
                    self.assertFalse((package / 'PROVENANCE.json').exists())


class ProducerArtifacts(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.revision = 'a' * 40
        for name, target in producer.TARGETS.items():
            root = self.root / name
            (root / 'fhs/boot').mkdir(parents=True)
            (root / 'fhs/bin').mkdir()
            (root / 'ww').write_bytes(name.encode())
            (root / 'fhs/boot/kernel.wasm').write_bytes(b'kernel')
            (root / 'fhs/boot/auth.wasm').write_bytes(b'auth')
            (root / 'fhs/bin/status.wasm').write_bytes(b'status')
            (root / 'fhs/bin/welcome.wasm').write_bytes(b'welcome')
            write_inventory(root)
            producer.record(root, self.revision, '123', '2', target)

    def validate(self):
        producer.validate_hosts(self.root, self.revision, '123', '2')

    def test_complete_current_producer_set(self):
        self.validate()

    def test_stock_source_manifest_selects_discovery(self):
        repository = Path(__file__).resolve().parents[1]
        manifest = json.loads((repository / 'fhs-sources.json').read_text())
        entries = {entry['path']: entry for entry in manifest['files']}
        self.assertIn('boot/discovery.wasm', entries)
        self.assertEqual(entries['boot/discovery.wasm'], {
            'path': 'boot/discovery.wasm', 'build': 'discovery-cell',
            'source': 'std/discovery/bin/discovery.wasm'})
        for path in ('bin/glia/assembler.wasm', 'bin/glia/driver.wasm',
                     'bin/glia/frontend.wasm', 'bin/glia/shell.wasm',
                     'lib/glia/stdlib/Base.glia', 'lib/glia/stdlib/Left.glia',
                     'lib/glia/stdlib/Right.glia'):
            self.assertIn(path, entries)
        root = self.root / 'ww-linux-x86_64'
        discovery = root / 'fhs/boot/discovery.wasm'
        discovery.write_bytes(b'discovery')
        write_inventory(root)
        producer.checksums(root)
        sources = {
            'bin/status.wasm': 'std/status/bin/status.wasm',
            'bin/welcome.wasm': 'examples/welcome/bin/welcome.wasm',
            'boot/auth.wasm': 'target/owner-policy.wasm',
            'boot/discovery.wasm': 'std/discovery/bin/discovery.wasm',
            'boot/kernel.wasm': 'std/kernel/bin/main.wasm',
        }
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp)
            for destination, source in sources.items():
                path = work / source
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes((root / 'fhs' / destination).read_bytes())
            manifest = {'version': 1, 'files': [
                {'path': path, 'source': source} for path, source in sorted(sources.items())
            ]}
            (work / 'fhs-sources.json').write_text(json.dumps(manifest))
            previous = Path.cwd()
            os.chdir(work)
            try:
                producer.validate_fhs(root, Path('fhs-sources.json'))
            finally:
                os.chdir(previous)

    def test_all_targets_must_include_welcome_even_with_matching_receipts(self):
        for name in producer.TARGETS:
            root = self.root / name
            (root / 'fhs/bin/welcome.wasm').unlink()
            producer.checksums(root)
        with self.assertRaisesRegex(ValueError, 'FHS inventory mismatch'):
            self.validate()

    def test_all_targets_must_include_auth_policy(self):
        for name in producer.TARGETS:
            root = self.root / name
            auth = root / 'fhs/boot/auth.wasm'
            original = auth.read_bytes()
            auth.unlink()
            write_inventory(root)
            producer.checksums(root)
            try:
                with self.assertRaisesRegex(ValueError, 'missing required FHS files'):
                    self.validate()
            finally:
                auth.write_bytes(original)
                write_inventory(root)
                producer.checksums(root)

    def test_reject_unlisted_payloads_and_unsafe_paths(self):
        root = self.root / 'ww-linux-x86_64'
        for name in ('bin/extra', 'bin/.private', 'SHA256SUMS'):
            with self.subTest(name=name):
                path = root / 'fhs' / name
                path.write_bytes(b'unknown')
                with self.assertRaises(ValueError):
                    producer.validate_fhs(root)
                path.unlink()
        (root / 'fhs/empty').mkdir()
        with self.assertRaises(ValueError):
            producer.validate_fhs(root)

    def test_mixed_case_paths_are_accepted_and_case_collisions_rejected(self):
        root = self.root / 'ww-linux-x86_64'
        mixed = root / 'fhs/lib/glia/stdlib/Map.glia'
        mixed.parent.mkdir(parents=True)
        mixed.write_bytes(b'pub let value = 1\n')
        write_inventory(root)
        producer.validate_fhs(root)
        producer.validate_case_collisions(['lib/glia/stdlib/Map.glia', 'lib/glia/stdlib/Option.glia'])
        for paths in (['lib/glia/stdlib/Map.glia', 'lib/glia/stdlib/map.glia'],
                      ['lib/Glia', 'lib/glia/Map.glia'],
                      ['lib/A/one.glia', 'lib/a/two.glia']):
            with self.subTest(paths=paths), self.assertRaisesRegex(ValueError, 'case-colliding FHS path'):
                producer.validate_case_collisions(paths)

    def test_substitution_extra_file_missing_and_stale_receipts(self):
        root = self.root / 'ww-linux-x86_64'
        for mutate in ('substitute', 'extra', 'missing', 'stale'):
            with self.subTest(mutate=mutate):
                original = (root / 'ww').read_bytes()
                receipt = (root / 'PROVENANCE.json').read_bytes()
                if mutate == 'substitute':
                    (root / 'ww').write_bytes(b'changed')
                elif mutate == 'extra':
                    (root / 'unexpected').write_bytes(b'extra')
                elif mutate == 'missing':
                    (root / 'ww').unlink()
                else:
                    value = json.loads(receipt)
                    value['builder'] = value['builder'].replace(':2:', ':1:')
                    (root / 'PROVENANCE.json').write_text(json.dumps(value))
                    producer.checksums(root)
                with self.assertRaises(ValueError):
                    self.validate()
                (root / 'unexpected').unlink(missing_ok=True)
                (root / 'ww').write_bytes(original)
                (root / 'PROVENANCE.json').write_bytes(receipt)
                producer.checksums(root)

    def test_complete_artifacts_from_another_revision_run_or_attempt_are_rejected(self):
        for revision, run, attempt in (
            ('b' * 40, '123', '2'),
            (self.revision, '456', '2'),
            (self.revision, '123', '3'),
        ):
            with self.subTest(revision=revision, run=run, attempt=attempt):
                with self.assertRaisesRegex(ValueError, 'producer identity'):
                    producer.validate_hosts(self.root, revision, run, attempt)

    def test_different_valid_fhs_rejected(self):
        root = self.root / 'ww-linux-x86_64'
        (root / 'fhs/bin/status.wasm').write_bytes(b'other-valid-payload')
        write_inventory(root)
        producer.checksums(root)
        with self.assertRaisesRegex(ValueError, 'FHS differs'):
            self.validate()

    def test_checksums_use_relative_posix_path_order(self):
        root = self.root / 'ww-linux-x86_64'
        (root / 'fhs/bin-a').write_bytes(b'prefix sibling')
        producer.checksums(root)
        paths = [line.split('  ', 1)[1] for line in (root / 'SHA256SUMS').read_text().splitlines()]
        self.assertEqual(paths, sorted(paths))

    def test_symlink_rejected(self):
        root = self.root / 'ww-linux-x86_64'
        (root / 'link').symlink_to(root / 'ww')
        with self.assertRaises(ValueError):
            producer.checksums(root)

    def test_checksum_order_and_duplicates_are_rejected(self):
        root = self.root / 'ww-linux-x86_64'
        receipt = root / 'SHA256SUMS'
        original = receipt.read_bytes()
        for invalid in (b''.join(reversed(original.splitlines(keepends=True))), original + original):
            receipt.write_bytes(invalid)
            with self.assertRaises(ValueError):
                self.validate()


if __name__ == '__main__':
    unittest.main()
