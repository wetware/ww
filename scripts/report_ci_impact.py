#!/usr/bin/env python3
"""Report advisory integration selection for the tested PR merge commit."""

import argparse
import html
import json
import re
import subprocess
from dataclasses import dataclass

GROUPS = (
    "full-p3", "full-runtime-kubo", "full-network", "full-authority-http", "full-glia"
)
SHARED_INPUTS = ("capnp/", "wit/", ".github/", "tests/fixtures/", "vendor/", "scripts/")
SHARED_FILES = {"Makefile", "Cargo.toml", "Cargo.lock", "build.rs", "rust-toolchain.toml"}


@dataclass(frozen=True)
class Change:
    status: str
    paths: tuple[str, ...]


def git(*args):
    return subprocess.run(["git", *args], check=True, stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE).stdout


def read_changes(base, tested, pr_head=None):
    revisions = (base, tested) if pr_head is None else (base, tested, pr_head)
    if not all(re.fullmatch(r"[0-9a-f]{40}", revision) for revision in revisions):
        raise ValueError("invalid or missing revision")
    if pr_head is not None:
        parents = git("show", "-s", "--format=%P", tested).decode().split()
        if parents != [base, pr_head]:
            raise ValueError("tested commit does not match the PR base and head")
    output = git("diff", "--no-ext-diff", "--no-textconv", "--find-renames=50%",
                 "-l1000", "--name-status", "-z", base, tested, "--")
    fields = iter(output.decode(errors="surrogateescape").split("\0")[:-1])
    changes = []
    for status in fields:
        count = 2 if status.startswith(("R", "C")) else 1
        paths = tuple(next(fields, "") for _ in range(count))
        if not all(paths):
            raise ValueError("incomplete Git diff")
        changes.append(Change(status, paths))
    return changes


def applicable_groups(target, tested):
    if target == "master":
        makefile = git("show", f"{tested}:Makefile")
        if not re.search(rb"(?m)^test-glia-installation\s*:", makefile):
            return GROUPS[:-1]
    return GROUPS


def classify(target, applicable, changes):
    if target not in {"master", "glia/first-command"}:
        return GROUPS, "Unknown target branch selects broad coverage."
    if not changes:
        return applicable, "Empty change set selects broad coverage."
    if changes == [Change("M", ("CHANGELOG.md",))]:
        return (), "Changelog-only modification projects no PR integration."
    if any(change.status not in {"A", "M"} for change in changes):
        return applicable, "Renames, deletions, type changes, or unknown statuses select broad coverage."
    if any(path.startswith(SHARED_INPUTS) or path.rsplit("/", 1)[-1] in SHARED_FILES
           for change in changes for path in change.paths):
        return applicable, "Shared build, schema, CI, or fixture inputs select broad coverage."
    return applicable, "Changes outside the reviewed exemption select broad coverage."


def report(base, tested, target, pr_head=None):
    changes = []
    try:
        changes = read_changes(base, tested, pr_head)
        applicable = applicable_groups(target, tested)
        selected, reason = classify(target, applicable, changes)
    except (OSError, ValueError, subprocess.CalledProcessError):
        applicable = selected = GROUPS
        reason = "Revision, diff, or branch profile unavailable. Select broad coverage."
    return {
        "base": base, "tested": tested, "pr_head": pr_head, "target": target,
        "changes": [{"status": change.status, "paths": change.paths} for change in changes],
        "selected": selected, "excluded": tuple(group for group in applicable if group not in selected),
        "outside_profile": tuple(group for group in GROUPS if group not in applicable),
        "reason": reason,
    }


def markdown(result):
    def safe(value):
        encoded = json.dumps(value, ensure_ascii=True)
        return html.escape(encoded if len(encoded) <= 512 else encoded[:509] + "...")

    changes = result["changes"]
    lines = [
        "## CI impact shadow report",
        "",
        "**Advisory only. Existing checks run as configured.**",
        "",
        f"- Tested revision: <code>{safe(result['tested'])}</code>",
        f"- Base revision: <code>{safe(result['base'])}</code>",
        f"- PR head: <code>{safe(result['pr_head'])}</code>",
        f"- Target branch: <code>{safe(result['target'])}</code>",
        f"- Proposed integration groups: {', '.join(result['selected']) or 'none'}",
        f"- Projected exclusions: {', '.join(result['excluded']) or 'none'}",
        f"- Outside the current branch profile: {', '.join(result['outside_profile']) or 'none'}",
        f"- Reason: {result['reason']}",
        "",
        f"### Changed inputs ({len(changes)})",
        "",
        "<pre>" + ("\n".join(safe(change) for change in changes[:200]) or "No inputs to display.")
        + "</pre>",
    ]
    if len(changes) > 200:
        lines.append("The display shows the first 200 inputs. Selection used the complete diff.")
    return "\n".join(lines)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base", required=True)
    parser.add_argument("--tested", required=True)
    parser.add_argument("--target", required=True)
    parser.add_argument("--pr-head")
    parser.add_argument("--format", choices=("markdown", "json"), default="markdown")
    args = parser.parse_args()
    result = report(args.base, args.tested, args.target, args.pr_head)
    print(markdown(result) if args.format == "markdown" else json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
