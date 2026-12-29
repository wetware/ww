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
# Parse needs as YAML so a multiline list cannot hide a scheduling edge.
def independent_lanes?(jobs)
  %w[fast-p3 fast-glia].all? { |job| !jobs.fetch(job).key?('needs') }
end

jobs = YAML.safe_load(fast_text).fetch('jobs')
abort 'P3 and Glia must start alongside the lockfile sweep' unless independent_lanes?(jobs)
%w[fast-p3 fast-glia].each do |lane|
  ['lockfiles', ['lockfiles']].each do |needs|
    serialized = jobs.merge(lane => jobs.fetch(lane).merge('needs' => needs))
    abort "accepted serialized #{lane}" if independent_lanes?(serialized)
  end
end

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
        lines = []
        for line in run[2:].splitlines():
            if line.startswith('        '):
                lines.append(line[8:])
            elif not line.strip():
                continue
            else:
                break
        return '\n'.join(lines)
    return run.splitlines()[0]

def step_env(step, key):
    if '\n      env:\n' not in step:
        return None
    env = step.split('\n      env:\n', 1)[1].split('\n      run:', 1)[0]
    match = re.search(rf'^        {re.escape(key)}: (.+)$', env, re.M)
    return match[1] if match else None

P3_EVENT_COND = "github.event_name != 'workflow_dispatch'"
P3_FULL_COND = "github.event_name == 'pull_request' || (github.event_name == 'push' && github.ref == 'refs/heads/master')"
P3_CACHE_SAVE_IF = "${{ github.event_name != 'pull_request' }}"
P3_PARALLEL_SHARDS = ['fixtures', 'host', 'topic-confinement']
P3_ALL_SHARDS = P3_PARALLEL_SHARDS + ['serial']
P3_MATRIX_EXPR = """${{ fromJSON(github.event_name == 'pull_request' && '["fixtures","host","topic-confinement"]' || ((github.event_name == 'push' && (github.ref == 'refs/heads/master' || github.ref == 'refs/heads/staging' || github.ref == 'refs/heads/glia/first-command')) || github.event_name == 'workflow_dispatch') && '["serial"]' || '["invalid"]') }}"""

def p3_matrix_any(*shards):
    return "(" + " || ".join(f"matrix.shard == '{shard}'" for shard in shards) + ")"

def p3_matrix_for(event_name, ref):
    if event_name == 'pull_request':
        return list(P3_PARALLEL_SHARDS)
    if event_name == 'push' and ref in ('refs/heads/master', 'refs/heads/staging', 'refs/heads/glia/first-command'):
        return ['serial']
    if event_name == 'workflow_dispatch':
        return ['serial']
    return ['invalid']

def p3_cache_writers(event_name, ref):
    # Cache step has if: event != workflow_dispatch and save-if event != pull_request.
    if event_name in ('pull_request', 'workflow_dispatch'):
        return []
    return [s for s in p3_matrix_for(event_name, ref) if s in P3_ALL_SHARDS and s != 'invalid']

def p3_step_kind(step):
    first = step.splitlines()[0]
    if first.startswith('uses: actions/checkout@'):
        return 'actions/checkout'
    if first.startswith('uses: ./.github/actions/setup-wasi-p3'):
        return 'setup-wasi-p3'
    if first.startswith('uses: Swatinem/rust-cache@'):
        return 'rust-cache'
    if first.startswith('uses: ./.github/actions/setup-kubo'):
        return 'setup-kubo'
    if first.startswith('name: '):
        return first[len('name: '):]
    return '<unknown>'

def p3_inventory_step_outcomes(shard, full):
    expected = {'p3_preflight'}
    if shard == 'fixtures':
        expected |= {'p3_native', 'p3_guest_rpc'}
    elif shard == 'host':
        expected |= {'p3_runtime', 'p3_interface'}
        if full:
            expected |= {'p3_kubo_setup', 'p3_runtime_kubo', 'p3_owner', 'p3_composer'}
    elif shard == 'topic-confinement':
        expected |= {'p3_topic'}
        if full:
            expected |= {'p3_recursive', 'p3_kubo_setup', 'p3_cid', 'p3_recipient', 'p3_outbound'}
    elif shard == 'serial':
        expected |= {'p3_native', 'p3_guest_rpc', 'p3_runtime', 'p3_interface', 'p3_topic'}
        if full:
            expected |= {
                'p3_recursive', 'p3_kubo_setup', 'p3_runtime_kubo', 'p3_owner',
                'p3_composer', 'p3_cid', 'p3_recipient', 'p3_outbound',
            }
    else:
        raise AssertionError('unknown P3 shard: ' + shard)
    return expected

P3_TEST_IDS = {
    'p3_preflight', 'p3_native', 'p3_guest_rpc', 'p3_runtime', 'p3_recursive',
    'p3_interface', 'p3_topic', 'p3_kubo_setup', 'p3_runtime_kubo', 'p3_owner',
    'p3_composer', 'p3_cid', 'p3_recipient', 'p3_outbound',
}

