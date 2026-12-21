"""Exercise stock PID0 admission and authenticated execution through test PID0."""

import os
from pathlib import Path
import subprocess

from kubo_fixture import isolated_kubo


def run_cases(root, target, cases, env=None):
    result = subprocess.run(
        ['cargo', 'test', '--locked', '-p', 'ww', *target, '--',
         '--include-ignored', '--exact', *cases, '--test-threads=1',
         '--format', 'pretty', '--color', 'never'],
        cwd=root, env=env, text=True, stdout=subprocess.PIPE,
    )
    print(result.stdout, end='')
    result.check_returncode()
    # libtest succeeds when a renamed test no longer matches the filter.
    for case in cases:
        if f'test {case} ... ok' not in result.stdout.splitlines():
            raise SystemExit(f'Missing passing case: {case}')


def main():
    root = Path(__file__).resolve().parents[1]
    subprocess.run(['make', 'std', 'owner-policy', 'policy-cell-probes'], cwd=root, check=True)
    run_cases(root, ['--lib'], [
        'kernel::registration::tests::registration_enforces_execution_ceiling',
        'launcher::ownership_tests::terminal_binds_each_launch_to_the_current_policy_decision',
    ])
    run_cases(root, ['--test', 'policy_cell'], [
        'stock::login_commits_only_policy_selected_execution',
    ])
    with isolated_kubo() as kubo:
        env = dict(os.environ, WW_TEST_KUBO_ADDR=kubo['IPFS_API'].removeprefix('http://'))
        run_cases(root, ['--test', 'pid0_e2e'], [
            'stock_auth::owner::rust_pid0_policy_owner_same_key',
            'stock_auth::owner::rust_pid0_policy_requires_bound_proof',
            'stock_auth::owner::rust_pid0_policy_absent_disables_terminal',
            'stock_auth::rust_pid0_policy_cli_distinguishes_denial_from_missing_stat',
        ], env)


if __name__ == '__main__':
    main()
