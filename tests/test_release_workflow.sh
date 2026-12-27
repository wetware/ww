#!/usr/bin/env bash
# Static regression checks for the publication hold and manual promotion boundary.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
WORKFLOW="${1:-$ROOT_DIR/.github/workflows/rust.yml}"
FAST_WORKFLOW="${2:-$ROOT_DIR/.github/workflows/fast.yml}"
FAST_PUSH_WORKFLOW="${3:-$ROOT_DIR/.github/workflows/fast-push.yml}"

fail() {
  echo "FAIL: $*" >&2
  exit 1
}

bash -n "$0"

# Check reusable workflows and composite steps as well as direct workflow steps.
ruby -ryaml - "$ROOT_DIR" <<'RUBY'
Dir.chdir(ARGV.fetch(0))
Dir['.github/workflows/*.{yml,yaml}', '.github/actions/**/action.{yml,yaml}'].each do |file|
  doc = YAML.safe_load(File.read(file))
  jobs = doc.fetch('jobs', {}).values
  steps = jobs.flat_map { |job| job.fetch('steps', []) } + doc.fetch('runs', {}).fetch('steps', [])
  (jobs + steps).each do |entry|
    ref = entry['uses']
    next unless ref
    next if ref.start_with?('./') || ref.match?(/\A[^@]+@[0-9a-f]{40}\z/)
    abort "#{file}: external action requires a full commit SHA: #{ref}"
  end
end
RUBY

release_job="$({
  awk '
    /^  release_image:/ { in_job = 1 }
    /^  publish:/ { in_job = 0 }
    in_job { print }
  ' "$WORKFLOW"
})"
non_publish_workflow="$({
  awk '
    /^  publish:/ { in_publish = 1; next }
    in_publish && /^  [[:alnum:]_-]+:/ { in_publish = 0 }
    !in_publish { print }
  ' "$WORKFLOW"
})"

[[ -n "$release_job" ]] \
  || fail "workflow must retain the ww-master image build job"

# `ww-master` must be named only by the image-release job. Any additional
# reference is a likely reintroduction of a deployment, rollout, or mutation
# path that this repository must not own.
ww_master_refs="$(grep -F 'ww-master' "$WORKFLOW" || true)"
[[ "$ww_master_refs" == '    name: Build and publish ww-master image' ]] \
  || fail "workflow must not reference ww-master outside the image-release job"

# The release job is allowed to assemble a deploy image, but it must remain an
# image publisher—not an indirect deployment wrapper.
if grep -Eq '\b(kubectl|ssh|scp|rsync|rollout|patch|scale)\b|set[[:space:]]+image' <<<"$release_job"; then
  fail "image-release job must not contain a deployment transport or mutation command"
fi

# Public jobs must not acquire infrastructure transport authority.
if grep -Eq '\b(kubectl|ssh|scp|rsync)\b' <<<"$non_publish_workflow"; then
  fail "public workflow must not use remote or Kubernetes transport"
fi

grep -Fq 'docker push ghcr.io/wetware/ww:master' <<<"$release_job" \
  || fail "image-release job must push the published image"
grep -Fq 'ghcr.io/wetware/ww:master' <<<"$release_job" \
  || fail "image-release job must retain the master image tag"
grep -Fq "ghcr.io/wetware/ww:master-\${{ github.sha }}" <<<"$release_job" \
  || fail "image-release job must retain the commit-addressable image tag"

grep -Fq 'needs: [test, validate-release, release_image]' "$WORKFLOW" \
  || fail "IPFS publication must wait for the image build, not a deployment"
grep -Fq 'name: Publish to IPFS' "$WORKFLOW" \
  || fail "workflow must retain IPFS publication"
grep -Fq 'Refuse unintegrated infrastructure publication' "$WORKFLOW" \
  || fail 'IPFS publisher must refuse until infra integration is reviewed'
handoff_step="$(awk '
  /^    - name: Refuse unintegrated infrastructure publication$/ { capture = 1; next }
  capture && /^    - / { exit }
  capture { print }
' "$WORKFLOW")"
grep -Eq '^        exit 1$' <<<"$handoff_step" \
  || fail 'unintegrated publication must fail closed'
if grep -Eq '\b(ssh|scp|rsync|kubectl)\b|WW_RELEASE_SSH_' "$WORKFLOW"; then
  fail 'unintegrated infrastructure transport remains in the workflow'
fi
if grep -Eq '\b(kubectl|rsync)\b' "$WORKFLOW"; then
  fail "legacy cluster publication transport remains"
fi
if grep -Fq 'fetch_previous_binaries' "$WORKFLOW"; then
  fail "std-only releases must consume the current run's Host binaries"
fi
for condition in \
  "github.ref == 'refs/heads/master'" \
  "needs.test.result == 'success'" \
  "needs.validate-release.result == 'success'" \
  "needs.validate-source-container.result == 'success'"; do
  grep -Fq "$condition" <<<"$release_job" || fail "GHCR must fail closed on $condition"
done
# The hold supersedes the former success-dependent publication condition.
# Match the job-level condition, not a comment or a step-level `if`.
publish_condition="$(awk '
  /^  publish:/ { in_job = 1; next }
  in_job && /^  [[:alnum:]_-]+:/ { exit }
  in_job && /^    if:/ { print }
' "$WORKFLOW")"
# Match the literal GitHub expression; Bash must not expand it.
# shellcheck disable=SC2016
[[ "$publish_condition" == '    if: ${{ false }}' ]] \
  || fail 'IPFS publish must remain unconditionally disabled for every event'
grep -Fq 'name: Validate actual packaged installation and startup' "$WORKFLOW" || fail 'installer boot validation missing'
grep -Fq 'bash tests/test_container_boot.sh ww-validated:deploy' "$WORKFLOW" || fail 'deploy boot gate missing'
grep -Fq 'bash tests/test_container_boot.sh ww-validated:release' "$WORKFLOW" || fail 'release boot gate missing'
grep -Fq 'bash tests/test_container_boot.sh ww-validated:source' "$WORKFLOW" || fail 'source boot gate missing'
grep -Fq 'docker load -i tested-image.tar' <<<"$release_job" || fail 'GHCR must publish the tested image'
grep -Fq 'producer_artifacts.py validate-hosts' "$WORKFLOW" || fail 'producer validation missing'