P3_REQUIRED_MARKERS = {
    'Validate fast-p3 matrix and event': [
        'case "$P3_SHARD" in', 'fixtures|host|topic-confinement)', 'serial)',
        'unknown P3 matrix shard or event combination', 'P3_SHARD', 'P3_EVENT', 'P3_REF',
    ],
    'Run native P3 fixture': ['make test-p3-fixture'],
    'Run guest RPC session cancellation': ['make test-guest-session-cancel'],
    'Test Runtime wire contract and pipelined execution': [
        'guest_pipelines_spawn_for_all_inputs',
        'only_verified_absence_is_missing',
        'standalone_runtime_rejects_bad_bytecode_and_unprovisioned_retrieval',
        'native_and_guest_agree_on_runtime_id',
        'method_guards_follow_executors',
        'rejects_malformed_inputs_before_retrieval',
        'rejects_inconsistent_or_uninitialized_outcomes',
        'launcher::content_tests::verified_content_preserves_identity_and_pipeline_outcomes',
        'launcher::ownership_tests::content::concurrent_loads_share_code_but_keep_owner_and_fuel',
        'launcher::ownership_tests::content::overlapping_cold_loads_publish_one_executor_per_shared_grant',
        'launcher::ownership_tests::content::retirement_cancels_compilation_wait_and_breaks_pipeline',
        'launcher::ownership_tests::content::cancellation_and_retirement_release_retrieval_permits',
        'image::selection::tests::executable_directory_and_absence_require_verified_edges',
        'image::selection::tests::executable_raw_supports_exact_component_limit_and_canonical_identity',
        'image::selection::tests::executable_assembles_only_verified_chunks_under_component_limit',
        '--test-threads=2',
    ],
    'Test recursive attenuation through real Wasm': [
        'attenuated_runtime_recursively_denies_returned_executor_through_real_wasm',
        '--exact "$case_name"',
        '--format pretty --color never',
    ],
    'Test interface generations, discovery and ordinary dialing': [
        'host::interfaces::tests::loss_and_overflow_discard_continuity_even_for_equal_snapshots',
        'host::discovery::tests::ordinary_stream_survives_pending_discovery_to_same_peer',
        'host::interfaces::',
        'host::discovery::tests::',
        '--test-threads=2',
    ],
    'Test production and experimental Topic bindings and ordinary Cells': [
        'host::multicast::tests::ingress_requires_the_selected_link_group_and_unicast_source',
        'tests::inherited_dispatch_and_streaming_callbacks',
        'tests::method_capture_uses_declaring_interface',
        'ordinary_cells_fan_out_then_cancel_one_subscriber',
        'confinement::restricted_grants_survive_pipeline_return_and_delegation',
        'confinement::same_name_topics_and_sibling_grants_revoke_independently',
        'pressure::admission_boundaries',
        'pressure::bounded_fanout',
        'pressure::lifecycle::lifecycle',
        'production::fanout_and_overload',
        'production::grants_and_recursive_attenuation',
        'production::lifecycle_and_capacity_recovery',
        'datagram::tests::interfaces::revisions_cancellation_and_terminal_wakeups',
        'datagram::tests::interfaces::one_discovery_cell_tracks_replacements_through_pid0',
        'datagram::tests::interfaces::observed::observer_recovery_keeps_one_cell_and_joins_owners',
        'datagram::tests::interfaces::custom_pid0_filters_the_same_view',
        'datagram::tests::interfaces::listeners_and_connectivity_through_pid0',
        'datagram::tests::discovery_cell::production_cell_active_startup_retries_and_epoch_retirement',
        'datagram::tests::discovery_cell::production_cell_passive_advertisement_nominates_tcp_and_quic',
        'datagram::tests::discovery_cell::production_cell_listener_updates_and_withdrawal',
        'datagram::tests::discovery_cell::production_cell_recovers_after_publish_overload',
        'datagram::tests::discovery_cell::production_cells_source_independent_random_origins',
        'datagram::tests::discovery_cell::production_cell_rejects_broad_membrane_and_missing_extras',
        'datagram::tests::candidate_submission_distinguishes_tcp_and_quic_v1',
        'datagram::tests::independent_grants_and_source_metadata',
        'datagram::tests::bounded_fanout_and_independent_revocation',
        'datagram::tests::sink_grant_selects_the_generation_independently_of_reception',
        'datagram::tests::same_name_generation_reuse_and_epoch_retirement',
        'datagram::tests::address_eligibility_and_aggregate_limits',
        'datagram::tests::fanout_shares_recording_capacity',
        'datagram::tests::socket_task_cannot_extend_grants_after_owner_drop',
        'datagram::tests::multicast::loopback',
        '--ignored --exact datagram::tests::multicast::loopback',
        'topic_probe.wasm',
    ],
    'Test Runtime against isolated Kubo peers': [
        'launcher::content_tests::kubo_peer_cold_warm_and_unavailable',
        '--ignored --exact "$case_name"',
    ],
    'Test owner admission and native CLI grants through stock PID0': [
        'python3 tests/test_owner_policy.py',
        'cargo test --locked -p ww --bin ww auth_cmd::\n',
        'cargo test --locked -p ww --bin ww run_cmd::',
    ],
    'Test Composer whiteout admission and retention': [
        'cargo test --locked -p cell --lib whiteout',
        'cargo test --locked -p cell --test composer_kubo whiteout',
        'cargo test --locked -p ww --lib deployment::tests::',
        'WW_CWASM_DIR="${{ runner.temp }}/ww-cwasm-composer" \\',
        '  cargo test --locked -p ww --test image_check',
    ],
    'Test guest CID reads and cache retention with isolated Kubo': [
        'explicit_guest_reads_bound_cache_retention_across_host_restart',
        'verified_read::explicit_guest_reads_verify_chunked_files_and_retry',
        '--exact "$case_name"',
        'WW_TEST_REQUIRE_KUBO: "1"',
    ],
    'Test recipient revocation through real Wasm': [
        'recipient_revocation_rejects_spawn_prepared_before_revoke_through_real_wasm',
        '--exact "$case_name"',
        'make authority-probe',
    ],
    'Test outbound HTTP streaming through real Wasm': [
        'wasm_guest_reads_first_http_chunk_before_upstream_finishes',
        '--exact "$case_name"',
        'WW_USE_PREBUILT_AUTHORITY_PROBE: "1"',
    ],
    'Verify P3 shard inventory': [
        'known=(', 'expected=(', 'P3_STEPS', 'P3_SHARD', 'P3_FULL', 'serial)',
        'expected+=(p3_native p3_guest_rpc p3_runtime p3_interface p3_topic)',
        'expected+=(p3_recursive p3_kubo_setup p3_runtime_kubo p3_owner p3_composer p3_cid p3_recipient p3_outbound)',
        'unexpected step id',
    ],
}

