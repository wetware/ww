"""Check the candidate catalogue and fixture references without executing Glia."""
import csv
import json
import re
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]


def require(condition, message):
    if not condition:
        raise ValueError(message)


def table(name, key):
    with (HERE / name).open(encoding="utf-8", newline="") as stream:
        rows = list(csv.DictReader(stream, delimiter="\t", quoting=csv.QUOTE_NONE))
    index = {}
    for row in rows:
        require(None not in row and all(row.values()), f"{name}: malformed row {row}")
        require(row[key] not in index, f"{name}: duplicate {row[key]}")
        index[row[key]] = row
    require(index, f"empty table {name}")
    return index


def refs(value):
    return [] if value == "-" else value.split(",")


def dependencies(gates):
    resolved = {}

    def visit(key, path):
        require(key in gates, f"unknown gate {key}")
        require(key not in path, "gate cycle " + " -> ".join(path + [key]))
        if key not in resolved:
            required = {key}
            for dep in refs(gates[key]["requires"]):
                required.update(visit(dep, path + [key]))
            resolved[key] = required
        return resolved[key]

    for gate in gates:
        visit(gate, [])
    return resolved


def validate():
    manifest = json.loads((HERE / "manifest.json").read_text(encoding="utf-8"))
    gates = dependencies(table("gates.tsv", "id"))
    inventory = table("inventory.tsv", "name")
    cases = table("cases.tsv", "id")
    sources = {p.stem: p for p in (HERE / "programs").glob("*.glia")}
    for name, path in manifest["existing_sources"].items():
        require(name not in sources, f"duplicated upstream fixture {name}")
        sources[name] = REPO / path
    require(sources.keys() == cases.keys(), f"unpaired examples {sources.keys() ^ cases.keys()}")

    for group, since in (("ops2", "ops2"), ("ordinary3", "ordinary3"),
                         ("ops4_additions", "ops4")):
        actual = {name for name, row in inventory.items()
                  if "::" in name and row["since"] == since}
        require(actual == set(manifest[group]), f"bootstrap mismatch in {group}")
    ordinary = {name for name, row in inventory.items()
                if row["visibility"] in {"ordinary", "optional checker"}}
    require(ordinary == set(manifest["optional_checker_ordinary"]), "checker inventory mismatch")
    for name, entry in inventory.items():
        require(entry["gate"] in gates and entry["probe"] in cases, f"missing reference for {name}")
        require(entry["shell"] in {"?", "scalar", "pending"}, f"unreviewed shell claim for {name}")
        require(entry["browser"] == "?", f"unreviewed browser claim for {name}")
        if entry["since"] == "pending":
            require(entry["command"] == entry["shell"] == "pending", f"unreviewed claim for {name}")

    for name, row in cases.items():
        parts = refs(row["prepend in order"]) + [name]
        require(len(parts) == len(set(parts)), f"duplicate fragment in {name}")
        needed = set()
        for i, part in enumerate(parts):
            require(part in cases, f"{name}: unknown fragment {part}")
            fragment = cases[part]
            require(set(refs(fragment["prepend in order"])) <= set(parts[:i]),
                    f"{name}: missing prerequisite for {part}")
            for gate in [fragment["gate"], *refs(fragment["additional gates"])]:
                require(gate in gates, f"{part}: unknown gate {gate}")
                needed.update(gates[gate])
        source = "\n".join(sources[part].read_text(encoding="utf-8") for part in parts)
        require(source.strip(), f"{name}: empty source")
        require(row["mode"] in {"command", "definitions", "phrases", "reject"}, f"{name}: mode")
        if row["mode"] == "command":
            require("let main ()" in source, f"{name}: missing entry")
        # These fixtures use single-segment qualified names. This is a spelling
        # check only. The frontend owns parsing, binding and effect checks.
        for symbol in set(re.findall(r"\b[A-Z]\w*::\w+", source)):
            require(symbol in inventory, f"{name}: unknown candidate {symbol}")
            require(inventory[symbol]["gate"] in needed, f"{name}: missing gate for {symbol}")

    # Preserve the non-text octets, mixed endings and missing final LF on checkout.
    for name, data in {
        "filter.txt": "error é\r\nignore\nlast error".encode(),
        "words.bin": b"a\vb c\td",
        "octets.bin": bytes.fromhex("00 ff 41 00"),
    }.items():
        require((HERE / "data" / name).read_bytes() == data, f"changed fixture {name}")
    print(f"{manifest['version']}: {len(inventory)} entries, {len(gates)} gates, "
          f"{len(cases)} cases. Structural checks only.")


if __name__ == "__main__":
    try:
        validate()
    except (ValueError, KeyError, OSError) as exc:
        sys.exit(str(exc))
