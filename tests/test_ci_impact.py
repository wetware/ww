#!/usr/bin/env python3
"""Exercise the advisory classifier with real Git trees and PR merge parents."""

import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
import report_ci_impact as impact


class ImpactTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        cwd = Path.cwd()
        self.addCleanup(os.chdir, cwd)
        os.chdir(temporary.name)
        self.git("init", "-q")
        self.git("config", "user.email", "fixture@example.test")
        self.git("config", "user.name", "Impact fixture")
        Path("Makefile").write_text("all:\n\t@true\n")
        Path("CHANGELOG.md").write_text("old\n")
        Path("obsolete").write_text("obsolete\n")
        self.base = self.commit()

    def git(self, *args):
        return subprocess.check_output(["git", *args], text=True).strip()

    def commit(self):
        self.git("add", "-A")
        self.git("commit", "-qm", "fixture")
        return self.git("rev-parse", "HEAD")

    def change(self, path, text="new\n"):
        p = Path(path)
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(text)

    def test_changelog_modification_projects_exclusion_for_exact_merge(self):
        self.git("checkout", "-qb", "topic")
        self.change("CHANGELOG.md")
        head = self.commit()
        self.git("checkout", "-qb", "base", self.base)
        self.git("merge", "--no-ff", "-m", "merge fixture", head)
        tested = self.git("rev-parse", "HEAD")
        result = impact.report(self.base, tested, "master", head)
        self.assertEqual(result["excluded"], impact.GROUPS[:-1])
        self.assertEqual(result["selected"], ())
        self.assertEqual(result["outside_profile"], ("full-glia",))
        self.assertEqual(impact.report(head, tested, "master", self.base)["selected"], impact.GROUPS)

    def test_shared_and_unknown_inputs_select_all_applicable_groups(self):
        for path in ("capnp/system.capnp", "wit/system.wit", "std/status/Cargo.lock",
                     "crates/authority/build.rs", ".github/actions/setup/action.yml",
                     "tests/fixtures/topic/Cargo.toml", "doc/executable-example.md",
                     'unknown\t</pre>\npath'):
            with self.subTest(path=path):
                self.git("reset", "--hard", self.base)
                self.change(path)
                result = impact.report(self.base, self.commit(), "master")
                self.assertEqual(result["selected"], impact.GROUPS[:-1])
                self.assertEqual(result["excluded"], ())
                self.assertEqual(result["changes"][0]["paths"], (path,))
                self.assertNotIn("</pre>\\npath", impact.markdown(result))

    def test_rename_and_delete_include_both_sides_and_cannot_exempt(self):
        Path("CHANGELOG.md").rename("archive.md")
        Path("obsolete").unlink()
        result = impact.report(self.base, self.commit(), "master")
        self.assertIn({"status": "R100", "paths": ("CHANGELOG.md", "archive.md")}, result["changes"])
        self.assertIn({"status": "D", "paths": ("obsolete",)}, result["changes"])
        self.assertEqual(result["selected"], impact.GROUPS[:-1])

    def test_missing_history_unknown_target_and_empty_diff(self):
        self.assertEqual(impact.report("1" * 40, self.base, "master")["selected"], impact.GROUPS)
        self.assertEqual(impact.report(self.base, self.base, "staging")["selected"], impact.GROUPS)
        self.assertEqual(impact.report(self.base, self.base, "master")["selected"], impact.GROUPS[:-1])

    def test_branch_specific_and_new_glia_coverage(self):
        self.change("glia/shell/src/lib.rs")
        tested = self.commit()
        glia = impact.report(self.base, tested, "glia/first-command")
        self.assertEqual(glia["selected"], impact.GROUPS)
        self.assertEqual(impact.report(self.base, tested, "master")["selected"], impact.GROUPS[:-1])
        self.change("Makefile", "test-glia-installation:\n\t@true\n")
        self.assertEqual(impact.report(self.base, self.commit(), "master")["selected"], impact.GROUPS)

    def test_unknown_status_cannot_exempt(self):
        result = impact.classify("master", impact.GROUPS[:-1], [impact.Change("X", ("CHANGELOG.md",))])
        self.assertEqual(result[0], impact.GROUPS[:-1])


if __name__ == "__main__":
    unittest.main()
