"""Exercise authenticated execution through stock and test PID0."""

import argparse
import os
from pathlib import Path
import subprocess

from kubo_fixture import isolated_kubo


def run_cases(root, target, cases, env=None, release=False):
    cargo = ['cargo', 'test', '--locked']
    if release:
        cargo.append('--release')
    result = subprocess.run(
        [*cargo, '-p', 'ww', *target, '--',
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
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--cold-release', action='store_true',
                        help='Use a release Host with a fresh compilation cache for each boot')
    args = parser.parse_args()

    root = Path(__file__).resolve().parents[1]
    subprocess.run(['make', 'std', 'owner-policy', 'policy-cell-probes'], cwd=root, check=True)
    run_cases(root, ['--lib'], [
        'kernel::registration::tests::registration_enforces_execution_ceiling',
        'launcher::ownership_tests::terminal_binds_each_launch_to_the_current_policy_decision',
        'launcher::ownership_tests::owner_runtime_is_per_login_and_retires_with_the_epoch',
    ])
    run_cases(root, ['--test', 'policy_cell'], [
        'stock::login_commits_only_policy_selected_execution',
        'stock::owner_command_path_tracks_generation',
    ])
    with isolated_kubo() as kubo:
        env = dict(os.environ, WW_TEST_KUBO_ADDR=kubo['IPFS_API'].removeprefix('http://'))
        if args.cold_release:
            env.pop('WW_CWASM_DIR', None)
        run_cases(root, ['--test', 'pid0_e2e'], [
            'stock_auth::owner::rust_pid0_policy_owner_same_key',
            'stock_auth::owner::rust_pid0_policy_requires_bound_proof',
            'stock_auth::owner::rust_pid0_policy_absent_disables_terminal',
            'stock_auth::owner::rust_pid0_whiteout_masked_auth_disables_admission_and_withdrawal_restores_it',
            'stock_auth::rust_pid0_policy_replacement_selects_execution',
            'stock_auth::rust_pid0_policy_live_replacement_cli_two_users',
            'stock_auth::rust_pid0_policy_cli_distinguishes_denial_from_missing_stat',
            'whiteout_masked_kernel_never_falls_back_to_installed_kernel',
        ], env, release=args.cold_release)
    with isolated_kubo(online=True) as kubo:
        env = dict(os.environ, WW_TEST_KUBO_ADDR=kubo['IPFS_API'].removeprefix('http://'))
        if args.cold_release:
            env.pop('WW_CWASM_DIR', None)
        run_cases(root, ['--test', 'pid0_e2e'], [
            'stock_auth::rust_pid0_policy_cli_resolves_peer_id_and_profile_through_kubo',
        ], env, release=args.cold_release)


if __name__ == '__main__':
    main()
