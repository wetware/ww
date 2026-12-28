#!/usr/bin/env python3
"""Regression tests for changelog entry enforcement (#1311).

Covers scripts/check_changelog_entry.py (the shared CI and pre-push
contract) against temporary git repositories, the pre-push hook extension
with a stubbed cargo, and agreement with the renderer's fragment contract.
"""
import os
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
CHECK = REPO / 'scripts' / 'check_changelog_entry.py'
RENDERER = REPO / 'scripts' / 'render_changelog.py'
HOOK = REPO / '.githooks' / 'pre-push'
VALID_FRAGMENT = ('- Example entry with an issue reference '
                  '([#1252](https://github.com/wetware/ww/issues/1252)).\n')


def git(root, *args, check=True):
    result = subprocess.run(['git', *args], cwd=root, capture_output=True, text=True)
    if check and result.returncode != 0:
        raise AssertionError(f'git {args} failed: {result.stderr}')
    return result


def write(root, rel, text):
    path = root / rel
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding='utf-8')


def make_repo():
    """A temporary repository with a single-heading changelog base state."""
    root = Path(tempfile.mkdtemp())
    git(root, 'init', '-q')
    git(root, 'config', 'user.email', 'test@example.com')
    git(root, 'config', 'user.name', 'Test')
    write(root, 'README.md', '# repo\n')
    write(root, 'CHANGELOG.md', '# Changelog\n\n## [Unreleased]\n')
    write(root, 'src/lib.rs', '// code\n')
    write(root, 'changelog.d/1000-existing.md',
          '- Existing fragment ([#1000](https://github.com/wetware/ww/issues/1000)).\n')
    git(root, 'add', '-A')
    git(root, 'commit', '-qm', 'base')
    base = git(root, 'rev-parse', 'HEAD').stdout.strip()
    return root, base


def run_check(root, base, head='HEAD'):
    return subprocess.run(
        [sys.executable, str(CHECK), '--base', base, '--head', head],
        cwd=root, capture_output=True, text=True)


