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


if __name__ == "__main__":
    unittest.main()
