"""Offline qualification evidence only. Missing observations cannot authorize reuse."""

import json
import os
import re


def check(ok, reason):
    if not ok:
        raise ValueError(reason)


def unique(items):
    result = dict(items)
    check(len(result) == len(items), "duplicate field")
    return result


def observe(console, instance, status, wall):
    lines = [line for line in console.splitlines() if b"ww-exit " in line]
    check(
        len(lines) == 1 and lines[0].startswith(b"ww-exit "),
        "missing, interleaved or duplicate exit",
    )
    raw = lines[0][8:]
    check(len(raw) <= 4096, "oversized")
    r = json.loads(raw, object_pairs_hook=unique)
    check(
        r["version"] == 1
        and r["instance"] == instance
        and re.fullmatch("[0-9a-f]{64}", instance),
        "wrong identity",
    )
    check(r.get("cleanup_verified") is True, "missing or unverified cleanup")
    t = r["trace"]
    e = t["exit"]
    check(t["wall_ms"] == wall and 0 <= e["at_us"] <= r["before_delete_us"], "timing")
    raw = e["raw"]
    check(
        0 <= raw <= 65535 and (os.WIFSIGNALED(raw) or os.WIFEXITED(raw)), "wait status"
    )
    sig = os.WTERMSIG(raw) if os.WIFSIGNALED(raw) else None
    code = None if sig else os.WEXITSTATUS(raw)
    check(
        (code, sig) == (e["code"], e["signal"])
        and status == (128 + sig if sig else code),
        "status mismatch",
    )

    def count(s):
        (value,) = re.findall(r"^oom_kill (\d+)$", s["events_local"], re.M)
        return int(value)

    delta = count(r["before_delete"]) - count(t["admission"])
    check(delta >= 0, "counter regression")
    k = t["first_kill"]
    trigger = k["trigger"] if k else None
    if t["selected"] == "deadline":
        check(
            t["deadline_fired_us"] == t["selected_us"]
            and t["deadline_fired_us"] >= wall * 1000,
            "early deadline",
        )
    return dict(
        instance=instance,
        pid=r["pid"],
        cleanup_verified=True,
        raw=raw,
        code=code,
        signal=sig,
        branch=t["selected"],
        first_request=trigger,
        first_request_ok=k["result"]["ok"] if k else None,
        exit_us=e["at_us"],
        request_us=k["at_us"] if k else None,
        after_reap=t["after_reap"],
        deadline_us=t["deadline_fired_us"],
        local_oom_kill_delta=delta,
        peak=r["before_delete"]["peak"],
    )