class EnforcementTests(unittest.TestCase):
    def setUp(self):
        self.root, self.base = make_repo()
        self.addCleanup(shutil.rmtree, self.root, ignore_errors=True)

    def commit(self, msg='change'):
        git(self.root, 'add', '-A')
        git(self.root, 'commit', '-qm', msg)

    def check(self, base=None, head='HEAD'):
        return run_check(self.root, base or self.base, head)

    # --- obligation satisfaction ---

    def test_code_change_without_entry_fails(self):
        write(self.root, 'src/lib.rs', '// changed\n')
        self.commit()
        result = self.check()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('CHANGELOG entry required', result.stdout)

    def test_direct_changelog_update_passes(self):
        write(self.root, 'src/lib.rs', '// changed\n')
        write(self.root, 'CHANGELOG.md',
              '# Changelog\n\n## [Unreleased]\n\n- Direct entry ([#1](https://github.com/wetware/ww/issues/1)).\n')
        self.commit()
        result = self.check()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn('CHANGELOG.md was updated', result.stdout)

    def test_new_valid_fragment_passes(self):
        write(self.root, 'src/lib.rs', '// changed\n')
        write(self.root, 'changelog.d/1252-parallel-lockfiles.md', VALID_FRAGMENT)
        self.commit()
        result = self.check()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn('New changelog fragment', result.stdout)

    def test_fragment_only_change_passes(self):
        write(self.root, 'changelog.d/1311-thing.md', VALID_FRAGMENT)
        self.commit()
        result = self.check()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    # --- M/D/R fragments never satisfy the obligation ---

    def test_edited_fragment_does_not_satisfy(self):
        write(self.root, 'src/lib.rs', '// changed\n')
        write(self.root, 'changelog.d/1000-existing.md',
              '- Edited existing fragment ([#1000](https://github.com/wetware/ww/issues/1000)).\n')
        self.commit()
        result = self.check()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('does not satisfy', result.stdout)

    def test_deleted_fragment_does_not_satisfy(self):
        write(self.root, 'src/lib.rs', '// changed\n')
        (self.root / 'changelog.d' / '1000-existing.md').unlink()
        self.commit()
        result = self.check()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('CHANGELOG entry required', result.stdout)

    def test_renamed_fragment_does_not_satisfy(self):
        write(self.root, 'src/lib.rs', '// changed\n')
        git(self.root, 'mv', 'changelog.d/1000-existing.md', 'changelog.d/1000-renamed.md')
        self.commit()
        result = self.check()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('CHANGELOG entry required', result.stdout)

    # --- invalid contributions rejected ---

    def test_malformed_added_fragment_fails(self):
        write(self.root, 'src/lib.rs', '// changed\n')
        write(self.root, 'changelog.d/bad.md',
              '- One ([#1](https://github.com/wetware/ww/issues/1)).\n'
              '- Two ([#2](https://github.com/wetware/ww/issues/2)).\n')
        self.commit()
        result = self.check()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('invalid newly added fragment', result.stderr)

    def test_empty_added_fragment_fails(self):
        write(self.root, 'src/lib.rs', '// changed\n')
        write(self.root, 'changelog.d/empty.md', '   \n')
        self.commit()
        result = self.check()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('invalid newly added fragment', result.stderr)

    # --- preserved exemptions and no-change behavior ---

    def test_docs_only_still_exempt(self):
        write(self.root, 'doc/notes.md', '# notes\n')
        self.commit()
        result = self.check()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn('Docs-only', result.stdout)

    def test_github_only_still_exempt(self):
        write(self.root, '.github/workflows/x.yml', 'name: x\n')
        self.commit()
        result = self.check()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_no_changes_passes(self):
        result = self.check()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn('No changes', result.stdout)

    # --- fail closed ---

    def test_missing_base_fails_closed(self):
        write(self.root, 'src/lib.rs', '// changed\n')
        self.commit()
        result = self.check(base='no-such-ref-xyz')
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('cannot establish the change set', result.stderr)

    # --- hardened edges (independent review findings) ---

    def test_changelog_deletion_pass_preserved(self):
        # The pre-fragment check passed any-status CHANGELOG.md diffs; parity preserved.
        write(self.root, 'src/lib.rs', '// changed\n')
        (self.root / 'CHANGELOG.md').unlink()
        self.commit()
        result = self.check()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn('CHANGELOG.md was updated', result.stdout)

    def test_valid_and_invalid_fragment_mix_fails(self):
        write(self.root, 'src/lib.rs', '// changed\n')
        write(self.root, 'changelog.d/good.md', VALID_FRAGMENT)
        write(self.root, 'changelog.d/bad.md',
              '- One ([#1](https://github.com/wetware/ww/issues/1)).\n'
              '- Two ([#2](https://github.com/wetware/ww/issues/2)).\n')
        self.commit()
        result = self.check()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('invalid newly added fragment', result.stderr)

    def test_malformed_fragment_alongside_changelog_edit_fails(self):
        # Added fragments are validated even when CHANGELOG.md is updated.
        write(self.root, 'src/lib.rs', '// changed\n')
        write(self.root, 'CHANGELOG.md',
              '# Changelog\n\n## [Unreleased]\n\n- Direct entry ([#1](https://github.com/wetware/ww/issues/1)).\n')
        write(self.root, 'changelog.d/bad.md', '   \n')
        self.commit()
        result = self.check()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('invalid newly added fragment', result.stderr)

    def test_non_ascii_fragment_filename_accepted(self):
        write(self.root, 'src/lib.rs', '// changed\n')
        write(self.root, 'changelog.d/1252-café-entry.md', VALID_FRAGMENT)
        self.commit()
        result = self.check()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn('New changelog fragment', result.stdout)

    def test_rename_detection_is_config_independent(self):
        git(self.root, 'config', 'diff.renames', 'false')
        write(self.root, 'src/lib.rs', '// changed\n')
        git(self.root, 'mv', 'changelog.d/1000-existing.md', 'changelog.d/1000-renamed.md')
        self.commit()
        result = self.check()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('CHANGELOG entry required', result.stdout)

    def test_head_ref_selects_change_set(self):
        write(self.root, 'src/lib.rs', '// changed\n')
        self.commit('code only')
        code_only = git(self.root, 'rev-parse', 'HEAD').stdout.strip()
        write(self.root, 'changelog.d/1252-thing.md', VALID_FRAGMENT)
        self.commit('fragment added')
        early = self.check(head=code_only)
        self.assertNotEqual(early.returncode, 0)
        late = self.check()
        self.assertEqual(late.returncode, 0, late.stdout + late.stderr)

    # --- stacked PR attribution ---

    def test_stacked_attribution_is_rederived(self):
        # Ancestor (unmerged) adds a fragment with code.
        write(self.root, 'src/lib.rs', '// ancestor change\n')
        write(self.root, 'changelog.d/1100-ancestor.md',
              '- Ancestor entry ([#1100](https://github.com/wetware/ww/issues/1100)).\n')
        self.commit('ancestor')
        ancestor = git(self.root, 'rev-parse', 'HEAD').stdout.strip()
        # Child adds code only: the stack's change set includes the ancestor fragment.
        write(self.root, 'src/child.rs', '// child change\n')
        self.commit('child')
        result = self.check()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        # Ancestor now in the base: the child's own change set adds no fragment.
        result = self.check(base=ancestor)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('CHANGELOG entry required', result.stdout)
        # The child contributes its own fragment: satisfied again.
        write(self.root, 'changelog.d/1200-child.md',
              '- Child entry ([#1200](https://github.com/wetware/ww/issues/1200)).\n')
        self.commit('child fragment')
        result = self.check(base=ancestor)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)


