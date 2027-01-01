#!/usr/bin/env python3
"""Pure host-side checks for the disposable Linux qualification driver."""
import importlib.util
from pathlib import Path
import tempfile
import unittest


REPO = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location(
    'qualify_linux_accounts', REPO / 'scripts/qualify_linux_accounts.py')
lane = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(lane)


class LinuxQualificationDriver(unittest.TestCase):
    def test_render_preview_replaces_all_platform_pins_and_preserves_at_text(self):
        template = Path(self.enterContext(tempfile.TemporaryDirectory())) / 'install-preview.sh'
        template.write_text(
            "channel='@CHANNEL@'\nkey='@KEY@'\nroot='@ROOT@'\n"
            "printf '%s\\n' \"$@\" openssl@3\n"
            "macos/aarch64) limit='@MAC_SIZE@'; expected='@MAC_SHA@' ;;\n"
            "macos/x86_64) limit='@MAC_X86_SIZE@'; expected='@MAC_X86_SHA@' ;;\n"
            "linux/aarch64) limit='@LINUX_SIZE@'; expected='@LINUX_SHA@' ;;\n"
            "linux/x86_64) limit='@LINUX_X86_SIZE@'; expected='@LINUX_X86_SHA@' ;;\n")
        rendered = lane.render_preview(template, 'kchannel', 'key', 'broot', 123, 'a' * 64)
        self.assertIn("channel='kchannel'", rendered)
        self.assertIn("key='key'", rendered)
        self.assertIn("root='broot'", rendered)
        self.assertIn("limit='123'", rendered)
        self.assertIn("expected='" + 'a' * 64 + "'", rendered)
        self.assertIn('printf \'%s\\n\' "$@" openssl@3', rendered)
        template.write_text("leftover='@UNREPLACED@'\n")
        with self.assertRaisesRegex(RuntimeError, 'unreplaced'):
            lane.render_preview(template, 'k', 'k', 'r', 1, 'f' * 64)

    def test_validate_linux_binary_requires_aarch64_elf(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'ww'
            header = bytearray(64)
            header[:4] = b'\x7fELF'
            header[4] = 2
            header[5] = 1
            header[18:20] = (183).to_bytes(2, 'little')
            path.write_bytes(header)
            self.assertEqual(lane.validate_linux_binary(path), bytes(header))
            path.write_bytes(header[:18] + (62).to_bytes(2, 'little') + header[20:])
            with self.assertRaisesRegex(RuntimeError, 'GNU ARM64'):
                lane.validate_linux_binary(path)
            path.write_bytes(header[:32])
            with self.assertRaisesRegex(RuntimeError, 'GNU ARM64'):
                lane.validate_linux_binary(path)

    def test_inside_mode_requires_fixture_and_output(self):
        with self.assertRaisesRegex(RuntimeError, 'requires --fixture and --output'):
            lane.parse_args(['--inside-vm'])
        args = lane.parse_args(['--inside-vm', '--fixture', '/fixture', '--output', '/out/report.json'])
        self.assertTrue(args.inside_vm)

    def test_shared_path_mapping_and_output_bounding(self):
        self.assertEqual(lane.remote_shared('/Users/example/ww'),
                         Path('/mnt/mac/Users/example/ww'))
        self.assertEqual(lane.truncate('short', 10), 'short')
        self.assertIn('truncated', lane.truncate('x' * 20, 10))


if __name__ == '__main__':
    unittest.main(verbosity=2)
