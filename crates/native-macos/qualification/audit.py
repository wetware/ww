"""Correlate the trusted test driver, relay and raw guest console after teardown."""

import json
import re

from diagnostics import check, observe

DENIALS = {"wrong-user", "wrong-args", "wrong-image", "withheld"}
LOSS = {"caller-gone", "forced-io"}
ALPINE = (b"520", b"{(0, 0), (0, 42)}", b"0", b"0")
RUST_BOOKWORM = (
    b"27841",
    b"{(0, 0), (0, 4), (0, 8), (0, 42), (0, 43), (0, 50), (0, 101), (42, 0)}",
    b"16",
    b"5",
)


def ownership(case, console):
    records = re.findall(
        rb"^verified snapshot paths=(\d+) owners=(\{[^\r\n]*\}) setid=(\d+) hardlink_groups=(\d+)\r?$",
        console,
        re.M,
    )
    expected = RUST_BOOKWORM if case in {"cargo", "authority"} else ALPINE
    attempts = int(case not in DENIALS) + int(case == "clean-refusal")
    check(records == [expected] * attempts, "ownership parity")


def correlate(case, host, console, revision):
    check(host.count("Host revision=" + revision + "\n") == 1, "Host revision")
    check(host.count("native_cell_linux_supervisor ... ok") == 1, "Host test")
    check("test result: ok. 1 passed; 0 failed" in host, "Host assertions")
    active = int(case not in DENIALS)
    refused = int(case == "clean-refusal")
    status = (
        23
        if case in {"exit", "clean-refusal"}
        else 0
        if case in {"cargo", "authority", "isolation-a", "isolation-b"}
        else 137
    )
    result = f"Some({status})" if active else "None"
    label = "".join(part.title() for part in case.split("-"))
    lines = [x for x in host.splitlines() if x.startswith("Host reservation")]
    check(
        lines
        == [
            f"Host reservation case={label} Events {{ dispatches: {active + refused}, refusals: {refused}, waits: {active}, exit: {result}, closed: true }}"
        ],
        "reservation",
    )
    ids = re.findall(r"^instance=\[([0-9a-f, ]+)\]$", host, re.M)
    check(len(ids) == active, "instance count")
    census = [
        list(map(int, x))
        for x in re.findall(
            rb"^ww-observe processes=(\d+) cgroups=(\d+) mounts=(\d+) state=(\d+)\r?$",
            console,
            re.M,
        )
    ]
    check(census and not any(census[-1]), "missing zero final census")
    check(
        any(all(x) for x in census) if active else not any(any(x) for x in census),
        "independent activity",
    )
    check(
        not re.search(rb"panic|out of memory|archive rejected|oom-kill", console, re.I),
        "guest failure",
    )
    if not active:
        check(b"ww-exit " not in console, "unexpected diagnostic")
        check(b"verified snapshot" not in console, "unexpected snapshot")
        return None
    ownership(case, console)
    wall = (
        90000
        if case in {"cargo", "authority"}
        else 1000
        if case == "timeout"
        else 10000
    )
    record = observe(console, ids[0].replace(", ", ""), status, wall)
    check(record["local_oom_kill_delta"] == 0, "OOM kill")
    if status == 137:
        trigger = "deadline" if case == "timeout" else "explicit"
        check(
            record["signal"] == 9
            and record["first_request"] == trigger
            and record["first_request_ok"],
            "unconfirmed kill",
        )
        check(
            record["branch"] == ("deadline" if case == "timeout" else "requested"),
            "termination branch",
        )
        check(0 <= record["request_us"] <= record["exit_us"], "kill timing")
    else:
        check(
            record["code"] == status and record["first_request"] is None, "normal exit"
        )
    if case == "authority":
        cold = "0c67130c26d1aa056a7575be2265c7597849543fbaa17e3d0545846fe00ac608"
        edited = "8cf3203dea3b9cf2327e01d823563fb5aa88ed1375336902cda46d62d8b09218"
        check(
            re.findall(r"^(\S+)  \.\./target/debug/deps/authority-", host, re.M)
            == [cold, cold, edited],
            "reference executables",
        )
        check(
            "AUTHORITY PASS" in host
            and re.findall(r"^test result: ok\. (\d+) passed; 0 failed", host, re.M)
            == ["65", "65", "66", "1"],
            "authority tests",
        )
    return record


def audit(folder):
    stage = json.loads((folder / "staging.json").read_text())
    case = stage["case"]
    path = folder / "session"
    result = json.loads((path / "result.json").read_text())
    guard = json.loads((folder / "guard.json").read_text())
    check(
        result["qualified"]
        and result["helper_released"]
        and result["baseline"] == result["final_helpers"],
        "transport or helper",
    )
    check(
        not guard["stop_reason"]
        and guard["worker_exit"] == 0
        and guard["pids"]
        == [result[k + "_pid"] for k in ("helper", "launcher", "host")],
        "outer guard",
    )
    record = correlate(
        case,
        (path / "host.log").read_text(),
        (path / "guest.log").read_bytes(),
        stage["profile"]["revision"],
    )
    outcome = dict(
        case=case,
        termination=record,
        helper=result["helper_pid"],
        lifecycle="HOLD" if case in LOSS else "observed",
    )
    (folder / "correlation.json").write_text(json.dumps(outcome, indent=2) + "\n")
    print(outcome)
