#!/usr/bin/env python3
"""Deterministically render changelog fragments into CHANGELOG.md.

Fragment contract (approved design for #1311):

- Fragments live in ``changelog.d/<descriptive-slug>.md``, preferably
  prefixed with an existing issue number (for example
  ``1252-parallel-lockfiles.md``); distinct suffixes distinguish multiple
  contributions to one issue. Naming is a convention; every ``*.md`` file in
  ``changelog.d/`` is a fragment.
- A fragment is a bullet block: every non-blank line starts with ``- ``
  (a Keep a Changelog bullet) or with whitespace (a bullet continuation).
  Contributor references and provenance inside a fragment pass through
  byte-for-byte; the renderer never reformats entry content.
- Rendering requires exactly one ``## [Unreleased]`` heading. Ambiguous or
  missing headings are a hard error; the renderer never guesses.
- The renderer never deletes fragments. Removing rendered fragments is a
  separate explicit curation step, so rollback preserves every outstanding
  fragment.
- Identical fragment content in two files is a hard error listing all
  contributing files; nothing is silently dropped. Entries already present
  in Unreleased are skipped so repeated runs are idempotent. Different
  entries are all preserved; conflicting wording is resolved by curation,
  not by the renderer.

Modes (all non-destructive except --apply):

- default: preview; print the rendered CHANGELOG.md to stdout.
- ``--output PATH``: preview; write the rendered file to PATH.
- ``--apply``: write the rendered file in place.

Rendered fragments are inserted at the top of the Unreleased section, above
any category sub-headings, in fragment-name order (deterministic,
independent of filesystem order). Curation repositions entries when
finalizing a release.

Exit status: 0 on success (including the empty-input no-op), 1 on any
validation error.
"""
from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

UNRELEASED_RE = re.compile(r'^## \[Unreleased\](\s|$)')
NEXT_SECTION_RE = re.compile(r'^## ')


def die(message: str) -> None:
    print(f'render_changelog: error: {message}', file=sys.stderr)
    raise SystemExit(1)


def read_text(path: Path, what: str) -> str:
    try:
        return path.read_text(encoding='utf-8')
    except OSError as exc:
        die(f'cannot read {what} {path}: {exc}')


def normalize_block(text: str) -> str:
    lines = [line.rstrip() for line in text.splitlines()]
    while lines and not lines[0].strip():
        lines.pop(0)
    while lines and not lines[-1].strip():
        lines.pop()
    return '\n'.join(lines)


def validate_fragment(path: Path, text: str) -> str:
    body = normalize_block(text)
    if not body:
        die(f'invalid fragment {path.name}: empty or whitespace-only')
    for line in body.splitlines():
        if not line.startswith('- ') and not line[:1].isspace():
            die(f'invalid fragment {path.name}: line does not start a bullet '
                f'or a continuation: {line[:60]!r}')
    return body


def unreleased_bounds(lines):
    headings = [i for i, line in enumerate(lines) if UNRELEASED_RE.match(line)]
    if not headings:
        die('CHANGELOG.md has no "## [Unreleased]" heading; there is no '
            'unambiguous render target')
    if len(headings) > 1:
        where = ', '.join(str(i + 1) for i in headings)
        die(f'ambiguous CHANGELOG.md: {len(headings)} "## [Unreleased]" '
            f'headings (lines {where}); exactly one is required. Resolve the '
            'historical duplication first (see #999).')
    start = headings[0]
    end = len(lines)
    for i in range(start + 1, len(lines)):
        if NEXT_SECTION_RE.match(lines[i]):
            end = i
            break
    return start, end


def existing_blocks(lines, start, end):
    """Normalized bullet blocks already present in the Unreleased section."""
    blocks = []
    current = None
    for line in lines[start + 1:end]:
        if line.startswith('- '):
            if current is not None:
                blocks.append('\n'.join(current))
            current = [line]
        elif current is not None and line.strip() and line[:1].isspace():
            current.append(line)
        else:
            if current is not None:
                blocks.append('\n'.join(current))
                current = None
    if current is not None:
        blocks.append('\n'.join(current))
    return {normalize_block(block) for block in blocks}


def render(changelog_text, fragments):
    """Return (rendered_text, added_count, skipped_count)."""
    lines = changelog_text.splitlines()
    start, end = unreleased_bounds(lines)
    existing = existing_blocks(lines, start, end)

    added = []
    owners = {}
    skipped = 0
    for name, body in fragments:
        normalized = normalize_block(body)
        if normalized in owners:
            die(f'duplicate fragment content: {name} duplicates '
                f'{owners[normalized]}; resolve the duplication before '
                'rendering so no entry is silently dropped')
        owners[normalized] = name
        if normalized in existing:
            skipped += 1
            continue
        added.append(normalized)

    if not added:
        return changelog_text, 0, skipped

    remainder = lines[start + 1:]
    while remainder and not remainder[0].strip():
        remainder.pop(0)
    inserted = []
    for block in added:
        inserted.extend(block.splitlines())
        inserted.append('')
    result_lines = lines[:start + 1] + [''] + inserted + remainder
    rendered = '\n'.join(result_lines)
    if changelog_text.endswith('\n'):
        rendered += '\n'
    return rendered, len(added), skipped


def main(argv=None):
    repo_root = Path(__file__).resolve().parent.parent
    parser = argparse.ArgumentParser(
        description='Deterministically render changelog.d fragments into '
                    'CHANGELOG.md (preview by default).')
    parser.add_argument('--changelog', type=Path, default=repo_root / 'CHANGELOG.md',
                        help='CHANGELOG.md path (default: repository root)')
    parser.add_argument('--fragments', type=Path, default=repo_root / 'changelog.d',
                        help='fragment directory (default: repository changelog.d/)')
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument('--apply', action='store_true',
                      help='write the rendered file in place (fragments are '
                           'never deleted by this tool)')
    mode.add_argument('--output', type=Path,
                      help='write the rendered file to PATH (preview; source '
                           'untouched)')
    args = parser.parse_args(argv)

    changelog_text = read_text(args.changelog, 'changelog')
    fragments = []
    if args.fragments.is_dir():
        for path in sorted(p for p in args.fragments.iterdir()
                           if p.is_file() and p.suffix == '.md'):
            fragments.append((path.name,
                              validate_fragment(path, read_text(path, 'fragment'))))

    rendered, added, skipped = render(changelog_text, fragments)

    if args.apply:
        args.changelog.write_text(rendered, encoding='utf-8')
        print(f'render_changelog: applied to {args.changelog}: {added} added, '
              f'{skipped} already present, {len(fragments)} fragment(s)',
              file=sys.stderr)
    elif args.output is not None:
        args.output.write_text(rendered, encoding='utf-8')
        print(f'render_changelog: preview written to {args.output}: {added} '
              f'would be added, {skipped} already present, '
              f'{len(fragments)} fragment(s)', file=sys.stderr)
    else:
        sys.stdout.write(rendered)
        print(f'render_changelog: preview: {added} would be added, {skipped} '
              f'already present, {len(fragments)} fragment(s)', file=sys.stderr)
    return 0


if __name__ == '__main__':
    raise SystemExit(main())