def validate_p3_matrix(text):
    """Validate fast-p3 dynamic matrix, exact step inventory, serial/PR/release paths."""
    fast_jobs = jobs_of(text)
    body = fast_jobs['fast-p3']
    require('    name: WASI P3 component tests (${{ matrix.shard }})\n' in body,
            'fast-p3 must keep its job identity and expose the shard name')
    require(f'    strategy:\n      fail-fast: false\n      matrix:\n        shard: {P3_MATRIX_EXPR}\n' in body,
            'fast-p3 matrix must select parallel PR shards, serial pushes and serial dispatch, with invalid fallback')
    require(not re.search(r'^    if:', body, re.M), 'fast-p3 matrix job must not be conditionally skipped')
    require(not re.search(r'^\s+continue-on-error:', body, re.M),
            'P3 shard failures must not be masked with continue-on-error')
    require(p3_matrix_for('pull_request', 'refs/pull/1/merge') == ['fixtures', 'host', 'topic-confinement'],
            'pull_request matrix mapping changed')
    require(p3_matrix_for('push', 'refs/heads/master') == ['serial'],
            'master push matrix mapping changed')
    require(p3_matrix_for('push', 'refs/heads/staging') == ['serial'],
            'staging push matrix mapping changed')
    require(p3_matrix_for('push', 'refs/heads/glia/first-command') == ['serial'],
            'glia/first-command push matrix mapping changed')
    require(p3_matrix_for('workflow_dispatch', 'refs/heads/master') == ['serial'],
            'workflow_dispatch matrix mapping changed')
    require(p3_matrix_for('push', 'refs/heads/other') == ['invalid'] and
            p3_matrix_for('schedule', 'refs/heads/master') == ['invalid'],
            'unexpected event/ref must select invalid fail-closed shard')
    require(p3_cache_writers('pull_request', 'refs/pull/1/merge') == [],
            'PR shards must never save caches')
    require(p3_cache_writers('push', 'refs/heads/master') == ['serial'],
            'master push must have exactly the serial cache writer')
    require(p3_cache_writers('push', 'refs/heads/staging') == ['serial'],
            'staging push must have exactly the serial cache writer')
    require(p3_cache_writers('push', 'refs/heads/glia/first-command') == ['serial'],
            'glia/first-command push must have exactly the serial cache writer')
    require(p3_cache_writers('workflow_dispatch', 'refs/heads/master') == [],
            'workflow_dispatch must not save caches')

    specs = [
        ('Validate fast-p3 matrix and event', None, '${{ always() }}', None),
        ('actions/checkout', None, P3_EVENT_COND, None),
        ('setup-wasi-p3', None, P3_EVENT_COND, None),
        ('rust-cache', None, P3_EVENT_COND, None),
        ('Initialize optional native CID inputs', None, P3_EVENT_COND, 'p3_preflight'),
        ('Run native P3 fixture', {'fixtures', 'serial'}, f"{P3_EVENT_COND} && {p3_matrix_any('fixtures', 'serial')}", 'p3_native'),
        ('Run guest RPC session cancellation', {'fixtures', 'serial'}, f"{P3_EVENT_COND} && {p3_matrix_any('fixtures', 'serial')}", 'p3_guest_rpc'),
        ('Test Runtime wire contract and pipelined execution', {'host', 'serial'}, f"{P3_EVENT_COND} && {p3_matrix_any('host', 'serial')}", 'p3_runtime'),
        ('Test recursive attenuation through real Wasm', {'topic-confinement', 'serial'}, f"({P3_FULL_COND}) && {p3_matrix_any('topic-confinement', 'serial')}", 'p3_recursive'),
        ('Test interface generations, discovery and ordinary dialing', {'host', 'serial'}, f"{P3_EVENT_COND} && {p3_matrix_any('host', 'serial')}", 'p3_interface'),
        ('Test production and experimental Topic bindings and ordinary Cells', {'topic-confinement', 'serial'}, f"{P3_EVENT_COND} && {p3_matrix_any('topic-confinement', 'serial')}", 'p3_topic'),
        ('setup-kubo', {'host', 'topic-confinement', 'serial'}, f"({P3_FULL_COND}) && {p3_matrix_any('host', 'topic-confinement', 'serial')}", 'p3_kubo_setup'),
        ('Test Runtime against isolated Kubo peers', {'host', 'serial'}, f"({P3_FULL_COND}) && {p3_matrix_any('host', 'serial')}", 'p3_runtime_kubo'),
        ('Test owner admission and native CLI grants through stock PID0', {'host', 'serial'}, f"({P3_FULL_COND}) && {p3_matrix_any('host', 'serial')}", 'p3_owner'),
        ('Test Composer whiteout admission and retention', {'host', 'serial'}, f"({P3_FULL_COND}) && {p3_matrix_any('host', 'serial')}", 'p3_composer'),
        ('Test guest CID reads and cache retention with isolated Kubo', {'topic-confinement', 'serial'}, f"({P3_FULL_COND}) && {p3_matrix_any('topic-confinement', 'serial')}", 'p3_cid'),
        ('Test recipient revocation through real Wasm', {'topic-confinement', 'serial'}, f"({P3_FULL_COND}) && {p3_matrix_any('topic-confinement', 'serial')}", 'p3_recipient'),
        ('Test outbound HTTP streaming through real Wasm', {'topic-confinement', 'serial'}, f"({P3_FULL_COND}) && {p3_matrix_any('topic-confinement', 'serial')}", 'p3_outbound'),
        ('Verify P3 shard inventory', None, P3_EVENT_COND, None),
    ]
    steps = re.split(r'^    - ', body, flags=re.M)[1:]
    kinds = [p3_step_kind(step) for step in steps]
    expected_kinds = [spec[0] for spec in specs]
    require(kinds == expected_kinds,
            'fast-p3 step inventory changed or reordered: ' + repr(kinds))
    by_kind = dict(zip(kinds, steps))
    for kind, shards, condition, step_id in specs:
        step = by_kind[kind]
        ifs = re.findall(r'^      if: (.+)$', step, re.M)
        require(ifs == [condition], f'incorrect fast-p3 condition for {kind}: {ifs}')
        ids = re.findall(r'^      id: (\S+)$', step, re.M)
        require(ids == ([step_id] if step_id else []),
                f'incorrect fast-p3 step id for {kind}: {ids}')
        if shards is not None:
            require("matrix.shard ==" in condition, f'missing shard predicate for {kind}')
            for shard in P3_ALL_SHARDS:
                mentioned = f"matrix.shard == '{shard}'" in condition
                require(mentioned == (shard in shards),
                        f'{kind} shard membership mismatch for {shard}')
            require('serial' in shards,
                    f'step {kind} must run on the serial push producer')
    require('actions/upload-artifact' not in body and 'actions/download-artifact' not in body,
            'P3 shards must not introduce an artifact pipeline')
    require('      P3_TARGET_DIR: ${{ github.workspace }}/target/p3\n' in body and
            '      P3_SESSION_TARGET_DIR: ${{ github.workspace }}/target/p3\n' in body,
            'P3 guest outputs must stay under the shared workspace target cache')
    validation = by_kind['Validate fast-p3 matrix and event']
    require(validation.startswith('name: Validate fast-p3 matrix and event\n'), 'validation step renamed')
    require(step_env(validation, 'P3_SHARD') == '${{ matrix.shard }}', 'validation shard binding missing')
    require(step_env(validation, 'P3_EVENT') == '${{ github.event_name }}', 'validation event binding missing')
    require(step_env(validation, 'P3_REF') == '${{ github.ref }}', 'validation ref binding missing')
    cache_step = by_kind['rust-cache']
    require(cache_step.startswith('uses: Swatinem/rust-cache@d1527c8f67ef9af357290475d4af4b0fab8f12e0 '),
            'P3 Rust cache pin changed')
    with_lines = []
    for line in cache_step.split('      with:\n', 1)[1].splitlines():
        if line.startswith('        '):
            with_lines.append(line)
        elif not line.strip():
            continue
        else:
            break
    with_block = '\n'.join(with_lines)
    require(with_block == f'        key: fast-p3\n        save-if: {P3_CACHE_SAVE_IF}',
            'P3 cache must keep key fast-p3 and the single serial push writer policy')
    require('shared-key' not in cache_step and 'prefix-key' not in cache_step and
            'add-job-id-key' not in cache_step,
            'P3 cache must keep its existing job-id key')
    inventory = by_kind['Verify P3 shard inventory']
    require(step_env(inventory, 'P3_SHARD') == '${{ matrix.shard }}', 'inventory shard binding missing')
    require(step_env(inventory, 'P3_FULL') == '${{ ' + P3_FULL_COND + ' }}', 'inventory event binding missing')
    require(step_env(inventory, 'P3_STEPS') == '${{ toJSON(steps) }}', 'inventory steps binding missing')

    index = {kind: i for i, kind in enumerate(kinds)}
    require(index['Validate fast-p3 matrix and event'] == 0,
            'matrix/event validation must be the first fast-p3 step')
    confinement = [
        'Test recursive attenuation through real Wasm',
        'Test guest CID reads and cache retention with isolated Kubo',
        'Test recipient revocation through real Wasm',
        'Test outbound HTTP streaming through real Wasm',
    ]
    require(index[confinement[0]] < index[confinement[1]] < index[confinement[2]] < index[confinement[3]],
            'confinement chain order must stay recursive -> CID -> recipient -> outbound')
    require(index['setup-kubo'] < index[confinement[1]],
            'guest CID needs Kubo installed before execution')
    for kind in confinement:
        require('WW_USE_PREBUILT_AUTHORITY_PROBE: "1"' in by_kind[kind],
                'confinement step must consume the prebuilt authority probe: ' + kind)
        require('child_authority_confinement' in by_kind[kind],
                'confinement step must target child_authority_confinement: ' + kind)
    require('make authority-probe' in by_kind[confinement[0]] and
            'make authority-probe' in by_kind[confinement[2]],
            'authority probe must be built before confinement tests')
    require(step_env(by_kind[confinement[1]], 'WW_TEST_REQUIRE_KUBO') == '"1"',
            'guest CID shard must require isolated Kubo')
    runtime_kind = 'Test Runtime wire contract and pipelined execution'
    interface_kind = 'Test interface generations, discovery and ordinary dialing'
    owner_kind = 'Test owner admission and native CLI grants through stock PID0'
    composer_kind = 'Test Composer whiteout admission and retention'
    kubo_runtime_kind = 'Test Runtime against isolated Kubo peers'
    require(index[runtime_kind] < index[interface_kind],
            'host shard must build Runtime fixtures before interface reuse')
    require(index[runtime_kind] < index[kubo_runtime_kind] < index[owner_kind] < index[composer_kind],
            'host shard dependency ordering changed')
    require(index['setup-kubo'] < index[kubo_runtime_kind],
            'host shard must install Kubo before Kubo peers test')
    require(index['setup-kubo'] < index[owner_kind],
            'host shard must install Kubo before owner admission')
    require(index[owner_kind] < index[composer_kind],
            'host shard must build std/kernel/bin/main.wasm before Composer image_check')
    require('make -f Makefile -f tests/fixtures/topic/probe.mk topic-fanout' in by_kind['Test production and experimental Topic bindings and ordinary Cells'],
            'Topic shard must prepare its own topic probe in-lane')
    for kind, required_markers in P3_REQUIRED_MARKERS.items():
        for marker in required_markers:
            require(marker in by_kind[kind],
                    f'missing required P3 inventory in {kind}: {marker}')
    return by_kind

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
                   '          std/discovery -> target\n'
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
        'all Rust caches must keep restore-only PR policy')
