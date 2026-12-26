#!/usr/bin/env python3
"""Decide whether a change set carries a changelog entry.

A change set satisfies the repository changelog obligation when it either

- updates ``CHANGELOG.md`` (direct edits remain valid during migration), or
- newly adds at least one valid ``changelog.d/<slug>.md`` fragment.

Only NEWLY ADDED fragment files satisfy the obligation. Editing, deleting, or
renaming a pre-existing fragment never satisfies it on its own, so an
unrelated code change cannot neutralize the check by touching an old
fragment. The relevant change set is ``BASE...HEAD`` (default
``origin/master...HEAD``). For stacked PRs, fragments contributed by
unmerged ancestor branches count while they are part of the stack, and
attribution re-derives automatically once an ancestor merges to master (its
fragment then lives in the base and no longer appears as added in a child's
diff, so the child needs its own entry). The check fails closed when the
change set cannot be established — missing base ref, no common ancestor,
unreadable diff, or an added fragment that cannot be read from the head
ref.

Newly added fragments are validated even when ``CHANGELOG.md`` is also
updated: empty, malformed, or ambiguous contributions are rejected rather
than passing silently. Fragment syntax is validated with the renderer's
contract (``scripts/render_changelog.py``): exactly one top-level ``- ``
bullet with optional indented continuations.

Docs-only change sets (top-level ``*.md``, ``doc/**``, ``docs/**``,
``.github/**``, ``.agents/**``) remain exempt. Exit status: 0 when
satisfied or exempt, 1 when not satisfied or not established.
"""
from __future__ import annotations

import argparse
import re
import subprocess
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import render_changelog  # noqa: E402  (shared fragment contract)

DOCS_PATTERN = re.compile(r'^([^/]+\.md|doc/.*|docs/.*|\.github/.*|\.agents/.*)$')
FRAGMENT_PATTERN = re.compile(r'^changelog.d/[^/]+\.md$')


def die(message: str) -> None:
    print(f'check_changelog_entry: error: {message}', file=sys.stderr)
    raise SystemExit(1)


def git(*args: str) -> subprocess.CompletedProcess:
    return subprocess.run(['git', *args], capture_output=True, text=True)


def diff_entries(base: str, head: str):
    """(status, path) entries for BASE...HEAD; fail closed when unestablishable."""
    merge_base = git('merge-base', base, head)
    if merge_base.returncode != 0:
        detail = merge_base.stderr.strip() or f'no common ancestor between {base} and {head}'
        die(f'cannot establish the change set: {detail}')
    # core.quotePath=false keeps non-ASCII paths unquoted so fragment and
    # docs patterns match them; rename detection is pinned explicitly so the
    # result does not depend on the caller's diff.renames configuration.
    result = git('-c', 'core.quotePath=false', 'diff', '--name-status',
                 '--find-renames', f'{base}...{head}')
    if result.returncode != 0:
        die(f'cannot establish the change set: {result.stderr.strip()}')
    entries = []
    for line in result.stdout.splitlines():
        fields = line.split('\t')
        if not fields:
            continue
        status = fields[0]
        if status[:1] in ('R', 'C') and len(fields) >= 3:
            entries.append((status[:1], fields[-1]))  # destination path
        elif len(fields) >= 2:
            entries.append((status[:1], fields[1]))
    return entries


def committed_fragment_valid(commit_path: str, head: str):
    """Validate the head-committed content of an added fragment."""
    result = subprocess.run(['git', 'show', f'{head}:{commit_path}'], capture_output=True)
    if result.returncode != 0:
        return False, f'cannot read committed fragment {commit_path} at {head}'
    try:
        text = result.stdout.decode('utf-8')
    except UnicodeDecodeError:
        return False, f'{commit_path} is not valid UTF-8'
    try:
        render_changelog.validate_fragment(Path(commit_path), text)
    except SystemExit:
        return False, (f'{commit_path} is not a valid fragment: expected one '
                       'top-level "- " bullet with optional indented '
                       'continuations (see doc/changelog.md)')
    return True, ''


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(
        description='Check that a change set carries a changelog entry: a '
                    'CHANGELOG.md update or a newly added valid changelog.d '
                    'fragment.')
    parser.add_argument('--base', default='origin/master',
                        help='base ref for the three-dot diff (default: origin/master)')
    parser.add_argument('--head', default='HEAD', help='head ref (default: HEAD)')
    args = parser.parse_args(argv)

    entries = diff_entries(args.base, args.head)
    if not entries:
        print('No changes detected -- nothing to check.')
        return 0

    # Validate newly added fragments first: a malformed contribution is
    # rejected even when CHANGELOG.md is also updated.
    added_fragments = [path for status, path in entries
                       if status == 'A' and FRAGMENT_PATTERN.match(path)]
    if added_fragments:
        invalid = []
        for path in added_fragments:
            ok, reason = committed_fragment_valid(path, args.head)
            if not ok:
                invalid.append(reason)
        if invalid:
            die('invalid newly added fragment(s): ' + '; '.join(invalid))

    paths = [path for _, path in entries]
    if 'CHANGELOG.md' in paths:
        print('CHANGELOG.md was updated.')
        return 0

    code_files = [path for path in paths if not DOCS_PATTERN.match(path)]
    if not code_files:
        print('Docs-only PR -- no CHANGELOG entry required.')
        return 0

    if added_fragments:
        print(f'New changelog fragment(s): {", ".join(added_fragments)}.')
        return 0

    print('::error::CHANGELOG entry required: CHANGELOG.md was not modified '
          'and no changelog.d fragment was newly added.')
    touched = [path for _, path in entries if FRAGMENT_PATTERN.match(path)]
    if touched:
        print('Editing, deleting, or renaming an existing fragment does not '
              'satisfy the obligation; add a NEW changelog.d/<slug>.md '
              'fragment or update CHANGELOG.md directly.')
    print('Non-docs files changed:')
    print('\n'.join(code_files))
    return 1


if __name__ == '__main__':
    raise SystemExit(main())