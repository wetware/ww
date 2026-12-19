"""Measure both retention policies. Run from the root with doc/glia/parser.md prerequisites.

Each command starts a fresh ordinary Cell. Empty counters indicate that a resource
limit prevented publication of the analysis. Peaks count requested bytes. The
Cell also owns the input buffer, while the native meter starts after generation.
"""

import csv
from pathlib import Path
import re
import sys

sys.dont_write_bytecode = True
from measure import counters, run


def check_policies(rows):
    for (case, mode), result in rows.items():
        if result["outcome"] != "ok":
            continue
        plain = case.startswith("plain")
        selective = mode in "NW"
        if bool(result["eligibility"]) != (selective and not plain):
            raise ValueError(f"{case} {mode}: unexpected eligibility charge")
        wraps = case.startswith(("isolated", "connected", "full"))
        depth = int(re.search(r"\d+$", case)[0])
        folded = 2 * depth if plain or (selective and wraps) else 0
        if result["folded"] != folded:
            raise ValueError(f"{case} {mode}: expected {folded} folded joins")
        # Each retained wrapper copies its predecessor and adds two unions.
        # A terminal application copies the final chain once more.
        if plain:
            expected_rows = 1
        elif wraps:
            terminal = case.startswith("connected")
            expected_rows = 4 if terminal else 3
            if not selective:
                expected_rows += depth * (depth + 1 + 2 * terminal)
        elif case.startswith("library"):
            expected_rows = 3 * depth + 1
        else:
            expected_rows = rows[case, "V"]["rows"]
        if result["rows"] != expected_rows:
            raise ValueError(f"{case} {mode}: expected {expected_rows} physical rows")
        if selective and not wraps:
            reference = rows[case, "V"]
            for field in ("rows", "joins", "planning", "fallbacks", "replay"):
                if result[field] != reference[field]:
                    raise ValueError(f"{case}: changed {field} without a rewrite")
            if result["work"] != reference["work"] + result["eligibility"]:
                raise ValueError(f"{case}: incorrect charge without a rewrite")


def main():
    native = run(
        "cargo", "test", "--locked", "-p", "glia-frontend", "--test",
        "retention_metrics", "--", "--ignored", "--nocapture",
    )
    cell = run("make", "test-glia-parser", "GLIA_MEASURE_RETENTION=1")
    component = Path("target/glia/parser.wasm").stat().st_size
    rows = {}
    for case, mode, size, fields, peak, verdict in re.findall(
        r"retention (\w+) (\w) (\d+) (work=\S+) (\d+) (\w+)$", native, re.MULTILINE,
    ):
        key = case, mode
        if key in rows:
            raise ValueError(f"duplicate native result for {key}")
        rows[key] = size, fields, peak, verdict

    results = {}
    for case, fields, mode, size, fuel, pages, peak, verdict in re.findall(
        r"^(\w+) (work=\S+)\n\1,([MNVW]),(\d+),(\d+),(\d+),(\d+),(\w+)$", cell, re.MULTILINE,
    ):
        length, expected, native_peak, outcome = rows.pop((case, mode))
        if (length, expected, outcome) != (size, fields, verdict):
            raise ValueError(f"{case} {mode}: native {expected} {outcome} vs Cell {fields} {verdict}")
        results[case, mode] = dict(
            case=case, mode=mode, bytes=size, outcome=verdict, **counters(fields),
            native_peak=native_peak, cell_peak=peak, cell_pages=pages,
            cell_fuel_lower_bound=fuel, component_bytes=component,
        )
    if rows or len(results) != 56:
        raise ValueError(f"{len(results)} paired records, missing {list(rows)}")
    check_policies(results)
    writer = csv.DictWriter(sys.stdout, fieldnames=results["plain8", "V"], lineterminator="\n")
    writer.writeheader()
    writer.writerows(results.values())


if __name__ == "__main__":
    main()