require(fast.count('save-if:') == len(expected_rust_caches),
        'each Fast Rust cache must have one save-if policy')
require('save-if:' not in text, 'release workflow Rust cache behavior must remain unchanged')
def save_enabled(event_name):
    match = re.fullmatch(r"\$\{\{\s*github\.event_name != '([^']+)'\s*\}\}", cache_policy)
    require(match is not None, 'save-if must compare github.event_name')
    return event_name != match.group(1)
require(p3_cache_writers('pull_request', 'refs/pull/1/merge') == [],
        'PR shards must keep restore-only cache policy')
require(p3_cache_writers('push', 'refs/heads/master') == ['serial'],
        'master push must be served by the single serial cache writer')
require(p3_cache_writers('push', 'refs/heads/staging') == ['serial'],
        'staging push must be served by the single serial cache writer')
require(p3_cache_writers('push', 'refs/heads/glia/first-command') == ['serial'],
        'glia/first-command push must be served by the single serial cache writer')
require(p3_cache_writers('workflow_dispatch', 'refs/heads/master') == [],
        'release dispatch must not save P3 caches')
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
# Both jobs enforce locked resolution on their own runners. Dispatch
# retains its existing P3 producer targets and skips the fast steps.
non_dispatch = "github.event_name != 'workflow_dispatch'"
def runner_steps(job):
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
        conditions = [non_dispatch]
        if job == 'fast-p3' and step.startswith('uses: ./.github/actions/setup-kubo'):
            conditions = [f"({P3_FULL_COND}) && {p3_matrix_any('host', 'topic-confinement', 'serial')}"]
        require(re.findall(r'^      if: (.+)$', step, re.M) == conditions,
                f'incorrect {job} step condition')

    return steps

