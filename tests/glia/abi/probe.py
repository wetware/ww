"""Replay the handwritten ABI examples using wasm-tools and Wasmtime on PATH."""
from pathlib import Path
import subprocess
import sys

fixtures = Path(__file__).resolve().parent
output = Path(sys.argv[1])
output.mkdir(parents=True, exist_ok=True)
template = (fixtures / "probe.wat.in").read_text()
validate = ["wasm-tools", "validate", "--features", "cm-async,cm-async-stackful"]
run = ["wasmtime", "run", "-S", "p3", "-W", "component-model-async=y",
       "-W", "component-model-async-stackful=y", "-W", "component-model-threading=y"]


def assemble(case, name, read=0, write_status=0, writes=0):
    source = fixtures / (case + ".wat")
    subprocess.run(["wasm-tools", "validate", source], check=True)
    # Only the five handwritten core modules in this directory use this template.
    core = source.read_text().replace("(module", "(core module $subject", 1)
    wat = output / (name + ".component.wat")
    wat.write_text(template.replace("@CORE@", core).replace("@READ@", str(read))
                   .replace("@WRITE_STATUS@", str(write_status))
                   .replace("@EXPECTED_WRITES@", str(writes)))
    binary = wat.with_suffix(".wasm")
    subprocess.run(["wasm-tools", "parse", wat, "-o", binary], check=True)
    return binary


for name, read, write_status, writes, status in (
    ("nul",          0, 0, 1, 0),
    ("high-byte",  255, 0, 1, 0),
    ("eof",         -1, 0, 0, 0),
    ("read-error",  -2, 0, 0, 1),
    ("write-error", 42, 1, 1, 1),
):
    component = assemble("copy-byte", name, read, write_status, writes)
    subprocess.run([*validate, component], check=True)
    result = subprocess.run([*run, component], capture_output=True, timeout=30)
    if (result.returncode, result.stdout, result.stderr) != (status, b"", b""):
        sys.exit(f"{name}: unexpected command result {result}")
    print(f"{name}: writes={writes} command status={status}")


for case, diagnostic in (
    ("missing-entry", "has no export named `glia_main_v1`"),
    ("unknown-import", "does not export an item named `print`"),
    ("wrong-entry-type", "type mismatch for export `glia_main_v1`"),
    ("wrong-import-type", "type mismatch for export `read_byte`"),
):
    component = assemble(case, case)
    result = subprocess.run([*validate, component], capture_output=True, text=True)
    if result.returncode == 0 or diagnostic not in result.stderr:
        sys.exit(f"{case}: expected ABI diagnostic, got {result}")
    print(f"{case}: {result.stderr.strip()}")