class RendererIntegrationTests(unittest.TestCase):
    def test_fragment_contract_matches_renderer(self):
        sys.path.insert(0, str(RENDERER.parent))
        import render_changelog
        samples = [
            (True, '- Plain entry ([#1](https://github.com/wetware/ww/issues/1)).\n'),
            (True, '- Entry\n  with continuation\n  ([#2](https://github.com/wetware/ww/issues/2)).\n'),
            (False, '- One ([#1](https://github.com/wetware/ww/issues/1)).\n- Two ([#2](https://github.com/wetware/ww/issues/2)).\n'),
            (False, '  indented only\n'),
            (False, '\n'),
            (False, '- Entry\nplain line\n'),
        ]
        for expected_ok, text in samples:
            with self.subTest(text=text[:32]):
                root, base = make_repo()
                try:
                    try:
                        render_changelog.validate_fragment(Path('sample.md'), text)
                        renderer_ok = True
                    except SystemExit:
                        renderer_ok = False
                    self.assertEqual(renderer_ok, expected_ok)
                    write(root, 'src/lib.rs', '// changed\n')
                    write(root, 'changelog.d/sample.md', text)
                    git(root, 'add', '-A')
                    git(root, 'commit', '-qm', 'change')
                    result = run_check(root, base)
                    if expected_ok:
                        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                    else:
                        self.assertNotEqual(result.returncode, 0)
                        self.assertIn('invalid newly added fragment', result.stderr)
                finally:
                    shutil.rmtree(root, ignore_errors=True)

    def test_enforced_fragment_renders_with_renderer(self):
        root, base = make_repo()
        self.addCleanup(shutil.rmtree, root, ignore_errors=True)
        write(root, 'changelog.d/1252-parallel-lockfiles.md', VALID_FRAGMENT)
        git(root, 'add', '-A')
        git(root, 'commit', '-qm', 'fragment')
        check = run_check(root, base)
        self.assertEqual(check.returncode, 0, check.stdout + check.stderr)
        out = root / 'rendered.md'
        render = subprocess.run(
            [sys.executable, str(RENDERER), '--changelog', str(root / 'CHANGELOG.md'),
             '--fragments', str(root / 'changelog.d'), '--output', str(out)],
            capture_output=True, text=True)
        self.assertEqual(render.returncode, 0, render.stdout + render.stderr)
        rendered = out.read_text(encoding='utf-8')
        self.assertIn('Example entry with an issue reference', rendered)


class PrePushHookTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        write(self.root, 'README.md', '# repo\n')
        write(self.root, 'CHANGELOG.md', '# Changelog\n\n## [Unreleased]\n')
        write(self.root, 'src/lib.rs', '// code\n')
        write(self.root, 'changelog.d/1000-existing.md',
              '- Existing fragment ([#1000](https://github.com/wetware/ww/issues/1000)).\n')
        (self.root / 'scripts').mkdir()
        shutil.copy(RENDERER, self.root / 'scripts' / 'render_changelog.py')
        shutil.copy(CHECK, self.root / 'scripts' / 'check_changelog_entry.py')
        git(self.root, 'init', '-q')
        git(self.root, 'config', 'user.email', 'test@example.com')
        git(self.root, 'config', 'user.name', 'Test')
        git(self.root, 'add', '-A')
        git(self.root, 'commit', '-qm', 'base')
        self.stub = self.root / 'stub-bin'
        self.stub.mkdir()
        self.write_cargo_stub(0)
        self.env = dict(os.environ, PATH=f'{self.stub}:{os.environ["PATH"]}')

    def write_cargo_stub(self, exit_code):
        cargo = self.stub / 'cargo'
        cargo.write_text(f'#!/bin/sh\nexit {exit_code}\n', encoding='utf-8')
        cargo.chmod(cargo.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)

    def run_hook(self):
        return subprocess.run(['sh', str(HOOK)], cwd=self.root,
                              capture_output=True, text=True, env=self.env)

    def test_hook_passes_with_new_fragment(self):
        write(self.root, 'src/lib.rs', '// changed\n')
        write(self.root, 'changelog.d/1252-thing.md', VALID_FRAGMENT)
        git(self.root, 'add', '-A')
        git(self.root, 'commit', '-qm', 'change')
        result = self.run_hook()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_hook_fails_without_entry(self):
        write(self.root, 'src/lib.rs', '// changed\n')
        git(self.root, 'add', '-A')
        git(self.root, 'commit', '-qm', 'change')
        result = self.run_hook()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('no changelog entry', result.stderr)

    def test_hook_passes_with_changelog_update(self):
        write(self.root, 'src/lib.rs', '// changed\n')
        write(self.root, 'CHANGELOG.md',
              '# Changelog\n\n## [Unreleased]\n\n- Direct entry ([#1](https://github.com/wetware/ww/issues/1)).\n')
        git(self.root, 'add', '-A')
        git(self.root, 'commit', '-qm', 'change')
        result = self.run_hook()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_hook_ignores_docs_only_changes(self):
        write(self.root, 'doc/notes.md', '# notes\n')
        git(self.root, 'add', '-A')
        git(self.root, 'commit', '-qm', 'docs')
        result = self.run_hook()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_hook_covers_scripts_scope(self):
        write(self.root, 'scripts/check_changelog_entry.py',
              (self.root / 'scripts' / 'check_changelog_entry.py').read_text(encoding='utf-8') + '\n# touched\n')
        git(self.root, 'add', '-A')
        git(self.root, 'commit', '-qm', 'scripts')
        result = self.run_hook()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('no changelog entry', result.stderr)

    def test_hook_renamed_fragment_does_not_satisfy(self):
        write(self.root, 'src/lib.rs', '// changed\n')
        git(self.root, 'mv', 'changelog.d/1000-existing.md', 'changelog.d/1000-renamed.md')
        git(self.root, 'add', '-A')
        git(self.root, 'commit', '-qm', 'change')
        result = self.run_hook()
        self.assertNotEqual(result.returncode, 0)

    def test_hook_uses_origin_master_when_present(self):
        base = git(self.root, 'rev-parse', 'HEAD').stdout.strip()
        git(self.root, 'update-ref', 'refs/remotes/origin/master', base)
        write(self.root, 'src/lib.rs', '// changed\n')
        git(self.root, 'add', '-A')
        git(self.root, 'commit', '-qm', 'change')
        result = self.run_hook()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('no changelog entry', result.stderr)
        write(self.root, 'changelog.d/1252-thing.md', VALID_FRAGMENT)
        git(self.root, 'add', '-A')
        git(self.root, 'commit', '-qm', 'fragment')
        result = self.run_hook()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_hook_preserves_formatting_gate(self):
        write(self.root, 'src/lib.rs', '// changed\n')
        write(self.root, 'changelog.d/1252-thing.md', VALID_FRAGMENT)
        git(self.root, 'add', '-A')
        git(self.root, 'commit', '-qm', 'change')
        self.write_cargo_stub(1)
        result = self.run_hook()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('cargo fmt', result.stderr)


class DocsIntegrationTests(unittest.TestCase):
    def test_guidance_document_and_readme_link(self):
        doc_path = REPO / 'doc' / 'changelog.md'
        self.assertTrue(doc_path.is_file(), 'doc/changelog.md is required by the approved design')
        text = doc_path.read_text(encoding='utf-8')
        for token in ('changelog.d/', 'render_changelog.py', 'check_changelog_entry.py',
                      'core.hooksPath', 'rollback', 'stacked', 'fails closed',
                      'issue number'):
            self.assertIn(token, text, f'doc/changelog.md should cover {token!r}')
        readme = (REPO / 'README.md').read_text(encoding='utf-8')
        self.assertIn('doc/changelog.md', readme)


if __name__ == '__main__':
    unittest.main()