# The required gate still needs the full sweep, even when the builds pass.
def runs_sweep(body):
    steps = re.split(r'^    - ', body, flags=re.M)[1:]
    return (len(steps) == 2 and steps[0].startswith('uses: actions/checkout@')
            and steps[1].splitlines()[0] == 'uses: ./.github/actions/check-lockfiles'
            and all(re.findall(r'^      if: (.+)$', step, re.M) == [non_dispatch] for step in steps)
            and 'continue-on-error:' not in body)

sweep = fast_jobs['lockfiles']
require(runs_sweep(sweep), 'required lockfile sweep must run on every push and PR')
require(not runs_sweep(sweep.replace('check-lockfiles', 'noop')), 'accepted missing sweep')

# These recipes put the Cargo options on the first command line. A flag
# after -- belongs to libtest and cannot enforce dependency resolution.
def locked_tests(source):
    commands = re.findall(r'\bcargo test\b[^\n]*', source, re.M)
    return bool(commands) and all('--locked' in cmd.split(' -- ', 1)[0].split() for cmd in commands)

root = Path(sys.argv[4]).parent
test_sources = {'fast-p3': fast_jobs['fast-p3']}
for path in ('scripts/check_native_p3_fixture.sh', 'scripts/check_guest_session_cancel.sh',
             'tests/fixtures/topic/probe.mk'):
    test_sources[path] = (root / path).read_text()
for name, source in test_sources.items():
    require(locked_tests(source), f'unlocked Cargo test in {name}')
    require(not locked_tests(source.replace('--locked', '', 1)), f'accepted unlocked test in {name}')
require(not locked_tests('cargo test -- --locked'), 'accepted libtest flag as a Cargo option')

# The guest builder and owner tests assemble argument arrays. The native
# fixture shim also checks the guest builder's effective Cargo arguments.
for path, prefix, invocation in (
    ('scripts/build_wasip3_component.sh', 'cargo_args=(\n  "+$NIGHTLY"\n  build\n  --locked\n',
     'cargo "${cargo_args[@]}"'),
    ('tests/test_owner_policy.py', "cargo = ['cargo', 'test', '--locked']",
     "[*cargo, '-p', 'ww', *target, '--',"),
):
    source = (root / path).read_text()
    def locked_wrapper(body):
        return prefix in body and invocation in body
    require(locked_wrapper(source), f'check locked Cargo arguments in {path}')
    require(not locked_wrapper(source.replace('--locked', '')), f'accepted unlocked wrapper in {path}')

glia = runner_steps('fast-glia')
require(len(glia) == 6 and glia[-1].startswith('name: ') and 'shell: bash' in glia[-1],
        'Glia must run after its prerequisites in one Bash step')
require(re.findall(r'^      if: (.+)$', glia[-1], re.M) == [non_dispatch], 'incorrect Glia test condition')
require(glia[2].startswith('uses: Swatinem/rust-cache@') and glia[3].strip() ==
        f"name: Initialize optional native CID inputs\n      if: {non_dispatch}\n"
        "      run: bash scripts/ensure_p3_cid_inputs.sh",
        'initialize native Glia CID inputs after restore and before compilation')
require('make -j2 test-glia-ci' in glia[-1] and fast.count('test-glia-') == 1,
        'run the Glia build graph exactly once with two workers')
require('test-glia-' not in jobs['build-wasm'], 'manual producer coverage changed')
p3 = runner_steps('fast-p3')
review = f"({P3_FULL_COND}) && {p3_matrix_any('topic-confinement', 'serial')}"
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
glia_profile = r"""GLIA_TEST_PROFILE := --config 'profile.test.package."sha2:0.10".opt-level=3' \
                     --config 'profile.test.package.blake3.opt-level=3' \
                     --config 'profile.test.package.cranelift-codegen.opt-level=1'"""
