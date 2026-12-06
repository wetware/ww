"""Compare both resolved dependency graphs with reviewed upstream source evidence."""
import argparse
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import tomllib

FORK = "https://github.com/wetware/wasmtime"
UPSTREAM = "https://github.com/bytecodealliance/wasmtime"
CORE = {"wasmtime", "wasmtime-wasi", "wasmtime-wasi-io", "cranelift-codegen"}
PREFIXES = ("wasmtime-", "cranelift-", "winch-", "pulley-")


def oid(value):
    if not re.fullmatch("[0-9a-f]{40}", value):
        raise ValueError(f"expected full Git object ID, got {value!r}")
    return value


def read_locks(root):
    locks = []
    pins = set()
    for path in (root / "Cargo.lock", root / "fuzz/Cargo.lock"):
        with path.open("rb") as stream:
            packages = tomllib.load(stream)["package"]
        locks.append(packages)
        names = set()
        for pkg in packages:
            name = pkg["name"]
            source = pkg.get("source", "")
            if name != "wasmtime" and not name.startswith(PREFIXES) and FORK not in source:
                continue
            match = re.fullmatch(r"git\+" + re.escape(FORK) + r"\?rev=([0-9a-f]{40})#\1", source)
            if not match:
                raise ValueError(f"{path}: unexpected {name} source {source!r}")
            names.add(name)
            pins.add(match[1])
        if CORE - names or len(pins) != 1:
            raise ValueError(f"{path}: missing {sorted(CORE - names)}, resolved revisions {sorted(pins)}")
        print(f"{path}: {len(names)} packages at {next(iter(pins))}")
    return pins.pop(), locks


def git(repo, *args):
    return subprocess.check_output(["git", "--no-replace-objects", "-C", repo, *args], text=True).strip()


def source_blobs(repo, rev, paths):
    if not paths:
        return {}
    entries = git(repo, "ls-tree", "-z", rev, "--", *(":(literal)" + p for p in sorted(paths)))
    blobs = {}
    for entry in entries.split("\0"):
        if entry:
            meta, path = entry.split("\t", 1)
            mode, kind, value = meta.split()
            if kind == "blob" and mode in {"100644", "100755"}:
                blobs[path] = value
    return blobs


def matches_lock(packages, requirement):
    name = requirement["name"]
    candidates = [p for p in packages if p["name"] == name]
    version = requirement["version"]
    if not any(p["version"] == version and p.get("checksum") == requirement["checksum"]
               and p.get("source") == "registry+https://github.com/rust-lang/crates.io-index"
               for p in candidates):
        return False
    for parent in requirement["parents"]:
        edges = [edge for p in packages if p["name"] == parent for edge in p.get("dependencies", [])
                 if edge.split()[0] == name]
        if not edges or any(edge != f"{name} {version}" and
                            not (edge == name and len(candidates) == 1) for edge in edges):
            return False
    return bool(requirement["parents"])


def evaluate(item, upstream_blobs, fork_blobs, locks):
    status = item.get("status", "compare")
    if status in {"unresolved", "unknown"}:
        return False, f"{status}: {item['reason']}"
    if "absent" in item:
        if not any(pkg["name"] == item["absent"] for packages in locks for pkg in packages):
            return True, f"not applicable: {item['absent']} absent from both lockfiles ({item['reason']})"
        return False, f"unknown: {item['absent']} now present, review applicability"
    paths = item["paths"]
    if status != "compare" or not paths or len(set(paths)) != len(paths):
        raise ValueError(f"invalid source review for {item['id']}")
    if not all(matches_lock(packages, req) for packages in locks for req in item.get("locked", [])):
        return False, "unresolved: locked dependency evidence differs"
    reference = {p: upstream_blobs[p] for p in paths if p in upstream_blobs}
    if set(reference) != set(paths):
        raise ValueError(f"{item['id']}: missing upstream evidence")
    actual = {p: fork_blobs[p] for p in paths if p in fork_blobs}
    if reference == actual:
        return True, "fixed (upstream source)"
    review = item.get("backport")
    if (review and review["reviewer"].strip() and review["reason"].strip()
            and set(actual) == set(paths) and actual == review["blobs"]):
        return True, f"fixed (reviewed backport: {review['reviewer']}, {review['reason']})"
    return False, "unresolved: source differs in " + ", ".join(p for p in paths if actual.get(p) != reference[p])


def run(args, temp):
    pin, locks = read_locks(args.root)
    ledger = json.loads((args.ledger or args.root / "doc/dependencies/wasmtime-security.json").read_text())
    upstream = oid(ledger["upstream"])
    repo = args.source
    if repo is None:
        repo = Path(temp)
        git(repo, "init", "--bare", "--quiet")
        for name, url, sha in (("fork", FORK, pin), ("upstream", UPSTREAM, upstream)):
            git(repo, "remote", "add", name, url)
            git(repo, "fetch", "--quiet", "--depth=1", "--filter=blob:none", "--no-tags", name, sha)
    for sha in (pin, upstream):
        if git(repo, "cat-file", "-t", sha) != "commit":
            raise ValueError(f"missing commit {sha}")
    paths = {path for item in ledger["advisories"] for path in item.get("paths", [])}
    upstream_blobs = source_blobs(repo, upstream, paths)
    fork_blobs = source_blobs(repo, pin, paths)
    print(f"Reviewed upstream commit: {upstream}")
    seen = set()
    clean = True
    for item in ledger["advisories"]:
        if item["id"] in seen:
            raise ValueError(f"duplicate advisory {item['id']}")
        seen.add(item["id"])
        accepted, result = evaluate(item, upstream_blobs, fork_blobs, locks)
        print(f"{item['id']} [{item['severity']}]: {result}")
        clean &= accepted
    notes = git(repo, "show", upstream + ":RELEASES.md")
    reviewed, boundary, _ = (notes + "\n").partition("\n## " + ledger["reviewed_after"] + "\n")
    if not boundary or not reviewed.startswith("## " + ledger["release"].removeprefix("v") + "\n"):
        raise ValueError("reviewed release range does not match upstream RELEASES.md")
    published = set(re.findall(r"GHSA-(?:[a-z0-9]{4}-){2}[a-z0-9]{4}", reviewed))
    for missing in sorted(published - seen):
        print(f"{missing}: unknown: upstream advisory missing from ledger")
        clean = False
    if not seen:
        raise ValueError("empty advisory set")
    return 0 if clean else 1


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=Path.cwd(), help="Wetware workspace with both lockfiles")
    parser.add_argument("--ledger", type=Path, help="override advisory ledger")
    parser.add_argument("--source", type=Path, help="local Git database containing both commits (offline)")
    try:
        with tempfile.TemporaryDirectory() as temp:
            sys.exit(run(parser.parse_args(), temp))
    except (OSError, KeyError, TypeError, ValueError, subprocess.CalledProcessError) as error:
        sys.exit(f"Wasmtime security evidence unavailable: {error}")
