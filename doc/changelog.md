# Changelog workflow

This repository keeps **one permanent, human-readable changelog**:
[`CHANGELOG.md`](../CHANGELOG.md), in
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) format.
`changelog.d/` fragments are temporary per-change intake that release
curation consolidates into that single file — there is no separate history
tree.

## Authoring a fragment

- Create `changelog.d/<descriptive-slug>.md`. Prefer an existing issue number
  as the prefix, e.g. `1252-parallel-lockfiles.md`; use distinct suffixes for
  multiple contributions to one issue. Fragments are authorable before a PR
  exists; there is no PR-number requirement and no renaming step.
- Content contract (validated by `scripts/render_changelog.py`): exactly one
  top-level `- ` bullet with optional indented continuation lines. No blank
  lines inside the fragment. Include contributor references (issue/PR links)
  in the bullet.
- Empty, malformed, or ambiguous fragments — multiple top-level bullets,
  continuation-only fragments, unindented lines, internal blank lines — are
  rejected by both enforcement and the renderer.

Example:

```markdown
- Run the native Fast check jobs in parallel with the lockfiles admission
  job instead of serialized behind it
  ([#1252](https://github.com/wetware/ww/issues/1252)).
```

## Review

Fragments are reviewed like code: they are part of the PR diff, and the
required changelog check ("Require changelog entry") accepts a change set
carrying a newly added valid fragment as an alternative to a direct
`CHANGELOG.md` update. Direct `CHANGELOG.md` edits remain valid during
migration. Editing, deleting, or renaming an existing fragment never
satisfies the obligation on its own — only newly added fragments count — so
an unrelated code change cannot neutralize the check by touching an old
fragment. A cross-path rename that rewrites most of an old fragment can
appear as delete + add and is then treated as new; reviewers should treat
such renames as new contributions.

## Preview

The renderer is preview-first and non-destructive:

```sh
python3 scripts/render_changelog.py                          # rendered file on stdout
python3 scripts/render_changelog.py --output /tmp/CHANGELOG.md  # preview file
```

`--output` destinations that alias the changelog or any fragment (including
symlink and hard-link aliases) are rejected. `--apply` writes in place; the
renderer never deletes fragments.

To check whether your change set satisfies the obligation locally:

```sh
python3 scripts/check_changelog_entry.py
```

## Release-time consolidation

Release curation runs the renderer to deterministically merge all fragments
into the single `## [Unreleased]` section (fragment-name order, independent
of filesystem order), verifies the result, and then commits the rendered
`CHANGELOG.md` together with the removal of the rendered fragments in one
atomic step. Removal is a separate explicit curation action; the renderer
itself never deletes fragments, so pending fragments cannot silently
disappear: a partial or failed curation leaves every outstanding fragment
intact, and re-running is safe (idempotent — already-rendered entries are
skipped).

## Editorial curation

Consolidation is editorial, not mechanical. Curators fold incremental work
into concise descriptions of outcomes within Keep a Changelog categories,
keep breaking changes, migration guidance, and security fixes explicit, and
retain issue/PR references and consequential measurements with their
context. The rendered CHANGELOG.md remains the single human-readable release
history.

## Lossless rollback

- The renderer never deletes fragments; rollback of any curation step
  restores them.
- Fragments are tracked files; reverting any commit restores them.
- Because consolidation commits the rendered CHANGELOG.md and the fragment
  removal together, reverting that single commit restores both the history
  and the outstanding fragments.
- The renderer's idempotency makes a re-run after any rollback safe.

## Stacked PRs and fail-closed behavior

The relevant change set is the three-dot diff `origin/master...HEAD`. For
stacked PRs, fragments contributed by unmerged ancestor branches count while
they are part of the stack, and attribution re-derives automatically once an
ancestor merges to master: its fragment then lives in the base and no longer
appears as added in a child's diff, so the child needs its own entry. The
check fails closed when the change set cannot be established — missing base
ref, no common ancestor, unreadable diff, or an added fragment that cannot
be read from HEAD.

## Hook installation

The optional pre-push hook checks `cargo fmt` and the changelog obligation
for `src/` and `scripts/` changes, using the same shared checker as CI
(`scripts/check_changelog_entry.py`):

```sh
git config core.hooksPath .githooks
```

Run once per clone. The hook is advisory locally; the required CI check on
pull requests to `master` is authoritative.

## Operator dependency

This repository owns the deterministic renderer, the enforcement contract,
and their regression tests. Release-preparation curation executes in the
private operator repository, which must consume the renderer's contract:
render, verify, then atomically commit the CHANGELOG.md update and the
fragment removal. This repository cannot verify private-side execution; the
renderer's never-delete default and idempotency bound the blast radius of a
partial run. Private release infrastructure and publication workflows are
unchanged.