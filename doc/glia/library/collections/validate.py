"""Structural checks for the #1101 collections and pipeline acceptance proposal.

This validator does not parse Glia semantics or run any Glia program. It checks
fixture shape, exact pinned schemes, prelude syntax, blocker closure, layer
separation, independent pipeline reference expectations and preservation of the
existing inventory and ordinary corpus.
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


def read_tsv(path):
    with Path(path).open(encoding="utf-8", newline="") as stream:
        rows = list(csv.DictReader(stream, delimiter="\t", quoting=csv.QUOTE_NONE))
    require(rows, f"empty table {path}")
    for row in rows:
        require(None not in row and all(value != "" for value in row.values()),
                f"{path}: malformed row {row}")
    return rows


def table(path, key):
    rows = read_tsv(path)
    index = {}
    for row in rows:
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
    fixtures = manifest["collection_fixtures"]
    collection_programs = sorted((HERE / "programs").glob("*.glia"))
    collection_aggregate = hashlib.sha256()
    for program in collection_programs:
        collection_aggregate.update(program.name.encode() + b"\0" + program.read_bytes())
    require(len(collection_programs) == fixtures["program_count"] == 33,
            "collection fixture count changed")
    require(collection_aggregate.hexdigest() == fixtures["programs_sha256"],
            "collection program bytes changed")
    for path, key in [
        (HERE / "programs/pipe-short-circuit.glia", "pipe_short_circuit_sha256"),
        (HERE / "preludes/collections.prelude", "prelude_sha256"),
        (HERE / "preludes/collections.schemes.tsv", "schemes_sha256"),
    ]:
        require(hashlib.sha256(path.read_bytes()).hexdigest() == fixtures[key],
                f"collection fixture bytes changed {key}")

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
        require(row["owner"] and row["state"] in {"pending", "review", "local", "merged", "blocked"}
                and row["dependency"] and row["description"], "incomplete blocker")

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

    def check_source(case_id, source, prelude_path, schemes_path):
        for module, member in re.findall(r"\b([A-Z]\w*)::(\w+)\b", source):
            symbol = f"{module}::{member}"
            require(symbol in allowed_symbols, f"{case_id}: unknown symbol {symbol}")
            if symbol in schemes:
                require(schemes_path != "-", f"{case_id}: missing scheme selection")
                used_schemes.add(symbol)
            if symbol in operations:
                require(prelude_path != "-", f"{case_id}: missing prelude selection")
                used_operations.add(symbol)
        for keys in map_keys(source):
            require(len(keys) == len(set(keys)), f"{case_id}: duplicate map literal key")

    # Checker table: historical 32/33 record distinguished from composition 33/33.
    checker_qualification = manifest["qualifications"]["checker"]
    historical = checker_qualification["historical"]
    composition = checker_qualification["composition"]
    require(historical["applied"] == 32 and historical["blocked"] == ["pipe-short-circuit"],
            "historical checker result changed")
    require(historical["outcomes"] == {
        "checked": 17, "Mismatch": 11, "Conflict": 3, "NotCallable": 1
    }, "historical outcomes changed")
    require(historical["cases"] == 33 and historical["runs"] == 64,
            "historical counts changed")
    require(composition["cases"] == 33 and composition["applied"] == 33
            and composition["blocked"] == [] and composition["runs"] == 66,
            "composition counts changed")
    require(composition["outcomes"] == {
        "checked": 18, "Mismatch": 11, "Conflict": 3, "NotCallable": 1
    }, "composition outcomes changed")
    require(composition["checkpoint"] == "cf5e90f33e88ef204aace5a907bcf4331c4a5f8c",
            "short-circuit checkpoint changed")
    require(composition["pipe_short_circuit"]["expected"] == "checked"
            and composition["pipe_short_circuit"]["sha256"]
            == fixtures["pipe_short_circuit_sha256"],
            "pipe-short-circuit fixture qualification changed")
    locally_qualified = []
    blocked_checker = []
    outcomes = {}
    for case_id, row in checker.items():
        require(row["expected"] in expected_verdicts, f"{case_id}: bad verdict")
        require(row["status"] in {"locally-qualified", "blocked"}, f"{case_id}: bad status")
        if row["status"] == "blocked":
            require(refs(row["blocked_by"]), f"{case_id}: missing blocker")
            blocked_checker.append(case_id)
        else:
            require(row["blocked_by"] == "-", f"{case_id}: qualified case has blocker")
            locally_qualified.append(case_id)
            outcomes[row["expected"]] = outcomes.get(row["expected"], 0) + 1
        for blocker in refs(row["blocked_by"]):
            require(blocker in blockers, f"{case_id}: unknown blocker {blocker}")
        program = HERE / row["program"]
        require(program.is_file() and program.stem == case_id, f"{case_id}: program path")
        if row["prelude"] != "-":
            require((HERE / row["prelude"]).is_file(), f"{case_id}: missing prelude")
        if row["schemes"] != "-":
            require((HERE / row["schemes"]).is_file(), f"{case_id}: missing schemes")
        check_source(case_id, program.read_text(encoding="utf-8"), row["prelude"], row["schemes"])

    require(len(checker) == composition["cases"] == 33, "checker case count changed")
    require(len(locally_qualified) == composition["applied"] == 33,
            "composition checker count mismatch")
    require(blocked_checker == composition["blocked"] == [],
            "composition blocked checker cases changed")
    require(checker["pipe-short-circuit"]["expected"] == "checked"
            and checker["pipe-short-circuit"]["status"] == "locally-qualified"
            and checker["pipe-short-circuit"]["blocked_by"] == "-",
            "pipe-short-circuit must be qualified in the composition")
    require(outcomes == composition["outcomes"], "checker outcome counts changed")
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

    # Pipeline corpus: four reusable probes and independently derived matrix.
    pipeline = manifest["pipeline"]
    pipeline_dir = HERE / "pipeline"
    probes = pipeline["probes"]
    controls = pipeline["controls"]
    require(list(probes) == [
        "pipe-scalar", "pipe-string", "pipe-effects", "pipe-string-effects"
    ], "pipeline probe set changed")
    require(list(controls) == [
        "pipe-scalar-reversed", "pipe-string-empty"
    ], "pipeline control set changed")
    require(pipeline["failure_matrix"] == [
        "pipe-scalar", "pipe-string", "pipe-effects", "pipe-string-effects",
        "pipe-scalar-reversed"
    ], "failure matrix set changed")
    hex_pat = re.compile(r"^[0-9a-f]+$")
    for name, item in {**probes, **controls}.items():
        source_path = repo(item["program"])
        require(source_path.is_file(), f"{name}: missing pipeline source")
        require(hashlib.sha256(source_path.read_bytes()).hexdigest() == item["sha256"],
                f"{name}: pipeline source digest changed")
        if item.get("empty_ranges"):
            require(name == "pipe-string-empty" and item["empty_ranges"] == 1
                    and item["segments_hex"] == [], f"{name}: empty control shape")
        else:
            require(item["segments_hex"], f"{name}: empty segments")
            for segment in item["segments_hex"]:
                require(len(segment) % 2 == 0 and hex_pat.fullmatch(segment),
                        f"{name}: invalid segment hex {segment}")
        require(item["events"], f"{name}: missing events")
        check_source(name, source_path.read_text(encoding="utf-8"), "-", "-")

    reference_header = [
        "probe", "injection", "outcome", "stdout_hex", "ranges_hex",
        "attempts", "flushes", "events"
    ]
    reference = read_tsv(repo(pipeline["tables"]["reference"]))
    require(list(reference[0].keys()) == reference_header, "reference header changed")
    expected_reference = []

    def joined(parts, separator=""):
        return separator.join(parts) if parts else "-"

    for name, probe in probes.items():
        segments = probe["segments_hex"]
        expected_reference.append({
            "probe": name, "injection": "-", "outcome": "ok",
            "stdout_hex": joined(segments), "ranges_hex": joined(segments, "|"),
            "attempts": str(len(segments)), "flushes": str(len(segments)),
            "events": probe["events"],
        })
    for name, control in controls.items():
        if control.get("empty_ranges"):
            expected_reference.append({
                "probe": name, "injection": "-", "outcome": "ok",
                "stdout_hex": "-", "ranges_hex": "empty",
                "attempts": "-", "flushes": "-", "events": control["events"],
            })
        else:
            segments = control["segments_hex"]
            expected_reference.append({
                "probe": name, "injection": "-", "outcome": "ok",
                "stdout_hex": joined(segments), "ranges_hex": joined(segments, "|"),
                "attempts": str(len(segments)), "flushes": str(len(segments)),
                "events": control["events"],
            })
    for matrix_probe in pipeline["failure_matrix"]:
        segments = (probes.get(matrix_probe) or controls[matrix_probe])["segments_hex"]
        for n in range(1, len(segments) + 1):
            expected_reference.append({
                "probe": matrix_probe, "injection": f"FailTransfer({n})", "outcome": "Failure",
                "stdout_hex": joined(segments[:n - 1]),
                "ranges_hex": joined(segments[:n - 1], "|"),
                "attempts": str(n), "flushes": str(n - 1), "events": "-",
            })
            expected_reference.append({
                "probe": matrix_probe, "injection": f"FailCompletion({n})", "outcome": "Failure",
                "stdout_hex": joined(segments[:n]),
                "ranges_hex": joined(segments[:n], "|"),
                "attempts": str(n), "flushes": str(n), "events": "-",
            })
    require(reference == expected_reference, "pipeline reference matrix mismatch")

    order = list(probes) + list(controls)
    pipeline_checker = table(repo(pipeline["tables"]["checker"]), "probe")
    require(list(pipeline_checker) == order, "pipeline checker probe set mismatch")
    for name, row in pipeline_checker.items():
        require(row["program"] == f"programs/{name}.glia", f"{name}: pipeline checker path")
        require(row["expected"] == "checked", f"{name}: pipeline checker verdict")
        require(row["status"] == "locally-qualified", f"{name}: pipeline checker status")
        require(row["commit"] == composition["merge_commit"], f"{name}: checker commit")
        require(row["observation"], f"{name}: missing checker observation")

    execution_qualification = manifest["qualifications"]["execution"]
    expected_execution = {
        "pipe-scalar": "Generated component stdout 42; ranges 42; full 2-row FailTransfer/FailCompletion matrix qualified.",
        "pipe-string": "Generated component stdout 2f646f6373; ranges 2f646f6373; full 2-row FailTransfer/FailCompletion matrix qualified.",
        "pipe-effects": "Generated component stdout 494161426216; ranges 49|41|61|42|62|16; full 12-row FailTransfer/FailCompletion matrix qualified.",
        "pipe-string-effects": "Generated component stdout 49432f646f6373; ranges 49|43|2f646f6373; full 6-row FailTransfer/FailCompletion matrix qualified.",
        "pipe-scalar-reversed": "Generated component stdout 41; ranges 41; full 2-row FailTransfer/FailCompletion matrix qualified.",
        "pipe-string-empty": "Generated component stdout empty; one empty range; inline empty-string control qualified.",
    }
    pipeline_execution = table(repo(pipeline["tables"]["execution"]), "probe")
    require(list(pipeline_execution) == order, "pipeline execution probe set mismatch")
    for name, row in pipeline_execution.items():
        require(row["program"] == f"programs/{name}.glia", f"{name}: pipeline execution path")
        require(row["status"] == "locally-qualified", f"{name}: execution status")
        require(row["commit"] == execution_qualification["commit"], f"{name}: execution commit")
        require(row["harness"] == "tests/glia/emission/pipe.rs (Belmopan-owned)",
                f"{name}: harness ownership")
        require(row["observation"] == expected_execution[name], f"{name}: execution observation")

    pipeline_installed = table(repo(pipeline["tables"]["installed"]), "probe")
    require(list(pipeline_installed) == order, "pipeline installed probe set mismatch")
    for name, row in pipeline_installed.items():
        require(row["profile"] == manifest["profile"], f"{name}: pipeline installed profile")
        require(row["expected"] == f"same as reference:{name}", f"{name}: installed expectation")
        require(row["status"] == "blocked", f"{name}: pipeline installed status")
        for blocker in refs(row["blocked_by"]):
            require(blocker in blockers, f"{name}: unknown installed blocker {blocker}")
        for required in ("installed-library", "forward-application", "pipe-lowering"):
            require(required in refs(row["blocked_by"]),
                    f"{name}: missing installed blocker {required}")
        require(row["observation"], f"{name}: missing installed observation")

    print(
        f"{manifest['version']}: {len(schemes)} pinned schemes, {len(operations)} prelude operations, "
        f"{len(checker)} checker cases ({len(locally_qualified)} composition-qualified, "
        f"historical {historical['applied']}/{historical['cases']}), "
        f"{len(executable)} executable-blocked, {len(installed)} installed-blocked; "
        f"{len(probes)} pipeline probes and {len(controls)} controls with {len(reference)} reference rows "
        f"({len(pipeline_execution)} execution-qualified, {len(pipeline_installed)} installed-blocked). "
        "Structural and reference checks only; duplicate-key semantics remain unspecified."
    )


if __name__ == "__main__":
    try:
        validate()
    except (ValueError, KeyError, OSError) as exc:
        sys.exit(str(exc))
