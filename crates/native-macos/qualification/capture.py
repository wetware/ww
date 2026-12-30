"""Preserve private data frames in scratch. Keep each file below the relay's 16 MiB hard limit."""

import hashlib
import json


class Capture:
    def __init__(self, path, side):
        self.path = path
        self.side = side
        self.total = 0
        self.part = 0
        self.f = None
        self.h = hashlib.sha256()
        self.cap = (128 if side == "host" else 8) << 20
        self.root = path / "trace"

    def __enter__(self):
        self.root.mkdir(mode=0o700, exist_ok=True)
        return self

    def write(self, data):
        if self.total + len(data) > self.cap:
            raise OSError("capture exceeds bound")
        if self.f is None or self.f.tell() + len(data) > 8 << 20:
            if self.f:
                self.f.close()
            self.f = (self.root / f"{self.side}.{self.part:03d}").open("xb")
            self.part += 1
        self.total += len(data)
        self.h.update(data)
        self.f.write(data)

    def __exit__(self, *args):
        if self.f:
            self.f.close()
        (self.path / (self.side + ".capture")).write_text(
            json.dumps(
                dict(total=self.total, parts=self.part, sha256=self.h.hexdigest())
            )
            + "\n"
        )
