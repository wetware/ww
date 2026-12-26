#!/usr/bin/env python3
"""Deterministically render changelog fragments into CHANGELOG.md.

Fragment contract (approved design for #1311):

- Fragments live in ``changelog.d/<descriptive-slug>.md``, preferably
  prefixed with an existing issue number (for example
  ``1252-parallel-lockfiles.md``); distinct suffixes distinguish multiple
  contributions to one issue. Naming is a convention; every ``*.md`` file in
  ``changelog.d/`` is a fragment.
- A fragment is exactly ONE top-level bullet (a line starting with ``- `` at
  column zero) with optional indented continuation lines. Multiple
  top-level bullets, continuation-only fragments, a first line that is not
  the bullet, unindented non-bullet lines, and blank lines inside the
  fragment are rejected. Contributor references and provenance inside a
  fragment pass through byte-for-byte; the renderer never reformats entry
  content.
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
- ``--output PATH``: preview; write the rendered file to PATH. The
  destination must not alias the input changelog or any input fragment —
  same path, symlink, or hard link — so preview stays non-destructive.
- ``--apply``: write the rendered file in place.

Byte preservation: the renderer reads and writes without newline
translation and preserves every byte of CHANGELOG.md outside the inserted
fragment block, including line endings and Markdown-significant whitespace.
Comparison keys (duplicate detection and idempotency) use a separate
normalization (right-trimmed lines) that never alters rendered content.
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


def read_source(path: Path, what: str) -> str:
    try:
        return path.read_bytes().decode('utf-8')
    except OSError as exc:
        die(f'cannot read {what} {path}: {exc}')
    except UnicodeDecodeError as exc:
        die(f'{what} {path} is not valid UTF-8: {exc}')


def strip_outer_blank_lines(lines):
    while lines and not lines[0].strip():
        lines.pop(0)
    while lines and not lines[-1].strip():
        lines.pop()
    return lines


def normalize_block(text: str) -> str:
    """Comparison key only: right-trimmed lines, outer blanks removed.

    This normalization is never used as rendered content.
    """
    lines = [line.rstrip() for line in text.split('\n')]
    return '\n'.join(strip_outer_blank_lines(lines))


def validate_fragment(path: Path, text: str):
    """Return the fragment's rendered lines verbatim (outer blanks removed)."""
    lines = strip_outer_blank_lines(text.split('\n'))
    if not lines:
        die(f'invalid fragment {path.name}: empty or whitespace-only')
    if any(not line.strip() for line in lines):
        die(f'invalid fragment {path.name}: blank line inside the fragment; '
            'a fragment is one bullet with optional indented continuations')
    top = [line for line in lines if line.startswith('- ')]
    if not top:
        die(f'invalid fragment {path.name}: no top-level bullet; a fragment '
            'must start with one "- " bullet (continuation-only fragments '
            'are rejected)')
    if len(top) > 1:
        die(f'invalid fragment {path.name}: {len(top)} top-level bullets; '
            'exactly one is allowed (split contributions into separate '
            'fragments)')
    if lines[0] != top[0]:
        die(f'invalid fragment {path.name}: fragment must start with its '
            f'bullet, found {lines[0][:60]!r}')
    for line in lines[1:]:
        if not line[:1].isspace():
            die(f'invalid fragment {path.name}: continuation line must be '
                f'indented: {line[:60]!r}')
    return lines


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
    """Comparison keys of bullet blocks already present in Unreleased."""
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
    """Return (rendered_text, added_count, skipped_count).

    ``fragments`` is a list of (name, lines) with lines verbatim. Every byte
    of ``changelog_text`` outside the inserted block is preserved exactly;
    only comparison keys are normalized.
    """
    lines = changelog_text.split('\n')
    start, end = unreleased_bounds(lines)
    existing = existing_blocks(lines, start, end)

    added = []
    owners = {}
    skipped = 0
    for name, frag_lines in fragments:
        key = normalize_block('\n'.join(frag_lines))
        if key in owners:
            die(f'duplicate fragment content: {name} duplicates '
                f'{owners[key]}; resolve the duplication before rendering so '
                'no entry is silently dropped')
        owners[key] = name
        if key in existing:
            skipped += 1
            continue
        added.append((name, frag_lines))

    if not added:
        return changelog_text, 0, skipped

    remainder = lines[start + 1:]
    inserted = []
    for _, frag_lines in added:
        if inserted and inserted[-1].strip():
            inserted.append('')
        inserted.extend(frag_lines)
    if inserted and remainder and remainder[0].strip():
        inserted.append('')
    # A blank line separates the inserted block from the heading (repository
    # style); bytes outside the insertion boundary remain untouched.
    result = '\n'.join(lines[:start + 1] + [''] + inserted + remainder)
    return result, len(added), skipped


def same_file(a: Path, b: Path) -> bool:
    """True if a and b denote the same file (path, symlink, or hard link)."""
    try:
        if a.resolve() == b.resolve():
            return True
        if a.exists() and b.exists():
            sa, sb = a.stat(), b.stat()
            return (sa.st_dev, sa.st_ino) == (sb.st_dev, sb.st_ino)
    except OSError:
        return False
    return False


def reject_aliased_output(output: Path, sources) -> None:
    for source in sources:
        if same_file(output, source):
            die(f'--output {output} aliases the input {source}; preview '
                'output must not overwrite the changelog or a fragment')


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
                           'untouched; must not alias an input file)')
    args = parser.parse_args(argv)

    fragment_paths = []
    if args.fragments.is_dir():
        fragment_paths = sorted(p for p in args.fragments.iterdir()
                                if p.is_file() and p.suffix == '.md')
    if args.output is not None:
        reject_aliased_output(args.output, [args.changelog] + fragment_paths)

    changelog_text = read_source(args.changelog, 'changelog')
    fragments = [(p.name, validate_fragment(p, read_source(p, 'fragment')))
                 for p in fragment_paths]

    rendered, added, skipped = render(changelog_text, fragments)

    if args.apply:
        args.changelog.write_bytes(rendered.encode('utf-8'))
        print(f'render_changelog: applied to {args.changelog}: {added} added, '
              f'{skipped} already present, {len(fragments)} fragment(s)',
              file=sys.stderr)
    elif args.output is not None:
        args.output.write_bytes(rendered.encode('utf-8'))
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