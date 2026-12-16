"""Replay v2 copy-byte and check v2 fixture linking with wasm-tools."""
from pathlib import Path
import subprocess
import sys

fixtures = Path(__file__).resolve().parent
output = Path(sys.argv[1])
output.mkdir(parents=True, exist_ok=True)
copy_v2 = (fixtures / "probe.wat.in").read_text()
# Validate v2 links without introducing a second stdout implementation.
link_v2 = """(component
  (core module $io
    (memory (export "memory") 1)
    (func (export "write") (param i32 i32) (result i32) unreachable))
  (core instance $io (instantiate $io))
  @CORE@
  (core instance $app (instantiate $subject
    (with "glia.command.v2" (instance (export "write" (func $io "write"))))
    (with "glia.data.v2" (instance (export "memory" (memory $io "memory"))))))
  (core module $entry (import "" "glia_main_v2" (func (result i32))))
  (core instance (instantiate $entry (with "" (instance $app)))))
"""
validate = ["wasm-tools", "validate", "--features", "cm-async,cm-async-stackful"]
run = ["wasmtime", "run", "-S", "p3", "-W", "component-model-async=y",
       "-W", "component-model-async-stackful=y", "-W", "component-model-threading=y"]


def assemble(case, name, count=0, byte=0, write_status=0, writes=0):
    source = fixtures / (case + ".wat")
    subprocess.run(["wasm-tools", "validate", source], check=True)
    template = copy_v2 if case == "copy-byte" else link_v2
    core = source.read_text().replace("(module", "(core module $subject", 1)
    wat = output / (name + ".component.wat")
    wat.write_text(template.replace("@CORE@", core).replace("@COUNT@", str(count))
                   .replace("@BYTE@", str(byte))
                   .replace("@WRITE_STATUS@", str(write_status))
                   .replace("@EXPECTED_WRITES@", str(writes)))
    binary = wat.with_suffix(".wasm")
    subprocess.run(["wasm-tools", "parse", wat, "-o", binary], check=True)
    return binary


for name, count, byte, write_status, writes, status in (
    ("nul",          1,   0, 0, 1, 0),
    ("high-byte",    1, 255, 0, 1, 0),
    ("eof",          0,   0, 0, 0, 0),
    ("read-error",  -1,   0, 0, 0, 1),
    ("write-error",  1,  42, 1, 1, 1),
):
    component = assemble("copy-byte", name, count, byte, write_status, writes)
    subprocess.run([*validate, component], check=True)
    result = subprocess.run([*run, component], capture_output=True, timeout=30)
    if (result.returncode, result.stdout, result.stderr) != (status, b"", b""):
        sys.exit(f"{name}: unexpected command result {result}")
    print(f"{name}: writes={writes} command status={status}")


for case in ("unit", "alembic", "multiply"):
    subprocess.run([*validate, assemble(case, case)], check=True)
    print(f"{case}: linked v2")


for case, diagnostic in (
    ("missing-entry", "does not export an item named `glia_main_v2`"),
    ("unknown-import", "does not export an item named `print`"),
    ("wrong-entry-type", "type mismatch for export `glia_main_v2`"),
    ("wrong-import-type", "type mismatch for export `write`"),
):
    component = assemble(case, case)
    result = subprocess.run([*validate, component], capture_output=True, text=True)
    if result.returncode == 0 or diagnostic not in result.stderr:
        sys.exit(f"{case}: expected ABI diagnostic, got {result}")
    print(f"{case}: {result.stderr.strip()}")