# Official signing and publication policy belong to private wetware/infra.
# Public CI builds artifacts and verifies them with disposable fixture keys.
if grep -Eq 'secrets\.WW_RELEASE_SIGNING_KEY|environment: release-signing|wetware/infra|request-release\.py|ww-release-publisher' "$WORKFLOW"; then
  fail 'public workflow retains private signing, source, or publisher access'
fi
if grep -Fq 'ww-release-package' "$WORKFLOW"; then fail 'private packager remains public'; fi
grep -Fq 'name: Validate public release package library' "$WORKFLOW" \
  || fail 'public package feature tests missing'

# The fast workflow is callable by the producer, but routine events must
# have no path to image publication, signing, or producer artifacts.
if grep -Eq 'packages: write|ww-master|release-source|tested-image.tar|producer_artifacts.py record|docker push|release-signing|WW_RELEASE_SIGNING_KEY|wetware/infra' "$FAST_WORKFLOW" "$FAST_PUSH_WORKFLOW"; then
  fail 'fast workflow contains a release operation'
fi

# Six immutable data artifacts feed private assembly; the tested image stays raw.
python3 - "$WORKFLOW" <<'PYGUARD'
from pathlib import Path
import re
import sys
import tempfile

def require(condition, message):
    if not condition:
        raise AssertionError(message)

def validate_boundary(text):
    producer = re.search(r'(?ms)^  build-binaries:\n(.*?)(?=^  [a-z][a-z0-9_-]*:|\Z)', text)[1]
    validation = text.split('  validate-release:\n', 1)[1].split('  release_image:\n', 1)[0]
    image = text.split('  release_image:\n', 1)[1].split('  publish:\n', 1)[0]
    for artifact in ('ww-linux-x86_64', 'ww-linux-aarch64', 'ww-macos-aarch64', 'ww-macos-x86_64', 'ww-linux-musl-x86_64'):
        require(f'artifact: {artifact}\n' in producer, 'missing producer target')
    require('producer_artifacts.py record --root ${{ matrix.bin_path }}' in producer, 'Host receipts missing')
    require('--attempt "${{ github.run_attempt }}" --target "${{ matrix.target }}"' in producer, 'Host provenance missing')
    require('producer_artifacts.py validate-hosts --root artifacts' in validation, 'Host/FHS validation missing')
    require('--attempt "${{ github.run_attempt }}" --target release-source' in validation, 'source provenance missing')
    identity = '--revision "${{ github.sha }}" --run "${{ github.run_id }}"'
    require(identity in producer, 'Host recorder must bind current revision and run')
    require(validation.count(identity) == 2, 'Host validator and source recorder must bind current revision and run')
    require('cp CHANGELOG.md release-source/CHANGELOG.md' in validation and 'cp scripts/install.sh release-source/scripts/install.sh' in validation, 'source inputs missing')
    require('cp "$example"/*.wasm "release-source/examples/$name/bin/"' in validation, 'published examples missing')
    require('artifacts/wasm-artifacts/target/fhs-inventory.json artifacts/ww-linux-x86_64/fhs' in validation,
            'FHS inventory must match the canonical WASM producer')
    require('[ ! -f "artifacts/ww-linux-x86_64/fhs/bin/$name.wasm" ] || continue' in validation, 'do not duplicate command Cells outside the FHS')
    require('ww-release-package' not in text and 'release-input.car' not in text, 'public assembly remains')
    steps = re.split(r'^    - ', validation, flags=re.M)[1:]
    uploads = [step for step in steps if 'uses: actions/upload-artifact@' in step]
    require(len(uploads) == 2, 'source and image need separate artifacts')
    source = [step for step in uploads if '        name: release-source\n' in step]
    require(len(source) == 1 and '        path: release-source/\n' in source[0] and 'archive: false' not in source[0], 'source must be standard ZIP')
    raw = [step for step in uploads if '        path: tested-image.tar\n' in step]
    require(len(raw) == 1 and '        archive: false\n' in raw[0], 'tested image must remain raw')
    for step in uploads:
        require('actions/upload-artifact@cf430e030ddbb5b0abf93d22962f4752f3646cd9' in step and '        if-no-files-found: error\n' in step, 'pinned upload required')
    require('uses: actions/download-artifact@9000827ccba6bdab643e8b6fd33ac0654aef8333' in image and '        name: tested-image.tar\n' in image and '        skip-decompress: true\n' in image and '        digest-mismatch: error\n' in image, 'image consumer must verify tested raw image')

text = Path(sys.argv[1]).read_text()
validate_boundary(text)
mutations = [
    ('--run "${{ github.run_id }}"', '--run "1"'),
    ('--revision "${{ github.sha }}"', '--revision "stale"'),
    ('archive: false', 'archive: true'),
    ('actions/upload-artifact@cf430e030ddbb5b0abf93d22962f4752f3646cd9', 'actions/upload-artifact@v7'),
    ('name: tested-image.tar', 'name: other-image.tar'),
    ('skip-decompress: true', 'skip-decompress: false'),
    ('digest-mismatch: error', 'digest-mismatch: warn'),
    ('--target release-source', '--target unknown'),
    ('producer_artifacts.py validate-hosts', 'producer_artifacts.py record'),
    ('cp CHANGELOG.md release-source/CHANGELOG.md', 'true'),
    ('name: release-source', 'name: different-source'),
    ('cp "$example"/*.wasm', 'true'),
    ('artifacts/wasm-artifacts/target/fhs-inventory.json', 'other.wasm'),
    ('[ ! -f "artifacts/ww-linux-x86_64/fhs/bin/$name.wasm" ] || continue', 'true'),
    ('artifact: ww-linux-aarch64', 'artifact: older-linux-aarch64'),
]
for old, new in mutations:
    require(old in text, 'mutation target missing: '+old)
    try:
        validate_boundary(text.replace(old, new))
    except AssertionError:
        continue
    raise AssertionError('producer boundary accepted mutation: '+old)
print(f'PASS: producer artifact contract and {len(mutations)} mutation controls')
PYGUARD

