"""Check the Glia source inventory and observations without evaluating Glia."""

import json
from pathlib import Path
import sys


ROOT = Path(__file__).resolve().parent
ORACLES = {"runs", "calls", "reject", "shell", "control", "scenarios", "judgments"}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def text(value):
    return isinstance(value, str) and bool(value.strip())


def texts(values):
    return isinstance(values, list) and bool(values) and all(map(text, values))


def records(values):
    return isinstance(values, list) and bool(values) and all(isinstance(v, dict) for v in values)


def check_diagnostic(diagnostic, source):
    require(isinstance(diagnostic, dict) and set(diagnostic) == {"reason", "span_near"},
            "diagnostic requires reason and span_near")
    anchor = diagnostic["span_near"]
    require(text(anchor) and anchor in source, f"missing diagnostic source anchor {anchor!r}")
    require(text(diagnostic["reason"]), "missing diagnostic reason")


def check_case(case, source):
    fields = set(case) - {"source"}
    require(fields and fields <= ORACLES, f"invalid oracle fields {fields}")
    if "reject" in fields:
        require(fields == {"reject"}, "rejected program has a successful oracle")
        check_diagnostic(case["reject"], source)
    if "judgments" in fields:
        require(texts(case["judgments"]), "judgments must name type or effect properties")
    for field in fields & {"runs", "calls", "shell", "scenarios"}:
        require(records(case[field]), f"{field} must contain observation records")
    for run in case.get("runs", []):
        require(set(run) == {"stdin", "stdout", "exit"}, "invalid command run")
        require(isinstance(run["stdin"], str) and isinstance(run["stdout"], str),
                "stdin and stdout must specify exact strings")
        require(type(run["exit"]) is int, "exit must be a numeric status")
    for call in case.get("calls", []):
        require(set(call) in ({"call", "result"}, {"call", "result", "events"}), "invalid call")
        require(text(call["call"]) and text(call["result"]), "missing call or result")
        events = call.get("events", [])
        require(isinstance(events, list) and all(map(text, events)), "invalid event list")
    for scenario in case.get("scenarios", []):
        require(set(scenario) == {"given", "steps", "expect"}, "invalid scenario fields")
        require(text(scenario["given"]) and texts(scenario["steps"]) and texts(scenario["expect"]),
                "scenario requires setup, steps and expected observations")
    if "control" in fields:
        control = case["control"]
        require(isinstance(control, dict) and set(control) == {"constraint", "examples", "forbidden_stdout"},
                "invalid continuation control")
        require(text(control["constraint"]) and texts(control["examples"]) and text(control["forbidden_stdout"]),
                "control requires a constraint, example outcomes and forbidden output")
    if "shell" in fields:
        lines = source.splitlines()
        steps = case["shell"]
        require([step.get("line") for step in steps] == list(range(1, len(lines) + 1)),
                "shell must cover each source line exactly once, in order")
        for step in steps:
            require(set(step) <= {"line", "expect", "reject", "session", "spawns"}, "unknown shell field")
            require(("expect" in step) != ("reject" in step), "shell phrase needs one outcome")
            if "reject" in step:
                check_diagnostic(step["reject"], lines[step["line"] - 1])
            else:
                require(text(step["expect"]), "empty shell outcome")
            require(text(step.get("session", "default")), "invalid shell session")
            count = step.get("spawns", 0)
            require(type(count) is int and count >= 0, "invalid cumulative spawn count")


def validate():
    inventory = {p.relative_to(ROOT).as_posix() for p in ROOT.rglob("*.glia")}
    manifest = json.loads((ROOT / "cases.json").read_text(encoding="utf-8"))
    require(records(manifest), "manifest must contain cases")
    seen = set()
    for case in manifest:
        name = case.get("source")
        require(text(name) and name in inventory, f"unknown source {name!r}")
        require(name not in seen, f"duplicate source {name}")
        seen.add(name)
        source = (ROOT / name).read_text(encoding="utf-8")
        try:
            require(text(source), "empty source")
            check_case(case, source)
        except ValueError as error:
            raise ValueError(f"{name}: {error}") from error
    require(inventory == seen, f"source missing from manifest: {sorted(inventory - seen)}")
    print(f"Validated {len(seen)} Glia source fixtures and their manifest. No Glia source executed.")


if __name__ == "__main__":
    try:
        validate()
    except (ValueError, OSError) as error:
        sys.exit(str(error))
