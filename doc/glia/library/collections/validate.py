"""Structural checks for the #1101 collections acceptance proposal.

This validator does not parse Glia semantics or run any Glia program. It checks
fixture shape, exact pinned schemes, prelude syntax, blocker closure, layer
separation and preservation of the existing inventory and ordinary corpus.
"""
import csv
import hashlib
import json
import re
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
LIBRARY = HERE.parent
ROOT = HERE.parents[3]


def require(condition, message):
    if not condition:
        raise ValueError(message)


def table(path, key):
    with Path(path).open(encoding="utf-8", newline="") as stream:
        rows = list(csv.DictReader(stream, delimiter="\t", quoting=csv.QUOTE_NONE))
    require(rows, f"empty table {path}")
    index = {}
    for row in rows:
        require(None not in row and all(value != "" for value in row.values()),
                f"{path}: malformed row {row}")
        require(row[key] not in index, f"{path}: duplicate {key} {row[key]}")
        index[row[key]] = row
    return index


def repo(path):
    return ROOT / path


def refs(value):
    return [] if value == "-" else value.split(",")


def validate():
    manifest = json.loads((HERE / "manifest.json").read_text(encoding="utf-8"))
    parent_manifest = json.loads((LIBRARY / "manifest.json").read_text(encoding="utf-8"))
    inventory = table(LIBRARY / "inventory.tsv", "name")

    # The five ordinary entries and the existing acceptance corpus stay fixed.
    require(manifest["ordinary_bootstrap"] == parent_manifest["optional_checker_ordinary"],
            "ordinary bootstrap changed")
    require(manifest["ordinary_bootstrap"] == [
        "Pair::first", "Pair::second", "Byte::of_i32", "Byte::to_i32", "Option::fold"
    ], "five ordinary entries changed")
    require(manifest["duplicate_keys"] == "unspecified", "duplicate-key policy must stay unspecified")
    for path, digest in manifest["baseline_sha256"].items():
        require(repo(path).is_file(), f"missing baseline file {path}")
        require(hashlib.sha256(repo(path).read_bytes()).hexdigest() == digest,
                f"changed baseline file {path}")
    programs = sorted((LIBRARY / "programs").glob("*.glia"))
    aggregate = hashlib.sha256()
    for program in programs:
        aggregate.update(program.name.encode() + b"\0" + program.read_bytes())
    require(len(programs) == manifest["baseline_programs"]["count"], "program count changed")
    require(aggregate.hexdigest() == manifest["baseline_programs"]["sha256"],
            "existing program corpus changed")

    # Pinned operation prelude must match the existing prelude grammar exactly.
    prelude = repo(manifest["prelude"]).read_text(encoding="utf-8")
    operation = re.compile(
        r"^operation ([A-Z]\w*::\w+) : (unit|i32|string|Byte) -> (unit|i32|string|Byte) "
        r"!\{([a-z][a-z0-9]*(?:\([A-Z]\w*\))?(?:,[a-z][a-z0-9]*(?:\([A-Z]\w*\))?)*)\}$"
    )
    operations = []
    for line in prelude.splitlines():
        if not line:
            continue
        match = operation.fullmatch(line)
        require(match is not None, f"prelude syntax: {line}")
        operations.append(match.group(1))
    require(operations == manifest["prelude_operations"], "prelude operations changed")
    require(len(operations) == len(set(operations)), "duplicate prelude operation")

    # Pinned declarations use the exact agreed schemes outside the ordinary five.
    schemes = table(repo(manifest["schemes"]), "name")
    require(list(schemes) == list(manifest["expected_schemes"]), "scheme names changed")
    rows = {"List::map": ("e", "e"), "List::fold": ("e", "e"),
            "Map::get": ("-", "-"), "Map::update": ("e", "e")}
    for name, row in schemes.items():
        require(row["scheme"] == manifest["expected_schemes"][name], f"scheme mismatch {name}")
        require(row["selection"] == "pinned-prelude", f"selection mismatch {name}")
        require(row["callback_row"] == rows[name][0] and row["result_row"] == rows[name][1],
                f"effect-row mismatch {name}")
        require(name in inventory, f"unknown inventory declaration {name}")
        require(row["provider"] == inventory[name]["provider"], f"provider mismatch {name}")
        require(name not in manifest["ordinary_bootstrap"], f"ordinary entry extended: {name}")
        require(row["module"] + "::" + row["member"] == name, f"module/member mismatch {name}")

    blockers = table(repo(manifest["tables"]["blockers"]), "id")
    for row in blockers.values():
        require(row["owner"] and row["state"] and row["dependency"] and row["description"],
                "incomplete blocker")

    checker = table(repo(manifest["tables"]["checker"]), "id")
    executable = table(repo(manifest["tables"]["executable"]), "id")
    installed = table(repo(manifest["tables"]["installed"]), "id")

    fixture_programs = {path.stem for path in (HERE / "programs").glob("*.glia")}
    require(set(checker) == fixture_programs, "checker/program mismatch")
    expected_verdicts = {"checked", "Mismatch", "Conflict", "NotCallable"}
    allowed_symbols = set(inventory) | set(operations) | set(schemes)
    used_schemes = set()
    used_operations = set()

    def map_keys(source):
        blocks = []
        for match in re.finditer(r"\{([^{}]*)\}", source, re.S):
            body = match.group(1)
            if body.strip() and not body.lstrip().startswith('"'):
                continue
            keys = re.findall(r'(?:^|,)\s*"([^"]+)"\s*:', body, re.M)
            if body.strip() and not keys:
                raise ValueError(f"malformed map literal: {match.group(0)}")
            blocks.append(keys)
        return blocks

    for case_id, row in checker.items():
        require(row["expected"] in expected_verdicts, f"{case_id}: bad verdict")
        require(row["status"] in {"blocked", "ready"}, f"{case_id}: bad status")
        if row["status"] == "blocked":
            require(refs(row["blocked_by"]), f"{case_id}: missing blocker")
        else:
            require(row["blocked_by"] == "-", f"{case_id}: ready case has blocker")
        for blocker in refs(row["blocked_by"]):
            require(blocker in blockers, f"{case_id}: unknown blocker {blocker}")
        program = HERE / row["program"]
        require(program.is_file() and program.stem == case_id, f"{case_id}: program path")
        if row["prelude"] != "-":
            require((HERE / row["prelude"]).is_file(), f"{case_id}: missing prelude")
        if row["schemes"] != "-":
            require((HERE / row["schemes"]).is_file(), f"{case_id}: missing schemes")
        source = program.read_text(encoding="utf-8")
        for module, member in re.findall(r"\b([A-Z]\w*)::(\w+)\b", source):
            symbol = f"{module}::{member}"
            require(symbol in allowed_symbols, f"{case_id}: unknown symbol {symbol}")
            if symbol in schemes:
                require(row["schemes"] != "-", f"{case_id}: missing scheme selection")
                used_schemes.add(symbol)
            if symbol in operations:
                require(row["prelude"] != "-", f"{case_id}: missing prelude selection")
                used_operations.add(symbol)
        for keys in map_keys(source):
            require(len(keys) == len(set(keys)), f"{case_id}: duplicate map literal key")
    require(used_schemes == set(schemes), f"unused schemes {set(schemes) - used_schemes}")
    require(used_operations == set(operations),
            f"unused prelude operations {set(operations) - used_operations}")

    positive = {case_id for case_id, row in checker.items() if row["expected"] == "checked"}
    require(set(executable) == positive, "executable/positive mismatch")
    for case_id, row in executable.items():
        require(row["status"] == "blocked", f"{case_id}: executable status must stay blocked")
        for blocker in refs(row["blocked_by"]):
            require(blocker in blockers, f"{case_id}: unknown executable blocker {blocker}")
        require(set(refs(checker[case_id]["blocked_by"])) <= set(refs(row["blocked_by"])),
                f"{case_id}: executable omits checker blocker")
    require(set(installed) == positive, "installed/positive mismatch")
    for case_id, row in installed.items():
        require(row["profile"] == manifest["profile"], f"{case_id}: wrong profile")
        require(row["expected"] == f"same as executable:{case_id}",
                f"{case_id}: installed expectation")
        require(row["status"] == "blocked", f"{case_id}: installed status must stay blocked")
        for blocker in refs(row["blocked_by"]):
            require(blocker in blockers, f"{case_id}: unknown installed blocker {blocker}")
        require(set(refs(executable[case_id]["blocked_by"])) <= set(refs(row["blocked_by"])),
                f"{case_id}: installed omits executable blocker")
        require("installed-library" in refs(row["blocked_by"]),
                f"{case_id}: missing installed-library blocker")

    print(
        f"{manifest['version']}: {len(schemes)} pinned schemes, {len(operations)} prelude operations, "
        f"{len(checker)} checker cases ({len(positive)} checked, {len(checker) - len(positive)} rejected), "
        f"{len(executable)} executable-blocked, {len(installed)} installed-blocked. "
        "Structural checks only; duplicate-key semantics remain unspecified."
    )


if __name__ == "__main__":
    try:
        validate()
    except (ValueError, KeyError, OSError) as exc:
        sys.exit(str(exc))
