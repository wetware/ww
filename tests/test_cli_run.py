"""Run native CLI acceptance against a booted Host and disposable offline Kubo."""

import argparse
import os
from pathlib import Path
import subprocess

from kubo_fixture import isolated_kubo


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--prebuilt', action='store_true',
                        help='use the staged FHS, authority probe, and command fixture from the build job')
    args = parser.parse_args()
    root = Path(__file__).resolve().parents[1]
    if not args.prebuilt:
        subprocess.run(['make', 'fhs', 'authority-probe', 'target/run-command.wasm'],
                       cwd=root, check=True)
    with isolated_kubo() as kubo:
        fixture = root / 'target/run-command.wasm'
        probe = root / 'target/authority-probe/wasm32-wasip3/release/authority_probe.wasm'
        env = dict(os.environ, **kubo, WW_COMMAND_PROBE=str(probe), WW_COMMAND_FIXTURE=str(fixture),
                   WW_PACKAGED_FHS=str((root / "target/fhs").resolve()))
        # Run all CLI admission tests, including the booted Host case, sequentially
        # so the stream fixture does not compete with the Host startup deadline.
        subprocess.run(['cargo', 'test', '--locked', '--test', 'cli_run', '--',
                        '--include-ignored', '--test-threads=1'],
                       cwd=root, env=env, check=True)


if __name__ == '__main__':
    main()
