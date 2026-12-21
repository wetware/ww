"""Exercise stock PID0 user admission and CLI grants with disposable offline Kubo."""

import argparse
import os
from pathlib import Path
import subprocess

from kubo_fixture import isolated_kubo


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--cold-release', action='store_true',
                        help='Use a release Host with a fresh compilation cache for each boot')
    args = parser.parse_args()

    root = Path(__file__).resolve().parents[1]
    subprocess.run(['make', 'std', 'owner-policy', 'policy-cell-only'], cwd=root, check=True)
    cases = [
        'stock_auth::owner::rust_pid0_policy_owner_same_key',
        'stock_auth::owner::rust_pid0_policy_requires_bound_proof',
        'stock_auth::owner::rust_pid0_policy_absent_disables_terminal',
        'stock_auth::rust_pid0_policy_cli_distinguishes_denial_from_missing_stat',
    ]
    with isolated_kubo() as kubo:
        env = dict(os.environ, WW_TEST_KUBO_ADDR=kubo['IPFS_API'].removeprefix('http://'))
        cargo = ['cargo', 'test', '--locked']
        if args.cold_release:
            env.pop('WW_CWASM_DIR', None)
            cargo.append('--release')
        result = subprocess.run(
            [*cargo, '-p', 'ww', '--test', 'pid0_e2e', '--',
             '--include-ignored', '--exact', *cases, '--test-threads=1',
             '--format', 'pretty', '--color', 'never'],
            cwd=root, env=env, text=True, stdout=subprocess.PIPE,
        )
        print(result.stdout, end='')
        result.check_returncode()
        # libtest succeeds when a renamed test no longer matches the filter.
        for case in cases:
            if f'test {case} ... ok' not in result.stdout.splitlines():
                raise SystemExit(f'Missing passing stock PID0 case: {case}')


if __name__ == '__main__':
    main()