# Pin workflow-level concurrency and the push wrapper. GitHub rejects
# queue: max with cancel-in-progress: true, so PR cancellation lives in fast.yml
# while push and release retain queue: max in fast-push.yml and rust.yml.
ruby -ryaml - "$WORKFLOW" "$FAST_WORKFLOW" "$FAST_PUSH_WORKFLOW" <<'RUBY'
def trigger_events(workflow)
  header = workflow.split("\non:\n", 2)[1]
  raise 'missing on block' unless header
  triggers = header.split(/^[^ #\s]/, 2)[0]
  triggers.scan(/^  (\w+):/).flatten.sort
end

def concurrency_error(release_text, fast_text, push_text)
  release = YAML.safe_load(release_text)
  fast = YAML.safe_load(fast_text)
  push = YAML.safe_load(push_text)
  pr = "github.event_name == 'pull_request' && github.workflow == 'Fast CI'"
  expected_fast = {
    'group' => "\${{ #{pr} && format('ww-fast-pr-{0}', github.event.pull_request.number) || format('ww-fast-{0}', github.run_id) }}",
    'cancel-in-progress' => "\${{ #{pr} }}"
  }
  expected_release = {
    'group' => 'ww-release-${{ github.ref }}',
    'cancel-in-progress' => false,
    'queue' => 'max'
  }
  branches = 'branches: [ "master", "staging", "glia/first-command" ]'
  return 'Fast CI PR workflow must use per-PR cancellation without queue: max' unless
    fast['name'] == 'Fast CI' &&
    fast['concurrency'] == expected_fast &&
    !fast['concurrency'].key?('queue')
  return 'push and release must keep the same non-canceling per-ref max queue' unless
    push['concurrency'] == expected_release && release['concurrency'] == expected_release
  expected_checks = {
    'uses' => './.github/workflows/fast.yml',
    'permissions' => {
      'contents' => 'read', 'pull-requests' => 'read', 'pages' => 'write', 'id-token' => 'write'
    }
  }
  return 'push wrapper must call Fast CI with the required permissions' unless
    push['name'] == 'Fast CI (push)' && push['jobs'] == { 'checks' => expected_checks }
  return 'Fast CI must run directly only for PRs and reusable callers' unless
    trigger_events(fast_text) == ['pull_request', 'workflow_call']
  return 'push wrapper must handle push only' unless trigger_events(push_text) == ['push']
  return 'release workflow must stay workflow_dispatch only' unless trigger_events(release_text) == ['workflow_dispatch']
  return 'PR and push triggers must cover master, staging and glia/first-command' unless
    fast_text.scan(branches).length == 1 && push_text.scan(branches).length == 1
  nil
end

release_path, fast_path, push_path = ARGV
release_text, fast_text, push_text = ARGV.map { |path| File.read(path) }
error = concurrency_error(release_text, fast_text, push_text)
abort error if error
mutations = [
  [1, "github.event_name == 'pull_request' && github.workflow == 'Fast CI'", "github.event_name == 'pull_request'", 'remove direct-PR workflow guard'],
  [1, "format('ww-fast-pr-{0}', github.event.pull_request.number)", "format('ww-fast-pr-{0}', github.run_id)", 'remove per-PR group identity'],
  [1, "  cancel-in-progress: ${{ github.event_name == 'pull_request' && github.workflow == 'Fast CI' }}", '  cancel-in-progress: true', 'cancel push or reusable calls'],
  [1, "  cancel-in-progress: ${{ github.event_name == 'pull_request' && github.workflow == 'Fast CI' }}", '  cancel-in-progress: false', 'disable PR cancellation'],
  [1, "  cancel-in-progress: ${{ github.event_name == 'pull_request' && github.workflow == 'Fast CI' }}\n", "  cancel-in-progress: ${{ github.event_name == 'pull_request' && github.workflow == 'Fast CI' }}\n  queue: max\n", 'add incompatible queue: max'],
  [1, "on:\n  pull_request:\n", "on:\n  push:\n    branches: [ \"master\", \"staging\", \"glia/first-command\" ]\n  pull_request:\n", 'restore direct push trigger in fast.yml'],
  [1, "branches: [ \"master\", \"staging\", \"glia/first-command\" ]", "branches: [ \"master\", \"staging\" ]", 'drop glia/first-command from PR trigger'],
  [2, '  group: ww-release-${{ github.ref }}', '  group: ww-fast-push-${{ github.ref }}', 'separate push from release queue'],
  [2, '  cancel-in-progress: false', '  cancel-in-progress: true', 'cancel push or release runs'],
  [2, '  queue: max', '  queue: single', 'remove push queue: max'],
  [2, 'branches: [ "master", "staging", "glia/first-command" ]', 'branches: [ "master", "staging" ]', 'drop glia/first-command from push wrapper'],
  [2, '      id-token: write', '      id-token: read', 'reduce push caller permission ceiling'],
  [2, 'uses: ./.github/workflows/fast.yml', 'uses: ./.github/workflows/other.yml', 'wrong reusable workflow'],
  [0, '  group: ww-release-${{ github.ref }}', '  group: ww-release-${{ github.sha }}', 'change release per-ref queue scope']
]
mutations.each do |file_index, old, new, label|
  texts = [release_text, fast_text, push_text]
  raise "mutation target missing for #{label}: #{old.inspect}" unless texts[file_index].include?(old)
  mutated = texts.dup
  mutated[file_index] = texts[file_index].sub(old, new)
  accepted = begin
    concurrency_error(*mutated).nil?
  rescue Psych::SyntaxError
    false
  end
  raise "concurrency guard accepted negative control: #{label}" if accepted
end
puts "PASS: Fast CI concurrency, push/release preservation and #{mutations.length} negative controls"
RUBY

# Execute the workflow's actual join gate, including failure and partial reruns.
python3 - "$WORKFLOW" "$FAST_WORKFLOW" "$FAST_PUSH_WORKFLOW" "$ROOT_DIR/Makefile" <<'PYQUALIFICATION'
import json
from itertools import product
from pathlib import Path
import os
import re
import subprocess
import sys
import tempfile

def require(condition, message):
    if not condition:
        raise AssertionError(message)

def jobs_of(workflow):
    body = workflow.split('\njobs:\n', 1)[1]
    return dict(re.findall(r'^  ([a-z][a-z0-9_-]*):\n(.*?)(?=^  [a-z][a-z0-9_-]*:|\Z)', body, re.M | re.S))

def verify_needs(jobs, job, expected):
    match = re.search(r'^    needs: (.+)$', jobs[job], re.M)
    actual = set(match[1].strip('[]').split(', ')) if match else set()
    require(actual == set(expected.split()), f'{job} has unexpected prerequisites: {actual}')

def run_script(script, **values):
    result = subprocess.run(['bash', '-euo', 'pipefail', '-c', script],
                            env=dict(os.environ, **values), capture_output=True)
    return result.returncode == 0

def run_block(step):
    run = step.split('      run: ', 1)[1]
    if run.startswith('|\n'):
        return '\n'.join(line[8:] for line in run[2:].splitlines() if line.strip())
    return run.splitlines()[0]

def step_env(step, key):
    if '\n      env:\n' not in step:
        return None
    env = step.split('\n      env:\n', 1)[1].split('\n      run:', 1)[0]
    match = re.search(rf'^        {re.escape(key)}: (.+)$', env, re.M)
    return match[1] if match else None

def events(workflow):
    header = workflow.split('\non:\n', 1)[1]
    triggers = re.split(r'^[^ #\s]', header, maxsplit=1, flags=re.M)[0]
    return set(re.findall(r'^  (\w+):', triggers, re.M))

text = Path(sys.argv[1]).read_text()
fast = Path(sys.argv[2]).read_text()
push = Path(sys.argv[3]).read_text()
jobs, fast_jobs = jobs_of(text), jobs_of(fast)

require(events(text) == {'workflow_dispatch'}, 'the producer must require a manual dispatch')
require(events(fast) == {'pull_request', 'workflow_call'}, 'fast checks must run directly for PRs and accept callers')
require(events(push) == {'push'}, 'only pushes enter the Fast CI release queue')
for workflow in (fast, push):
    require('branches: [ "master", "staging", "glia/first-command" ]' in workflow, 'fast triggers must cover master, staging and glia/first-command')
for job, name in {'fmt': 'Check formatting', 'clippy': 'Clippy', 'solidity': 'Solidity (Foundry)'}.items():
    require(f'    name: {name}\n' in fast_jobs[job], 'required PR check renamed: ' + name)
require('\npermissions:\n  contents: read\n\n' in fast, 'shared checks must default to read-only')
for job, body in fast_jobs.items():
    if job != 'pages':
        require('pages: write' not in body and 'id-token: write' not in body, 'publishing permissions on ' + job)
checks = 'lockfiles fmt clippy solidity fast-rust fast-p3 fast-glia fuzz-corpus test-stdlib test-architecture-map'
fast_needs = 'lockfiles fmt clippy solidity test-architecture-map fuzz-corpus test-stdlib fast-rust'
verify_needs(fast_jobs, 'test', checks)
require(set(fast_jobs) == set(checks.split()) | {'test', 'fast', 'changes', 'pages'}, 'unexpected job in fast tier')
verify_needs(fast_jobs, 'fast', fast_needs)
# The Fast aggregate runs only on direct PR execution (its job if requires
# github.event_name == 'pull_request'), so push and release qualification skip
# it and cannot gain a new failure mode. Its needs are also a strict subset of
# the required Test gate, a structural invariant.
require(set(fast_needs.split()) < set(checks.split()), 'Fast needs must be a strict subset of Test needs')
require('fast-p3' not in fast_needs.split(), 'Fast must not depend on the integration job')
require('fast' not in checks.split(), 'Test must not depend on the advisory aggregate')
for check in checks.split():
    require('\n    if:' not in fast_jobs[check], f'fast check may be skipped: {check}')
# The lockfiles sweep serializes the whole native tier behind admission and
# turned one hung git fetch into a 4h30m tier stall. clippy, fast-rust and
# test-stdlib enforce the workspaces they compile through --locked at
# resolution time -- a cache hit cannot skip resolution -- and the fuzz lane
# verifies its own workspace in-lane before cargo-fuzz builds, so none of
# them waits for the full sweep. The lockfiles job still runs for the Test
# gate and the wasmtime security evidence.
for job in ('clippy', 'fast-rust', 'test-stdlib', 'fuzz-corpus'):
    verify_needs(fast_jobs, job, '')

def fuzz_lockfile_check(body):
    steps = re.split(r'^    - ', body, flags=re.M)[1:]
    lock = [i for i, s in enumerate(steps) if s.startswith('name: Check fuzz workspace lockfile\n')]
    build = [i for i, s in enumerate(steps) if s.startswith('name: Build fuzz targets\n')]
    if len(lock) != 1 or len(build) != 1 or lock[0] >= build[0]:
        return False
    step = steps[lock[0]]
    return ('run: cargo metadata --locked --format-version 1 '
            '--manifest-path fuzz/Cargo.toml >/dev/null' in step
            and 'cargo fuzz' not in step)

require(fuzz_lockfile_check(fast_jobs['fuzz-corpus']),
        'the fuzz lane must verify its locked workspace before building')
require(not fuzz_lockfile_check(fast_jobs['fuzz-corpus'].replace('name: Check fuzz workspace lockfile\n', 'name: Renamed step\n')),
        'accepted a fuzz lane without the workspace check')
require(not fuzz_lockfile_check(fast_jobs['fuzz-corpus'].replace('--locked --format-version 1 ', '')),
        'accepted a fuzz workspace check without locked resolution')
# Pull request runs restore base-branch Rust caches but must not save
# PR-scoped caches. Push and dispatch callers keep save-if true.
cache_policy = "${{ github.event_name != 'pull_request' }}"
expected_rust_caches = {
    'fuzz-corpus': '      with:\n        key: fuzz-corpus\n'
                   '        workspaces: fuzz -> target\n'
                   f'        save-if: {cache_policy}\n',
    'clippy': f'      with:\n        save-if: {cache_policy}\n',
    'test-stdlib': '      with:\n        key: stdlib\n        workspaces: |\n'
                   '          crates/wagi-guest -> target\n'
                   '          std/kernel -> target\n'
                   '          std/status -> target\n'
                   f'        save-if: {cache_policy}\n',
    'fast-rust': f'      with:\n        key: fast-rust\n        save-if: {cache_policy}\n',
    'fast-p3': f'      with:\n        key: fast-p3\n        save-if: {cache_policy}\n',
    'fast-glia': f'      with:\n        key: fast-glia\n        save-if: {cache_policy}\n',
}
for job, expected in expected_rust_caches.items():
    steps = re.split(r'^    - ', fast_jobs[job], flags=re.M)[1:]
    caches = [step for step in steps if step.startswith('uses: Swatinem/rust-cache@')]
    require(len(caches) == 1, f'{job} must keep one Rust cache step')
    require(caches[0].startswith(
        'uses: Swatinem/rust-cache@d1527c8f67ef9af357290475d4af4b0fab8f12e0 '),
        f'{job} Rust cache action pin changed')
    require(expected in caches[0], f'{job} Rust cache inputs or save policy changed')
    if job == 'clippy':
        require(re.search(r'^        (?:shared-key|key|prefix-key):', caches[0], re.M) is None,
                'Clippy must keep the default GITHUB_JOB-based Rust cache key')
require(fast.count('uses: Swatinem/rust-cache@') == len(expected_rust_caches),
        'unexpected Rust cache invocation in Fast CI')
require(fast.count(f'save-if: {cache_policy}') == len(expected_rust_caches),
        'PR Rust caches must be restore-only')
require('save-if:' not in text, 'release workflow Rust cache behavior must remain unchanged')
def save_enabled(event_name):
    match = re.fullmatch(r"\$\{\{\s*github\.event_name != '([^']+)'\s*\}\}", cache_policy)
    require(match is not None, 'save-if must compare github.event_name')
    return event_name != match.group(1)
# Reusable workflow calls inherit their caller's event context: fast-push
# supplies push; rust.yml release qualification supplies workflow_dispatch.
require(events(push) == {'push'} and 'uses: ./.github/workflows/fast.yml' in push,
        'push Fast CI caller must inherit push event context')
require(events(text) == {'workflow_dispatch'} and
        'uses: ./.github/workflows/fast.yml' in jobs['checks'],
        'release qualification caller must inherit workflow_dispatch event context')
for event_name, expected_save in [('pull_request', False), ('push', True), ('workflow_dispatch', True)]:
    require(save_enabled(event_name) == expected_save,
            f'save-if must evaluate to {expected_save} for {event_name}')
# Both jobs start from lockfiles and provision their own runner. Dispatch
# retains its existing P3 producer targets and skips the fast steps.
non_dispatch = "github.event_name != 'workflow_dispatch'"
def runner_steps(job):
    verify_needs(fast_jobs, job, 'lockfiles')
    body = fast_jobs[job]
    require('continue-on-error:' not in body, f'{job} must propagate failures')
    steps = re.split(r'^    - ', body, flags=re.M)[1:]
    setup = [step for step in steps if step.startswith('uses: ')]
    require([step.splitlines()[0].split('@')[0] for step in setup] == [
        'uses: actions/checkout', 'uses: ./.github/actions/setup-wasi-p3',
        'uses: Swatinem/rust-cache', 'uses: ./.github/actions/setup-kubo',
    ], f'{job} requires checkout, WASI P3, cache and Kubo in order')
    require('submodules: recursive' in setup[0] and f'key: {job}\n' in setup[2],
            f'{job} requires recursive checkout and a separate cache')
    for step in setup:
        require(re.findall(r'^      if: (.+)$', step, re.M) == [non_dispatch],
                f'incorrect {job} step condition')

    return steps

glia = runner_steps('fast-glia')
require(len(glia) == 5 and glia[-1].startswith('name: ') and 'shell: bash' in glia[-1],
        'Glia must run after its prerequisites in one Bash step')
require(re.findall(r'^      if: (.+)$', glia[-1], re.M) == [non_dispatch], 'incorrect Glia test condition')
command = 'make -j1 test-glia-stage test-glia-installation'
require(command in glia[-1] and fast.count('test-glia-stage') == fast.count('test-glia-installation') == 1,
        'run both Glia targets together exactly once')
require('test-glia-' not in jobs['build-wasm'], 'manual producer coverage changed')
p3 = runner_steps('fast-p3')
review = "github.event_name == 'pull_request' || (github.event_name == 'push' && github.ref == 'refs/heads/master')"
for case in ('attenuated_runtime_recursively_denies_returned_executor_through_real_wasm',
             'explicit_guest_reads_bound_cache_retention_across_host_restart',
             'verified_read::explicit_guest_reads_verify_chunked_files_and_retry',
             'recipient_revocation_rejects_spawn_prepared_before_revoke_through_real_wasm',
             'wasm_guest_reads_first_http_chunk_before_upstream_finishes'):
    matches = [step for step in p3 if case in step]
    require(len(matches) == 1 and re.findall(r'^      if: (.+)$', matches[0], re.M) == [review],
            'missing or incorrectly gated P3 coverage for ' + case)
    if 'explicit_guest_reads' in case:
        require('WW_TEST_REQUIRE_KUBO: "1"' in matches[0] and
                any('setup-kubo' in step for step in p3[:p3.index(matches[0])]),
                'guest cache checks require Kubo setup')

stage = 'real_cell_stage'
signed = 'glia_installation::signed_tools_follow_the_running_host_root'
makefile = Path(sys.argv[4]).read_text()
# real_cell_stage is ignored by default. The two core_commands::emission
# tests are ordinary tests. A filter can drop them while the stage marker
# still passes, so check the entire rule, including any continuation lines.
def full_stage_suite(source):
    rules = re.findall(r'^test-glia-stage[ \t]*:.*(?:\n\t.*)*', source, re.M)
    return rules == ['test-glia-stage: glia-stage-fixtures\n'
                     '\tcargo test --locked -p ww --test glia_stage -- --include-ignored']

require(full_stage_suite(makefile), 'test-glia-stage must run the full unfiltered glia_stage suite')
for flags in ('--ignored', '--include-ignored --exact real_cell_stage',
              '--include-ignored --skip core_commands::emission'):
    filtered = makefile.replace('--test glia_stage -- --include-ignored', '--test glia_stage -- ' + flags)
    require(not full_stage_suite(filtered), 'accepted filtered glia_stage recipe: ' + flags)

installation = makefile.split('\ntest-glia-installation: ', 1)[1].split('\n\n', 1)[0]
for required in ('$(FHS_COMPONENTS) glia-stage-fixtures', 'WW_TEST_REQUIRE_KUBO=1 cargo test',
                 '--test cli_image_update', '--ignored --exact ' + signed, '--test-threads=1'):
    require(required in installation, 'signed installation target requires ' + required)

# Exercise the real workflow shell with deterministic Make output. A failed
# pipeline must fail even when both result lines were already printed.
script = run_block(glia[-1])
require('set -euo pipefail' in script, 'Glia must propagate pipeline failures')
stub = """make() {
    [[ "$*" == "-j1 test-glia-stage test-glia-installation" ]] || return 2
    printf '%s\\n' "$OUTPUT"
    return "$MAKE_STATUS"
}
"""
with tempfile.TemporaryDirectory() as temp:
    def qualifies(lines, status=0):
        return run_script(stub + script, RUNNER_TEMP=temp, OUTPUT='\n'.join(lines), MAKE_STATUS=str(status))

    passed = [f'test {case} ... ok' for case in (stage, signed)]
    require(qualifies(passed), 'Glia rejected both passing cases')
    require(not qualifies(passed, 1), 'Glia ignored a Make failure')
    require(not qualifies(['running 0 tests']), 'Glia accepted zero tests')
    for case, other in (passed, passed[::-1]):
        for invalid in ([], [case, case], [case.replace('... ok', '... ignored')], ['echo ' + case]):
            require(not qualifies([other, *invalid]), 'Glia accepted invalid evidence for ' + case)
print('PASS: independent Glia prerequisites and exact stage and installation execution')

stdlib_steps = re.split(r'^    - ', fast_jobs['test-stdlib'], flags=re.M)[1:]
cache_step, clean_step, test_step = stdlib_steps[-3:]
require(cache_step.startswith('uses: Swatinem/rust-cache@'), 'stdlib cache must precede invalidation')
require(clean_step.startswith('name: Invalidate restored system bindings\n'), 'stdlib must invalidate restored bindings')
require(not re.search(r'^      (if|continue-on-error|working-directory):', clean_step, re.M),
        'stdlib invalidation must run from the repository root and fail the job, including on release dispatch')
require(run_block(clean_step).splitlines() == [
    f'cargo clean --locked -p system --manifest-path std/{package}/Cargo.toml'
    for package in ('kernel', 'status')
], 'stdlib invalidation must only clean system in both standalone targets')
require(test_step.startswith('name: Run standalone standard-library tests\n'), 'stdlib tests must follow invalidation')

verify_needs(fast_jobs, 'fast-p3', 'lockfiles')
# The dispatch caller executes both suites in the required WASM producer.
# On PRs and pushes the fast job must execute both in order, on one runner.
p3_commands = ['make test-p3-fixture', 'make test-guest-session-cancel']
p3_steps = re.split(r'^    - ', fast_jobs['fast-p3'], flags=re.M)[1:]
p3_cache = next(i for i, step in enumerate(p3_steps) if step.startswith('uses: Swatinem/rust-cache@'))
p3_preflight = [i for i, step in enumerate(p3_steps) if 'bash scripts/ensure_p3_cid_inputs.sh' in step]
require(len(p3_preflight) == 1, 'fast P3 must initialize optional native CID inputs once')
p3_init = p3_steps[p3_preflight[0]]
require(p3_init.startswith('name: Initialize optional native CID inputs\n'),
        'fast P3 preflight step must remain named for ordering checks')
require(re.findall(r'^      if: (.+)$', p3_init, re.M) == ["github.event_name != 'workflow_dispatch'"],
        'fast P3 preflight must match native P3 step conditions')
require('P3_TARGET_DIR' not in p3_init and 'target/p3' not in p3_init,
        'fast P3 preflight must target native Cargo output, not Wasm components')
require('continue-on-error:' not in p3_init, 'fast P3 preflight failures must fail the job')
p3_fixture = next(i for i, step in enumerate(p3_steps) if '      run: make test-p3-fixture\n' in step)
require(p3_cache < p3_preflight[0] < p3_fixture,
        'fast P3 preflight must run after cache restoration and before the first native build')
require(fast.count('ensure_p3_cid_inputs.sh') == 1 and 'ensure_p3_cid_inputs.sh' not in text,
        'optional CID preflight must remain exclusive to Fast P3')
p3_cache_steps = [step for step in p3_steps if 'WW_CWASM_DIR' in step]
require({step.splitlines()[0] for step in p3_cache_steps} == {
    'name: Test owner admission and native CLI grants through stock PID0',
    'name: Test Composer whiteout admission and retention',
    'name: Test production and experimental Topic bindings and ordinary Cells',
}, 'Wasmtime cache must stay scoped to audited P3 steps')
require('WW_CWASM_DIR' not in fast.split('\njobs:\n', 1)[0], 'Wasmtime cache must not be global workflow env')
for job, body in fast_jobs.items():
    if job != 'fast-p3':
        require('WW_CWASM_DIR' not in body, 'Wasmtime cache must stay out of ' + job)
def cache_directory(step):
    direct = step_env(step, 'WW_CWASM_DIR')
    if direct:
        return direct
    match = re.search(r'WW_CWASM_DIR="([^"]+)"', step)
    return match[1] if match else None
cache_dirs = [cache_directory(step) for step in p3_cache_steps]
require(all(path and path.startswith('${{ runner.temp }}/') and 'target' not in path
            for path in cache_dirs), 'Wasmtime cache must use fresh runner-temporary directories')
require(len(set(cache_dirs)) == len(cache_dirs), 'Wasmtime cache directories must be isolated per step')
require(sorted(line.strip() for line in fast.splitlines() if 'ww-cwasm' in line) == sorted([
    'WW_CWASM_DIR: ${{ runner.temp }}/ww-cwasm-topic',
    'WW_CWASM_DIR: ${{ runner.temp }}/ww-cwasm',
    'WW_CWASM_DIR="${{ runner.temp }}/ww-cwasm-composer" \\',
]), 'Wasmtime cache directories must not enter caches or artifacts')
topic_step = next(step for step in p3_steps
                  if step.startswith('name: Test production and experimental Topic bindings and ordinary Cells\n'))
require(step_env(topic_step, 'CARGO_TARGET_DIR') == '${{ github.workspace }}/target',
        'Topic step must retain native Cargo target configuration')
require(step_env(topic_step, 'WW_CWASM_DIR') == '${{ runner.temp }}/ww-cwasm-topic',
        'Topic step must use its isolated runner-temporary Wasmtime cache')
composer_step = next(step for step in p3_steps
                     if step.startswith('name: Test Composer whiteout admission and retention\n'))
require(step_env(composer_step, 'WW_TEST_REQUIRE_KUBO') == '"1"',
        'Composer step must retain required Kubo isolation')
require(run_block(composer_step).splitlines() == [
    'cargo test --locked -p cell --lib whiteout',
    'cargo test --locked -p cell --test composer_kubo whiteout',
    'cargo test --locked -p ww --lib deployment::tests::',
    'WW_CWASM_DIR="${{ runner.temp }}/ww-cwasm-composer" \\',
    '  cargo test --locked -p ww --test image_check',
], 'Composer Wasmtime cache must apply only to the image_check command')
for body, expected_conditions in [(fast_jobs['fast-p3'], ["github.event_name != 'workflow_dispatch'"]),
                                  (jobs['build-wasm'], [])]:
    steps = re.split(r'^    - ', body, flags=re.M)[1:]
    fixture_steps = [step for step in steps if any(f'      run: {cmd}\n' in step for cmd in p3_commands)]
    require([run_block(step) for step in fixture_steps] == p3_commands, 'incomplete or reordered P3 coverage')
    for step in fixture_steps:
        require(re.findall(r'^      if: (.+)$', step, re.M) == expected_conditions,
                'incorrect P3 fixture condition')
        require('continue-on-error:' not in step, 'P3 fixture failures must fail the job')
verify_needs(fast_jobs, 'pages', 'changes test')
require("if: github.event_name == 'push' && github.ref == 'refs/heads/master' && needs.changes.outputs.architecture_map == 'true'" in fast_jobs['pages'],
        'fast workflow Pages deployment requires a matching master push')
require('uses: ./.github/workflows/architecture-map.yml' in fast_jobs['pages'] and
        'uses: ./.github/workflows/architecture-map.yml' in jobs['pages'], 'Pages renderer must remain shared')
require('if: ${{ !inputs.validation_only }}' in jobs['pages'], 'validation-only dispatch must skip Pages')
verify_needs(jobs, 'pages', 'test')

# Verify both the event boundary and the exact revision before starting builds.
for job, expected in {
    'checks': 'admission', 'build': 'admission', 'build-wasm': 'admission',
    'test-host': 'build build-wasm', 'test': 'checks test-host',
    'build-binaries': 'build build-wasm',
}.items():
    verify_needs(jobs, job, expected)
# These Host tests can skip or build a substitute when a fixture is absent.
# Full qualification must check the downloaded inputs before starting Cargo.
host = jobs['test-host']
fixtures = ['std/kernel/bin/main.wasm', 'std/status/bin/status.wasm',
            'target/fhs-inventory.json', 'target/fhs/boot/kernel.wasm', 'target/fhs/boot/auth.wasm', 'target/fhs/bin/status.wasm', 'target/fhs/bin/welcome.wasm', 'target/owner-policy.wasm']
fixtures += [f'examples/{name}/bin/{name}.wasm'
             for name in ('counter', 'discovery', 'echo', 'oracle', 'snap-hello-rs', 'welcome')]
for directory, binary in [('authority-probe', 'authority_probe'), ('gate2b-root', 'gate2b_root_probe'),
                          ('native-p3-fixture/kernel', 'native_p3_fixture'),
                          ('native-p3-fixture', 'native_p3_fixture'), ('routing-key-probe', 'routing_key_probe'),
                          ('stream-lifecycle-probe', 'stream_lifecycle_probe')]:
    fixtures.append(f'target/{directory}/wasm32-wasip3/release/{binary}.wasm')
before_tests, test_step = host.split('    - name: Run host workspace tests\n', 1)
for path in fixtures:
    require(f'        test -s {path}\n' in before_tests, 'missing full-tier fixture requirement: ' + path)
for flag in ('WW_TEST_REQUIRE_KUBO', 'WW_REQUIRE_P3_FIXTURES', 'WW_USE_PREBUILT_AUTHORITY_PROBE'):
    require(f'{flag}: "1"' in test_step.split('    - name:', 1)[0], 'Host test flag missing: ' + flag)
require('uses: ./.github/workflows/fast.yml' in jobs['checks'], 'full qualification must include fast checks')
admission = re.split(r'^    - ', jobs['admission'], flags=re.M)[1]
require('EXPECTED_SHA: ${{ inputs.expected_sha }}' in admission and
        'VALIDATION_ONLY: ${{ inputs.validation_only }}' in admission, 'dispatch inputs must bind the admission gate')
revision = 'a' * 40
good = dict(GITHUB_EVENT_NAME='workflow_dispatch', GITHUB_RUN_ATTEMPT='1', GITHUB_SHA=revision,
            EXPECTED_SHA=revision, GITHUB_REF='refs/heads/master', VALIDATION_ONLY='false')
for overrides, accepted in (
    ({}, True),
    ({'GITHUB_REF': 'refs/heads/measurement', 'VALIDATION_ONLY': 'true'}, True),
    ({'EXPECTED_SHA': 'b' * 40}, False), ({'EXPECTED_SHA': ''}, False),
    ({'GITHUB_RUN_ATTEMPT': '2'}, False), ({'GITHUB_EVENT_NAME': 'pull_request'}, False),
    ({'GITHUB_EVENT_NAME': 'push'}, False), ({'GITHUB_REF': 'refs/heads/staging'}, False),
    ({'GITHUB_REF': 'refs/tags/v1', 'VALIDATION_ONLY': 'true'}, False),
    ({'VALIDATION_ONLY': 'true'}, False),
):
    require(run_script(run_block(admission), **(good | overrides)) == accepted,
            f'wrong dispatch admission for {overrides}')

for collection in (jobs, fast_jobs):
    require('name: Test\n' in collection['test'] and 'if: ${{ always() }}' in collection['test'],
            'the Test check must evaluate skipped and failed prerequisites')
statuses = ('success', 'failure', 'cancelled', 'skipped', '')
fast_gate = fast_jobs['test']
require('RESULTS: ${{ toJSON(needs) }}' in fast_gate, 'fast Test requires all dependency results')
all_pass = {check: {'result': 'success'} for check in checks.split()}
for check in all_pass:
    for status in statuses:
        results = {**all_pass, check: {'result': status}}
        require(run_script(run_block(fast_gate), RESULTS=json.dumps(results)) == (status == 'success'),
                f'fast Test admitted incorrect result for {check}={status!r}')
extra = {**all_pass, 'unexpected': {'result': 'success'}}
require(not run_script(run_block(fast_gate), RESULTS=json.dumps(extra)), 'fast Test admitted an extra check')
require(not run_script(run_block(fast_gate), RESULTS='{}'), 'fast Test admitted an empty result set')
for check in all_pass:
    results = {key: value for key, value in all_pass.items() if key != check}
    require(not run_script(run_block(fast_gate), RESULTS=json.dumps(results)), 'fast Test admitted a missing ' + check)
require('name: Fast' in fast_jobs['fast'], 'the Fast aggregate must keep its check name')
require("if: ${{ always() && github.event_name == 'pull_request' }}" in fast_jobs['fast'],
        'the Fast aggregate must run only on direct PRs and evaluate skipped and failed prerequisites')
require('length == 10' in run_block(fast_gate), 'fast Test must require all ten results')
aggregate_gate = fast_jobs['fast']
require('RESULTS: ${{ toJSON(needs) }}' in aggregate_gate, 'Fast requires all dependency results')
require('length == 8' in run_block(aggregate_gate), 'Fast must require all eight results')
aggregate_pass = {check: {'result': 'success'} for check in fast_needs.split()}
for check in aggregate_pass:
    for status in statuses:
        results = {**aggregate_pass, check: {'result': status}}
        require(run_script(run_block(aggregate_gate), RESULTS=json.dumps(results)) == (status == 'success'),
                f'Fast admitted incorrect result for {check}={status!r}')
require(not run_script(run_block(aggregate_gate), RESULTS='{}'), 'Fast admitted an empty result set')
for check in aggregate_pass:
    results = {key: value for key, value in aggregate_pass.items() if key != check}
    require(not run_script(run_block(aggregate_gate), RESULTS=json.dumps(results)), 'Fast admitted a missing ' + check)

full_gate = jobs['test']
for name, node in [('HOST_RESULT', 'test-host'), ('CHECKS_RESULT', 'checks')]:
    require(f'{name}: ${{{{ needs.{node}.result }}}}' in full_gate, 'full Test result binding missing: ' + node)
for host, common in product(statuses, repeat=2):
    require(run_script(run_block(full_gate), HOST_RESULT=host, CHECKS_RESULT=common) ==
            (host == common == 'success'), 'full Test admitted incorrect dependency result')

image_gate = re.split(r'^    - ', jobs['release_image'], flags=re.M)[1]
require('SOURCE_ATTEMPT: ${{ needs.validate-source-container.outputs.qualified_attempt }}' in image_gate,
        'image gate must bind the source attempt before artifact download')
for run, source_attempt in [('1', '1'), ('1', ''), ('1', '2'), ('2', '1'), ('2', '2')]:
    require(run_script(run_block(image_gate), GITHUB_RUN_ATTEMPT=run, SOURCE_ATTEMPT=source_attempt) ==
            (run == source_attempt == '1'), 'image gate admitted incorrect attempt')

source = jobs['validate-source-container']
validation = jobs['validate-release']
require('    needs: [test, validate-release, validate-source-container]\n' in jobs['release_image'],
        'image-only reruns must directly bind source qualification')
require('    needs: build-wasm\n' in source, 'source must run independently of native producers and Host tests')
verify_needs(jobs, 'validate-release', 'admission test build-binaries build-wasm validate-source-container')
require("if: ${{ always() && needs.admission.result == 'success' }}" in validation.split('    steps:', 1)[0],
        'join requires admission and must evaluate failed or skipped producers')
require('ww-validated:source' not in validation, 'source build must leave the serial artifact-validation job')
require('name: wasm-artifacts' in source, 'source must consume canonical WASM artifacts')
require('path: artifacts/wasm-artifacts' in source, 'source inputs must remain isolated from the checkout')
for command in (
    'cp -R artifacts/wasm-artifacts/target/fhs target/',
    'cp artifacts/wasm-artifacts/target/fhs-inventory.json target/',
    'docker build --build-arg WW_BUILD_GIT_SHA="${{ github.sha }}" -f Containerfile -t ww-validated:source .',
    'bash tests/test_container_boot.sh ww-validated:source artifacts/wasm-artifacts/target/fhs',
):
    require(command in source, 'canonical exact-revision source qualification missing: ' + command)
dispatch = text.split('  workflow_dispatch:\n', 1)[1].split('\n#', 1)[0]
require('validation_only:' in dispatch and 'type: boolean' in dispatch and 'default: true' in dispatch,
        'full dispatch must default to validation only')
require('!inputs.validation_only' in jobs['release_image'].split('    steps:', 1)[0],
        'measurement dispatch must not publish the image')
require('qualified_attempt: ${{ steps.qualification.outputs.attempt }}' in source,
        'source must expose the completed qualification attempt')
source_steps = re.split(r'^    - ', source, flags=re.M)[1:]
boot = next(i for i, step in enumerate(source_steps) if 'bash tests/test_container_boot.sh ww-validated:source' in step)
qualification = next(i for i, step in enumerate(source_steps) if 'id: qualification' in step)
require(qualification >= boot, 'attempt receipt must follow source boot')
require('github.run_attempt' in source_steps[qualification] and '$GITHUB_OUTPUT' in source_steps[qualification],
        'attempt receipt must bind the current run attempt')
require('if:' not in source_steps[qualification], 'failed boot must not emit an attempt receipt')
first = re.split(r'^    - ', validation, flags=re.M)[1]
require('Require current-attempt full qualification' in first, 'qualification gate must precede artifact checks and uploads')
require('if:' not in first, 'qualification gate must not be conditional')
for variable, expression in {
    'SOURCE_RESULT': 'needs.validate-source-container.result',
    'SOURCE_ATTEMPT': 'needs.validate-source-container.outputs.qualified_attempt',
    'RUN_ATTEMPT': 'github.run_attempt',
    'TEST_RESULT': 'needs.test.result',
    'PRODUCER_RESULT': 'needs.build-binaries.result',
    'WASM_RESULT': 'needs.build-wasm.result',
}.items():
    require(f'{variable}: ${{{{ {expression} }}}}' in first, 'incorrect gate binding: ' + variable)
script = run_block(first)
variables = ('SOURCE_RESULT', 'TEST_RESULT', 'PRODUCER_RESULT', 'WASM_RESULT')
cases = 0
for results in product(statuses, repeat=len(variables)):
    passed = run_script(script, SOURCE_ATTEMPT='1', RUN_ATTEMPT='1', **dict(zip(variables, results)))
    require(passed == all(result == 'success' for result in results), 'incorrect gate outcome: ' + repr(results))
    cases += 1
# A rerun can reuse successful prerequisites from an earlier attempt. Require
# a fresh dispatch even if the source job reports the new attempt.
for run, source_attempt in [('1', ''), ('1', '2'), ('2', '1'), ('2', '2'), ('', '')]:
    require(not run_script(script, SOURCE_ATTEMPT=source_attempt, RUN_ATTEMPT=run, **dict.fromkeys(variables, 'success')),
            f'gate accepted attempts run={run!r} source={source_attempt!r}')
    cases += 1
print(f'PASS: parallel source dependency graph and {cases} executed qualification cases')
PYQUALIFICATION

echo "PASS: ww release workflow builds images without directly deploying ww-master"
