#!/usr/bin/env python3
"""Record and validate public Host/FHS build inputs; no release assembly or signing."""
import argparse
import hashlib
import json
from pathlib import Path
import re

TARGETS = {
    'ww-linux-x86_64': 'x86_64-unknown-linux-gnu',
    'ww-linux-aarch64': 'aarch64-unknown-linux-gnu',
    'ww-macos-aarch64': 'aarch64-apple-darwin',
    'ww-macos-x86_64': 'x86_64-apple-darwin',
    'ww-linux-musl-x86_64': 'x86_64-unknown-linux-musl',
}


def sha256(path):
    digest = hashlib.sha256()
    with path.open('rb') as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b''):
            digest.update(chunk)
    return digest.hexdigest()


def inventory(root, *, skip_receipt=True):
    result = {}
    for path in sorted(root.rglob('*'), key=lambda entry: entry.relative_to(root).as_posix()):
        name = path.relative_to(root).as_posix()
        if path.is_symlink() or not (path.is_file() or path.is_dir()):
            raise ValueError('non-regular producer entry')
        if not name.isascii() or any(c.isspace() for c in name) or '\\' in name:
            raise ValueError('unsupported producer path')
        if path.is_file() and not (skip_receipt and name == 'SHA256SUMS'):
            result[name] = sha256(path)
    return result


def checksum_bytes(files):
    return ''.join(f'{digest}  {name}\n' for name, digest in files.items()).encode('ascii')


def checksums(root):
    (root / 'SHA256SUMS').write_bytes(checksum_bytes(inventory(root)))


def provenance(revision, run, attempt, target):
    if not re.fullmatch('[0-9a-f]{40}', revision) or not all(re.fullmatch('[1-9][0-9]*', v) for v in (run, attempt)):
        raise ValueError('invalid producer identity')
    return {'repository': 'https://github.com/wetware/ww', 'revision': revision,
            'builder': f'github-actions:{run}:{attempt}:{target}'}


def record(root, revision, run, attempt, target):
    value = provenance(revision, run, attempt, target)
    (root / 'REVISION').write_text(revision + '\n')
    (root / 'PROVENANCE.json').write_text(json.dumps(value, sort_keys=True) + '\n')
    checksums(root)


def validate_case_collisions(paths):
    entries = {}
    for path in paths:
        parts = path.split('/')
        for i in range(1, len(parts)):
            directory = '/'.join(parts[:i])
            key = directory.lower()
            previous = entries.get(key)
            if previous is not None and previous != (directory, False):
                raise ValueError('case-colliding FHS path')
            entries[key] = (directory, False)
        key = path.lower()
        if key in entries:
            raise ValueError('case-colliding FHS path')
        entries[key] = (path, True)


def validate_fhs(root, sources=None):
    """Match the Rust stage_fhs receipt exactly, including order and file set."""
    tree = root / 'fhs'
    manifest = root / 'fhs-inventory.json'
    if tree.is_symlink() or not tree.is_dir() or manifest.is_symlink() or not manifest.is_file():
        raise ValueError('missing or invalid FHS inputs')
    entries = []
    paths = []
    total = 0
    for name, digest in inventory(tree, skip_receipt=False).items():
        parts = name.split('/')
        if (len(parts) > 60 or len(name) > 251
                or any(not re.fullmatch('[A-Za-z0-9][A-Za-z0-9_.-]*', p) or p.endswith('.') for p in parts)):
            raise ValueError('invalid FHS path')
        size = (tree / name).stat().st_size
        total += size
        if not 0 < size <= 256 << 20 or total > 1 << 30 or len(entries) >= 128:
            raise ValueError('invalid FHS size')
        entries.append({'path': name, 'size': size, 'sha256': digest})
        paths.append(name)
    validate_case_collisions(paths)
    if not {'boot/kernel.wasm', 'boot/auth.wasm', 'bin/status.wasm'} <= set(paths):
        raise ValueError('missing required FHS files')
    if any(p.is_dir() and not any(p.iterdir()) for p in tree.rglob('*')):
        raise ValueError('unexpected empty FHS directory')
    expected = json.dumps({'version': 1, 'files': entries}, indent=2).encode()
    if manifest.stat().st_size != len(expected) or manifest.read_bytes() != expected:
        raise ValueError('FHS inventory mismatch')
    if sources is not None:
        files = json.loads(sources.read_bytes())['files']
        if paths != [item['path'] for item in files]:
            raise ValueError('FHS does not match source manifest')
        for item, entry in zip(files, entries):
            source = Path(item['source'])
            if source.is_symlink() or not source.is_file() or sha256(source) != entry['sha256']:
                raise ValueError(f'FHS differs from producer input: {source}')


def validate_hosts(artifacts, revision, run, attempt):
    expected_fhs = None
    for name, target in TARGETS.items():
        root = artifacts / name
        files = inventory(root)
        if (root / 'SHA256SUMS').read_bytes() != checksum_bytes(files):
            raise ValueError(f'invalid checksum inventory: {name}')
        if (root / 'REVISION').read_text() != revision + '\n' or json.loads((root / 'PROVENANCE.json').read_bytes()) != provenance(revision, run, attempt, target):
            raise ValueError(f'stale or substituted producer identity: {name}')
        required = {'ww', 'REVISION', 'PROVENANCE.json', 'fhs-inventory.json'}
        if not required <= files.keys():
            raise ValueError(f'missing Host/FHS inputs: {name}')
        if any(p not in required and not p.startswith('fhs/') for p in files):
            raise ValueError(f'unexpected Host input: {name}')
        validate_fhs(root)
        if not (root / 'ww').stat().st_size:
            raise ValueError('empty Host')
        fhs = {p: digest for p, digest in files.items() if p.startswith('fhs/')}
        if expected_fhs is not None and fhs != expected_fhs:
            raise ValueError('FHS differs between producer targets')
        expected_fhs = fhs


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    operations = parser.add_subparsers(dest='operation', required=True)
    for operation in ('record', 'validate-hosts', 'validate-fhs'):
        command = operations.add_parser(operation)
        command.add_argument('--root', type=Path, required=True)
        if operation != 'validate-fhs':
            command.add_argument('--revision', required=True)
            command.add_argument('--run', required=True)
            command.add_argument('--attempt', required=True)
        if operation == 'record':
            command.add_argument('--target', choices=(*TARGETS.values(), 'release-source'), required=True)
        if operation == 'validate-fhs':
            command.add_argument('--sources', type=Path, default=Path('fhs-sources.json'))
    args = parser.parse_args()
    if args.operation == 'validate-fhs':
        validate_fhs(args.root, args.sources)
    elif args.operation == 'record':
        record(args.root, args.revision, args.run, args.attempt, args.target)
    else:
        validate_hosts(args.root, args.revision, args.run, args.attempt)


if __name__ == '__main__':
    main()
