#!/usr/bin/env python3
"""Regression tests for scripts/render_changelog.py (#1311).

Hermetic fixtures plus one repository-state invariant: the current
three-heading CHANGELOG.md must remain an explicit negative case (rendering
must fail) until #999 consolidates the Unreleased history.
"""
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
SCRIPT = REPO / 'scripts' / 'render_changelog.py'
FIXTURES = Path(__file__).resolve().parent / 'fixtures' / 'changelog-fragments'
UNRELEASED_RE = re.compile(r'^## \[Unreleased\](\s|$)', re.M)


def run_renderer(changelog, fragments, *extra):
    return subprocess.run(
        [sys.executable, str(SCRIPT), '--changelog', str(changelog),
         '--fragments', str(fragments), *extra],
        capture_output=True, text=True)


def fixture(name):
    return (FIXTURES / name).read_text(encoding='utf-8')


class RenderChangelogTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.changelog = self.root / 'CHANGELOG.md'
        self.fragments = self.root / 'changelog.d'
        self.fragments.mkdir()

    def write_changelog(self, name='changelog-valid.md'):
        self.changelog.write_text(fixture(name), encoding='utf-8')
        return self.changelog

    def write_fragment(self, name, text):
        (self.fragments / name).write_text(text, encoding='utf-8')

    def test_renders_fragments_sorted_and_preserves_history(self):
        original = self.write_changelog()
        self.write_fragment('1252-parallel-lockfiles.md', fixture('1252-parallel-lockfiles.md'))
        self.write_fragment('1311-changelog-fragments.md', fixture('1311-changelog-fragments.md'))
        self.write_fragment('c-first.md',
                            '- Synthesized entry ([#1234](https://github.com/wetware/ww/issues/1234)).\n')
        out = self.root / 'rendered.md'
        result = run_renderer(self.changelog, self.fragments, '--output', str(out))
        self.assertEqual(result.returncode, 0, result.stderr)
        rendered = out.read_text(encoding='utf-8')
        original_text = original.read_text(encoding='utf-8')
        # Deterministic name order: digits before letters.
        order = [rendered.index('1252'), rendered.index('1311'), rendered.index('Synthesized')]
        self.assertEqual(order, sorted(order))
        # Existing unreleased content and the release history survive.
        self.assertIn('Existing unreleased entry about the host', rendered)
        self.assertIn('## [0.0.9.0] - 2026-12-01', rendered)
        self.assertIn('Historical release entry that must survive byte-identically.', rendered)
        self.assertIn('Another historical entry ([#999](https://github.com/wetware/ww/issues/999)).', rendered)
        self.assertTrue(rendered.startswith(original_text.split('## [Unreleased]')[0]))
        # Preview mode leaves the source untouched.
        self.assertEqual(self.changelog.read_text(encoding='utf-8'), original_text)

    def test_rejects_ambiguous_unreleased_headings(self):
        self.write_changelog('changelog-ambiguous.md')
        result = run_renderer(self.changelog, self.fragments)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('ambiguous', result.stderr)
        self.assertIn('3', result.stderr)

    def test_rejects_missing_unreleased_heading(self):
        self.changelog.write_text('# Changelog\n\n## [0.0.1] - 2026-01-01\n\n- old\n',
                                  encoding='utf-8')
        result = run_renderer(self.changelog, self.fragments)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('Unreleased', result.stderr)

    def test_rejects_empty_fragment(self):
        self.write_changelog()
        self.write_fragment('0000-empty.md', '   \n\n  \n')
        result = run_renderer(self.changelog, self.fragments)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('empty', result.stderr)

    def test_rejects_invalid_fragment(self):
        self.write_changelog()
        self.write_fragment('0001-heading.md', '# Not a bullet block\n\n- text\n')
        result = run_renderer(self.changelog, self.fragments)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('invalid fragment', result.stderr)

    def test_duplicate_fragment_content_fails_loudly(self):
        self.write_changelog()
        body = '- Duplicate claim ([#4242](https://github.com/wetware/ww/issues/4242)).\n'
        self.write_fragment('aaa-first.md', body)
        self.write_fragment('bbb-second.md', body)
        result = run_renderer(self.changelog, self.fragments)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('duplicate', result.stderr)
        self.assertIn('aaa-first.md', result.stderr)
        self.assertIn('bbb-second.md', result.stderr)

    def test_conflicting_entries_both_preserved(self):
        self.write_changelog()
        self.write_fragment('a-left.md',
                            '- Left wording ([#1](https://github.com/wetware/ww/issues/1)).\n')
        self.write_fragment('b-right.md',
                            '- Right wording ([#2](https://github.com/wetware/ww/issues/2)).\n')
        out = self.root / 'rendered.md'
        result = run_renderer(self.changelog, self.fragments, '--output', str(out))
        self.assertEqual(result.returncode, 0, result.stderr)
        rendered = out.read_text(encoding='utf-8')
        self.assertIn('Left wording', rendered)
        self.assertIn('Right wording', rendered)

    def test_repeat_apply_is_idempotent(self):
        self.write_changelog()
        self.write_fragment('1252-parallel-lockfiles.md', fixture('1252-parallel-lockfiles.md'))
        first = run_renderer(self.changelog, self.fragments, '--apply')
        self.assertEqual(first.returncode, 0, first.stderr)
        once = self.changelog.read_text(encoding='utf-8')
        second = run_renderer(self.changelog, self.fragments, '--apply')
        self.assertEqual(second.returncode, 0, second.stderr)
        self.assertIn('0 added', second.stderr)
        self.assertEqual(self.changelog.read_text(encoding='utf-8'), once)

    def test_ordering_independent_of_filesystem_order(self):
        self.write_changelog()
        bodies = {'x-one.md': '- One ([#10](https://github.com/wetware/ww/issues/10)).\n',
                  'x-two.md': '- Two ([#11](https://github.com/wetware/ww/issues/11)).\n',
                  'x-three.md': '- Three ([#12](https://github.com/wetware/ww/issues/12)).\n'}
        for name, body in bodies.items():
            self.write_fragment(name, body)
        out1 = self.root / 'r1.md'
        run_renderer(self.changelog, self.fragments, '--output', str(out1))
        # Recreate the same fragments in reverse creation order.
        shutil.rmtree(self.fragments)
        self.fragments.mkdir()
        for name in reversed(list(bodies)):
            self.write_fragment(name, bodies[name])
        out2 = self.root / 'r2.md'
        run_renderer(self.changelog, self.fragments, '--output', str(out2))
        self.assertEqual(out1.read_text(encoding='utf-8'), out2.read_text(encoding='utf-8'))

    def test_empty_input_is_noop(self):
        original = self.write_changelog()
        out = self.root / 'rendered.md'
        # Empty fragment directory.
        result = run_renderer(self.changelog, self.fragments, '--output', str(out))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(out.read_text(encoding='utf-8'), original.read_text(encoding='utf-8'))
        # Missing fragment directory.
        shutil.rmtree(self.fragments)
        result = run_renderer(self.changelog, self.fragments, '--output', str(out))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(out.read_text(encoding='utf-8'), original.read_text(encoding='utf-8'))

    def test_preview_is_non_destructive_and_apply_writes(self):
        original_text = self.write_changelog().read_text(encoding='utf-8')
        self.write_fragment('1311-changelog-fragments.md', fixture('1311-changelog-fragments.md'))
        stdout_result = run_renderer(self.changelog, self.fragments)
        self.assertEqual(stdout_result.returncode, 0, stdout_result.stderr)
        self.assertIn('1311', stdout_result.stdout)
        self.assertEqual(self.changelog.read_text(encoding='utf-8'), original_text)
        apply_result = run_renderer(self.changelog, self.fragments, '--apply')
        self.assertEqual(apply_result.returncode, 0, apply_result.stderr)
        self.assertNotEqual(self.changelog.read_text(encoding='utf-8'), original_text)

    def test_apply_preserves_fragments_for_rollback(self):
        self.write_changelog()
        self.write_fragment('1252-parallel-lockfiles.md', fixture('1252-parallel-lockfiles.md'))
        before = sorted(p.name for p in self.fragments.iterdir())
        result = run_renderer(self.changelog, self.fragments, '--apply')
        self.assertEqual(result.returncode, 0, result.stderr)
        after = sorted(p.name for p in self.fragments.iterdir())
        self.assertEqual(before, after)

    def test_preserves_contributor_references(self):
        self.write_changelog()
        self.write_fragment('1252-parallel-lockfiles.md', fixture('1252-parallel-lockfiles.md'))
        out = self.root / 'rendered.md'
        result = run_renderer(self.changelog, self.fragments, '--output', str(out))
        self.assertEqual(result.returncode, 0, result.stderr)
        rendered = out.read_text(encoding='utf-8')
        self.assertIn('([#1252](https://github.com/wetware/ww/issues/1252))', rendered)
        self.assertIn('([#1000](https://github.com/wetware/ww/issues/1000))', rendered)

    def test_repo_changelog_is_negative_case_until_999(self):
        real = REPO / 'CHANGELOG.md'
        self.assertTrue(real.is_file())
        text = real.read_text(encoding='utf-8')
        count = len(UNRELEASED_RE.findall(text))
        out = self.root / 'rendered.md'
        result = run_renderer(real, self.fragments, '--output', str(out))
        if count > 1:
            self.assertNotEqual(result.returncode, 0,
                                'current multi-heading CHANGELOG.md must not render')
            self.assertIn('ambiguous', result.stderr)
        else:
            self.assertEqual(result.returncode, 0, result.stderr)
        # Preview never modifies the repository file.
        self.assertEqual(real.read_text(encoding='utf-8'), text)


if __name__ == '__main__':
    unittest.main()