require(glia_profile + '\n' in makefile and makefile.count('GLIA_TEST_PROFILE') == 5,
        'scope the shared compiler and hash optimizations to Glia precompilation, tests and production rehearsal')

# Both parallel branches must join before the next phase. Only the guest
# submake writes the shared P3 target while the stage tests run.
def glia_build_graph(source):
    return all(source.count('\n' + rule + '\n') == 1 for rule in (
        'glia-test-binaries:\n\tcargo test --locked $(GLIA_TEST_PROFILE) -p ww '
        '--test glia_stage --test cli_image_update --no-run',
        'glia-ci-stage glia-ci-fhs: glia-stage-fixtures glia-test-binaries',
        'glia-ci-fhs:\n\t@$(MAKE) -j1 glia-fhs-fixtures >&2',
        'glia-fhs-fixtures: $(filter-out glia-fhs-tools,$(FHS_COMPONENTS))',
        'test-glia-ci: glia-ci-stage glia-ci-fhs',
        'test-glia-installation test-glia-ci:',
    ))

require(glia_build_graph(makefile), 'Glia must join both builds, then stage and serial FHS preparation')
for old, new in ((' --no-run', ''), ('glia-stage-fixtures glia-test-binaries', 'glia-test-binaries'),
                 ('-j1 glia-fhs-fixtures', '-j2 glia-fhs-fixtures'),
                 ('$(filter-out glia-fhs-tools,$(FHS_COMPONENTS))', '$(FHS_COMPONENTS)'),
                 ('test-glia-ci: glia-ci-stage glia-ci-fhs', 'test-glia-ci: glia-ci-fhs'),
                 ('test-glia-ci: glia-ci-stage glia-ci-fhs', 'test-glia-ci: glia-ci-stage')):
    require(not glia_build_graph(makefile.replace(old, new)), 'accepted broken Glia graph: ' + new)

# Both goals share the full unfiltered suite, including ignored tests.
def full_stage_suite(source):
    rules = re.findall(r'^test-glia-stage\b.*(?:\n\t.*)*', source, re.M)
    return rules == ['test-glia-stage: glia-stage-fixtures',
                     'test-glia-stage glia-ci-stage:\n'
                     '\tcargo test --locked $(GLIA_TEST_PROFILE) -p ww --test glia_stage -- --include-ignored']

require(full_stage_suite(makefile), 'test-glia-stage must run the full unfiltered glia_stage suite')
for flags in ('--ignored', '--include-ignored --exact real_cell_stage',
              '--include-ignored --skip core_commands::emission'):
    filtered = makefile.replace('--test glia_stage -- --include-ignored', '--test glia_stage -- ' + flags)
    require(not full_stage_suite(filtered), 'accepted filtered glia_stage recipe: ' + flags)

installation = makefile.split('\ntest-glia-installation: ', 1)[1].split('\n\n', 1)[0]
for required in ('$(FHS_COMPONENTS) glia-stage-fixtures', 'WW_TEST_REQUIRE_KUBO=1 cargo test --locked $(GLIA_TEST_PROFILE)',
                 '--test cli_image_update', '--ignored --exact ' + signed, '--test-threads=1'):
    require(required in installation, 'signed installation target requires ' + required)

