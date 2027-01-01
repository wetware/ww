"""A wait and a clean exit alone do not verify resource cleanup."""

import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from qualify import check_result


class TerminationTest(unittest.TestCase):
    def test_require_verified_cleanup(self):
        with TemporaryDirectory() as tmp:
            result = Path(tmp)
            (result / "events").write_text("READY\nEXIT 0\n")
            (result / "output").write_text("0:42:640 /etc/shadow\n")
            record = {
                "instance": "test",
                "trace": {"exit": {"raw": 0}, "kill_count": 0},
                "before_delete": {"peak": 1},
            }
            path = result / "termination.json"
            for fields in [{}, *({"cleanup_verified": x} for x in (False, None, 1, "true"))]:
                with self.subTest(fields=fields):
                    path.write_text(json.dumps(record | fields))
                    with self.assertRaisesRegex(RuntimeError, "cleanup"):
                        check_result("alpine", result)
            path.write_text(json.dumps(record | {"cleanup_verified": True}))
            check_result("alpine", result)
            (result / "output").write_text("0:0:640 /etc/shadow\n")
            with self.assertRaisesRegex(RuntimeError, "ownership"):
                check_result("alpine", result)

    def test_rust_requires_every_multi_id_owner(self):
        with TemporaryDirectory() as tmp:
            result = Path(tmp)
            (result / "events").write_text("READY\nEXIT 0\n")
            record = {
                "instance": "test",
                "trace": {"exit": {"raw": 0}, "kill_count": 0},
                "before_delete": {"peak": 1},
                "cleanup_verified": True,
            }
            (result / "termination.json").write_text(json.dumps(record))
            owners = [
                "0:42:640 /etc/shadow",
                "0:0:4755 /usr/bin/passwd",
                "0:101:2755 /usr/bin/ssh-agent",
                "42:0:700 /var/cache/apt/archives/partial",
                "0:4:640 /var/log/apt/term.log",
                "0:43:660 /var/log/btmp",
                "0:8:2775 /var/mail",
                "0:50:2775 /usr/local/share/fonts",
            ]
            hashes = {}
            for name in ("src/lib.rs", "Cargo.lock", "probe.rlib"):
                values = (
                    ("a" * 64,) * 3
                    if name == "Cargo.lock"
                    else ("a" * 64, "a" * 64, "b" * 64)
                )
                hashes[name] = "".join(
                    f"{value}  {name}\n" for value in values
                )
            valid = (
                "\n".join(owners)
                + "\nclone3 ENOSYS, clone(CLONE_NEWUSER) EPERM\nvalue=42\nvalue=42\nvalue=43\n"
                + "".join(hashes.values())
            )
            (result / "output").write_text(valid)
            check_result("rust-bookworm", result)
            (result / "output").write_text(
                valid.replace("0:42:640 /etc/shadow\n", "", 1)
            )
            with self.assertRaisesRegex(RuntimeError, "ownership"):
                check_result("rust-bookworm", result)


if __name__ == "__main__":
    unittest.main()
