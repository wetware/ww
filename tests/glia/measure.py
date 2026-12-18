"""Run both graph probes from the repository root and write paired results as CSV.

Use the P3 prerequisites in doc/glia/parser.md. The ordinary Cell test also
runs the existing parser and effect controls. No previous logs are consumed.
"""

import csv
import hashlib
from pathlib import Path
import re
import subprocess
import sys


CASES = (
    "residual", "purity", "neutral", "input", "pins",
    "private12", "private24", "unary256", "unary512", "unary1024",
)
PLANNING_CASES = (
    "mixed256", "mixed512", "mixed1024", "capture256", "capture512",
    "late256", "fixed512", "pinned256", "nested256",
)
MODES = "ABCDEHIJ"


def run(*command):
    result = subprocess.run(command, text=True, stdout=subprocess.PIPE)
    if result.returncode:
        print(result.stdout, file=sys.stderr)
        result.check_returncode()
    return result.stdout


def counters(fields):
    return {key: int(value) for key, value in (pair.split("=") for pair in fields.split(","))}


def pair(native, cell, component):
    digest = hashlib.sha256(component).hexdigest()
    rows = {}
    for case, mode, graph, logical, outcome in re.findall(
        r"matrix (\S+) (\w) (\S+) (\S+) (\w+)$", native, re.MULTILINE
    ):
        key = case.lower().replace("(", "").replace(")", ""), mode
        if key in rows:
            raise ValueError(f"duplicate native result for {key}")
        rows[key] = counters(graph), counters(logical), outcome

    results = {}
    # The Cell prints graph counters and retained bytes. The host prints
    # the fixture name again, entry mode, input bytes and runtime metrics.
    for case, graph, mode, fuel, pages, peak, outcome in re.findall(
        rf"^(\w+) (work=\S+)\n\1,([{MODES}]),\d+,(\d+),(\d+),(\d+),(\w+)$",
        cell, re.MULTILINE,
    ):
        key = case, mode
        if key in results:
            raise ValueError(f"duplicate Cell result for {key}")
        expected, logical, verdict = rows.pop(key)
        actual = counters(graph)
        retained = actual.pop("retained")
        if (expected, verdict) != (actual, outcome):
            raise ValueError(f"{key}: native {expected} {verdict} vs Cell {actual} {outcome}")
        results[key] = dict(
            case=case, mode=mode, outcome=outcome, **expected, **logical,
            cell_fuel_lower_bound=fuel, cell_pages=pages, cell_peak=peak,
            cell_retained=retained, component_bytes=len(component), component_sha256=digest,
        )

    keys = [(case, mode) for case in CASES for mode in MODES]
    keys.extend((case, mode) for case in PLANNING_CASES for mode in "IJ")
    if rows or set(results) != set(keys):
        raise ValueError(f"unpaired results {list(rows)}, unexpected or missing {set(results) ^ set(keys)}")
    # Declined candidates may incur eligibility work but must preserve
    # the previous policy's graph and replay.
    stable = (
        "outcome", "depth", "rows", "eq", "uses", "physical_unions", "replay_work",
        "logical", "obligations", "logical_pins", "calls", "failed_call",
    )
    for previous, mode, eligible in (("E", "H", "purity"), ("H", "I", "pins")):
        for case in CASES:
            if case == eligible:
                continue
            for field in stable:
                if results[case, previous][field] != results[case, mode][field]:
                    raise ValueError(f"{case}: mode {mode} changed {field} outside {eligible}")

    # I and J differ only in capture discovery. Check every replay counter
    # including failed optimization attempts, even on mixed workloads.
    variable = {
        "mode", "work", "planning", "planning_types", "planning_rows", "scratch",
        "older_work", "fallback_work", "guard_attempts", "guard_fallbacks",
        "guard_work", "guard_declined_work", "peak", "retained", "cell_peak",
        "cell_retained", "cell_fuel_lower_bound", "cell_pages",
    }
    for case in CASES + PLANNING_CASES:
        full, guarded = results[case, "I"], results[case, "J"]
        for field in full.keys() - variable:
            if full[field] != guarded[field]:
                raise ValueError(f"{case}: guarded planning changed {field}")
        if guarded["guard_attempts"] == guarded["guard_fallbacks"]:
            if guarded["work"] != full["work"] + guarded["guard_work"]:
                raise ValueError(f"{case}: fallback did not charge exactly the guard overhead")

    # On independent definitions the guarded share of the full cost must
    # decrease with each doubling. Do not prescribe absolute work budgets.
    for field in ("planning", "scratch", "work"):
        previous = 1, 1
        for case in ("unary256", "unary512", "unary1024"):
            full, guarded = results[case, "I"][field], results[case, "J"][field]
            if guarded * previous[1] >= full * previous[0]:
                raise ValueError(f"{case}: no relative improvement in {field}")
            previous = guarded, full
    return [results[key] for key in keys]


def main():
    native = run(
        "cargo", "test", "--locked", "-p", "glia-frontend", "--test",
        "factoring_metrics", "--", "--nocapture", "--test-threads=1",
    )
    cell = run("make", "test-glia-parser")
    results = pair(native, cell, Path("target/glia/parser.wasm").read_bytes())
    writer = csv.DictWriter(sys.stdout, fieldnames=results[0], lineterminator="\n")
    writer.writeheader()
    writer.writerows(results)


if __name__ == "__main__":
    main()