# Exercise the real workflow shell with deterministic Make output. A failed
# pipeline must fail even when both result lines were already printed.
script = run_block(glia[-1])
require('set -euo pipefail' in script, 'Glia must propagate pipeline failures')
stub = """make() {
    [[ "$*" == "-j2 test-glia-ci" ]] || return 2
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
    for package in ('kernel', 'status', 'discovery')
], 'stdlib invalidation must only clean system in all standalone targets')
require(test_step.startswith('name: Run standalone standard-library tests\n'), 'stdlib tests must follow invalidation')

# The dispatch caller executes both suites in the required WASM producer.
# Direct PRs run three dependency-cluster shards; base pushes run one serial
# producer; release dispatch is a validated no-op. Test waits for the aggregate.
p3_commands = ['make test-p3-fixture', 'make test-guest-session-cancel']
p3_steps = re.split(r'^    - ', fast_jobs['fast-p3'], flags=re.M)[1:]
p3_by_kind = validate_p3_matrix(fast)

# Matrix shape, shard/serial inventory, cache-writer and release-path controls.
p3_mutations = [
    ('missing-shard', fast.replace(
        '["fixtures","host","topic-confinement"]', '["fixtures","host"]', 1)),
    ('shard-omission', fast.replace(
        "      id: p3_native\n      if: github.event_name != 'workflow_dispatch' && (matrix.shard == 'fixtures' || matrix.shard == 'serial')\n",
        "      id: p3_native\n      if: github.event_name != 'workflow_dispatch' && matrix.shard == 'fixtures'\n", 1)),
    ('serial-omission', fast.replace(
        "      id: p3_owner\n      if: (github.event_name == 'pull_request' || (github.event_name == 'push' && github.ref == 'refs/heads/master')) && (matrix.shard == 'host' || matrix.shard == 'serial')\n",
        "      id: p3_owner\n      if: (github.event_name == 'pull_request' || (github.event_name == 'push' && github.ref == 'refs/heads/master')) && matrix.shard == 'host'\n", 1)),
    ('serial-inventory-omission', fast.replace(
        'expected+=(p3_recursive p3_kubo_setup p3_runtime_kubo p3_owner p3_composer p3_cid p3_recipient p3_outbound)',
        'expected+=(p3_recursive p3_kubo_setup p3_runtime_kubo p3_composer p3_cid p3_recipient p3_outbound)', 1)),
    ('failed-shard-masked', fast.replace(
        '    - name: Run native P3 fixture\n',
        '    - name: Run native P3 fixture\n      continue-on-error: true\n', 1)),
    ('cancelled-shard-fail-fast', fast.replace(
        '      fail-fast: false', '      fail-fast: true', 1)),
    ('incomplete-inventory-marker', fast.replace(
        'ordinary_cells_fan_out_then_cancel_one_subscriber',
        'removed_case_name', 1)),
    ('current-datagram-listener-inventory-omission', fast.replace(
        'datagram::tests::interfaces::listeners_and_connectivity_through_pid0',
        'datagram::tests::interfaces::removed_listener_case', 1)),
    ('current-datagram-candidate-inventory-omission', fast.replace(
        'datagram::tests::candidate_submission_distinguishes_tcp_and_quic_v1',
        'datagram::tests::removed_candidate_case', 1)),
    ('missing-inventory-step', fast.replace(
        '    - name: Verify P3 shard inventory\n',
        '    - name: Renamed P3 inventory\n', 1)),
    ('wrong-shard', fast.replace(
        "      id: p3_recipient\n      if: (github.event_name == 'pull_request' || (github.event_name == 'push' && github.ref == 'refs/heads/master')) && (matrix.shard == 'topic-confinement' || matrix.shard == 'serial')\n",
        "      id: p3_recipient\n      if: (github.event_name == 'pull_request' || (github.event_name == 'push' && github.ref == 'refs/heads/master')) && (matrix.shard == 'host' || matrix.shard == 'serial')\n", 1)),
    ('incorrect-cache-writer-pr-save', fast.replace(
        "      with:\n        key: fast-p3\n        save-if: ${{ github.event_name != 'pull_request' }}\n",
        "      with:\n        key: fast-p3\n        save-if: ${{ true }}\n", 1)),
    ('incorrect-cache-writer-host-only', fast.replace(
        "      with:\n        key: fast-p3\n        save-if: ${{ github.event_name != 'pull_request' }}\n",
        "      with:\n        key: fast-p3\n        save-if: ${{ github.event_name != 'pull_request' && matrix.shard == 'host' }}\n", 1)),
    ('incorrect-cache-writer-key', fast.replace(
        "      with:\n        key: fast-p3\n", "      with:\n        key: fast-p3-alternate\n", 1)),
    ('release-path-cache-dispatch', fast.replace(
        "    - uses: Swatinem/rust-cache@d1527c8f67ef9af357290475d4af4b0fab8f12e0 # v2\n      if: github.event_name != 'workflow_dispatch'\n      with:\n        key: fast-p3\n",
        "    - uses: Swatinem/rust-cache@d1527c8f67ef9af357290475d4af4b0fab8f12e0 # v2\n      if: true\n      with:\n        key: fast-p3\n", 1)),
    ('release-path-fixture-dispatch', fast.replace(
        "      id: p3_native\n      if: github.event_name != 'workflow_dispatch' && (matrix.shard == 'fixtures' || matrix.shard == 'serial')\n",
        "      id: p3_native\n      if: (matrix.shard == 'fixtures' || matrix.shard == 'serial')\n", 1)),
    ('release-path-dispatch-matrix', fast.replace(
        P3_MATRIX_EXPR,
        P3_MATRIX_EXPR.replace(" || github.event_name == 'workflow_dispatch'", '', 1), 1)),
    ('artifact-pipeline', fast.replace(
        '    - name: Verify P3 shard inventory\n',
        '    - uses: actions/upload-artifact@cf430e030ddbb5b0abf93d22962f4752f3646cd9\n    - name: Verify P3 shard inventory\n', 1)),
    ('cache-target-outside-workspace', fast.replace(
        '      P3_TARGET_DIR: ${{ github.workspace }}/target/p3',
        '      P3_TARGET_DIR: /tmp/p3', 1)),
]
for label, mutated in p3_mutations:
    require(mutated != fast, 'P3 mutation target missing: ' + label)
    try:
        validate_p3_matrix(mutated)
    except AssertionError:
        continue
    raise AssertionError('fast-p3 guard accepted mutation: ' + label)
print('PASS: fast-p3 dynamic matrix contract and %d structural negative controls' % len(p3_mutations))

# Runtime matrix/event validation guard.
validation_script = run_block(p3_by_kind['Validate fast-p3 matrix and event'])
def validation_ok(shard, event_name, ref):
    return run_script(validation_script, P3_SHARD=shard, P3_EVENT=event_name, P3_REF=ref)

validation_cases = 0
for shard in P3_PARALLEL_SHARDS:
    require(validation_ok(shard, 'pull_request', 'refs/pull/1317/merge'),
            'validation rejected PR shard ' + shard)
    validation_cases += 1
for event_name, ref in [
    ('push', 'refs/heads/master'), ('push', 'refs/heads/staging'),
    ('push', 'refs/heads/glia/first-command'),
    ('workflow_dispatch', 'refs/heads/master'),
    ('workflow_dispatch', 'refs/heads/release-qualification'),
]:
    require(validation_ok('serial', event_name, ref),
            f'validation rejected serial producer for {event_name}/{ref}')
    validation_cases += 1
invalid_validation = [
    ('serial', 'pull_request', 'refs/pull/1317/merge'),
    ('fixtures', 'push', 'refs/heads/master'),
    ('host', 'push', 'refs/heads/staging'),
    ('topic-confinement', 'workflow_dispatch', 'refs/heads/master'),
    ('serial', 'push', 'refs/heads/feature'),
    ('fixtures', 'schedule', 'refs/heads/master'),
    ('serial', 'schedule', 'refs/heads/master'),
    ('invalid', 'pull_request', 'refs/pull/1317/merge'),
    ('unknown', 'push', 'refs/heads/master'),
    ('', 'pull_request', 'refs/pull/1317/merge'),
]
for shard, event_name, ref in invalid_validation:
    require(not validation_ok(shard, event_name, ref),
            f'validation accepted invalid matrix/event combination {shard}/{event_name}/{ref}')
    validation_cases += 1
print('PASS: fast-p3 matrix/event validation and %d runtime negative-control cases' % validation_cases)

# Runtime shard-inventory guard: execute the actual step with synthetic step
# outcomes for valid, failed, cancelled, skipped, missing and unassigned steps.
inventory_script = run_block(p3_by_kind['Verify P3 shard inventory'])
def inventory_ok(shard, full, outcomes):
    return run_script(
        inventory_script, P3_SHARD=shard,
        P3_FULL='true' if full else 'false',
        P3_STEPS=json.dumps({key: {'outcome': value} for key, value in outcomes.items()}))

inventory_cases = 0
for shard in P3_ALL_SHARDS:
    for full in (True, False):
        expected = p3_inventory_step_outcomes(shard, full)
        outcomes = {key: ('success' if key in expected else 'skipped') for key in P3_TEST_IDS}
        require(inventory_ok(shard, full, outcomes),
                f'inventory guard rejected valid shard {shard} full={full}')
        require(not inventory_ok(shard, full, {}),
                f'inventory guard accepted an empty step map for {shard} full={full}')
        inventory_cases += 2
        target = next(iter(sorted(expected - {'p3_preflight'})))
        other = next((key for key in sorted(P3_TEST_IDS) if key not in expected), 'p3_unexpected')
        for bad_status in ('failure', 'cancelled', 'skipped'):
            mutated = dict(outcomes)
            mutated[target] = bad_status
            require(not inventory_ok(shard, full, mutated),
                    f'inventory guard accepted {bad_status} for {shard}/{full}/{target}')
            inventory_cases += 1
        missing = {key: value for key, value in outcomes.items() if key != target}
        require(not inventory_ok(shard, full, missing),
                f'inventory guard accepted missing step {target} for {shard}/{full}')
        mutated = dict(outcomes)
        mutated[other] = 'success'
        require(not inventory_ok(shard, full, mutated),
                f'inventory guard accepted unassigned/unknown step {other} on {shard}/{full}')
        inventory_cases += 2
require(not inventory_ok('missing-shard', True, {}),
        'inventory guard accepted a missing/unknown shard')
inventory_cases += 1
print('PASS: P3 shard/serial inventory guard and %d runtime negative-control cases' % inventory_cases)

p3_cache = next(i for i, step in enumerate(p3_steps) if step.startswith('uses: Swatinem/rust-cache@'))
p3_preflight = [i for i, step in enumerate(p3_steps) if 'bash scripts/ensure_p3_cid_inputs.sh' in step]
require(len(p3_preflight) == 1, 'fast P3 must initialize optional native CID inputs once')
p3_init = p3_steps[p3_preflight[0]]
require(p3_init.startswith('name: Initialize optional native CID inputs\n'),
        'fast P3 preflight step must remain named for ordering checks')
require(re.findall(r'^      if: (.+)$', p3_init, re.M) == [P3_EVENT_COND],
        'fast P3 preflight must remain ungated by shard and match native P3 step conditions')
require('P3_TARGET_DIR' not in p3_init and 'target/p3' not in p3_init,
        'fast P3 preflight must target native Cargo output, not Wasm components')
require('continue-on-error:' not in p3_init, 'fast P3 preflight failures must fail the job')
p3_fixture = next(i for i, step in enumerate(p3_steps) if '      run: make test-p3-fixture\n' in step)
require(p3_cache < p3_preflight[0] < p3_fixture,
        'fast P3 preflight must run after cache restoration and before the first native build in every shard')
require(fast.count('ensure_p3_cid_inputs.sh') == 2 and 'ensure_p3_cid_inputs.sh' not in text,
        'optional CID preflight must remain exclusive to Fast P3 and Glia')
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
topic_step = p3_by_kind['Test production and experimental Topic bindings and ordinary Cells']
require(step_env(topic_step, 'CARGO_TARGET_DIR') == '${{ github.workspace }}/target',
        'Topic step must retain native Cargo target configuration')
require(step_env(topic_step, 'WW_CWASM_DIR') == '${{ runner.temp }}/ww-cwasm-topic',
        'Topic step must use its isolated runner-temporary Wasmtime cache')
composer_step = p3_by_kind['Test Composer whiteout admission and retention']
require(step_env(composer_step, 'WW_TEST_REQUIRE_KUBO') == '"1"',
        'Composer step must retain required Kubo isolation')
require(run_block(composer_step).splitlines() == [
    'cargo test --locked -p cell --lib whiteout',
    'cargo test --locked -p cell --test composer_kubo whiteout',
    'cargo test --locked -p ww --lib deployment::tests::',
    'WW_CWASM_DIR="${{ runner.temp }}/ww-cwasm-composer" \\',
    '  cargo test --locked -p ww --test image_check',
], 'Composer Wasmtime cache must apply only to the image_check command')
p3_fixture_condition = f"{P3_EVENT_COND} && {p3_matrix_any('fixtures', 'serial')}"
for body, expected_conditions in [(fast_jobs['fast-p3'], [p3_fixture_condition]),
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
fixtures = ['std/kernel/bin/main.wasm', 'std/status/bin/status.wasm', 'std/discovery/bin/discovery.wasm',
            'target/fhs-inventory.json', 'target/fhs/boot/kernel.wasm', 'target/fhs/boot/auth.wasm', 'target/fhs/boot/discovery.wasm', 'target/fhs/bin/status.wasm', 'target/fhs/bin/welcome.wasm', 'target/owner-policy.wasm']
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
# fast-p3 is a matrix job; GitHub exposes one aggregate needs entry. Verify the
# required gate rejects failed, cancelled and skipped shard aggregates rather
# than relying on the job name alone.
for aggregate in ('failure', 'cancelled', 'skipped', ''):
    results = {**all_pass, 'fast-p3': {'result': aggregate}}
    require(not run_script(run_block(fast_gate), RESULTS=json.dumps(results)),
            f'fast Test admitted fast-p3 matrix aggregate={aggregate!r}')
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
