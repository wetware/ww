"""Run native CLI acceptance against a booted Host and disposable offline Kubo."""

import os
from pathlib import Path
import subprocess
import tempfile

from kubo_fixture import isolated_kubo


def main():
    root = Path(__file__).resolve().parents[1]
    compiler = Path(os.environ['WASI_SDK_PATH']) / 'bin/wasm32-wasip3-clang'
    subprocess.run(['make', 'command-root-probe', 'authority-probe'], cwd=root, check=True)
    kernel = root / 'target/command-root/wasm32-wasip3/release/command_root.wasm'
    with tempfile.TemporaryDirectory() as directory, isolated_kubo() as kubo:
        fixture = Path(directory) / 'command.wasm'
        subprocess.run([compiler, '-O2', '-Wall', '-Werror',
                        root / 'tests/fixtures/run-command.c', '-o', fixture], check=True)
        probe = root / 'target/authority-probe/wasm32-wasip3/release/authority_probe.wasm'
        env = dict(os.environ, **kubo, WW_COMMAND_PROBE=str(probe), WW_COMMAND_FIXTURE=str(fixture),
                   WW_COMMAND_KERNEL=str(kernel))
        subprocess.run(['cargo', 'test', '--locked', '--test', 'cli_run', '--', '--ignored'],
                       cwd=root, env=env, check=True)


if __name__ == '__main__':
    main()
