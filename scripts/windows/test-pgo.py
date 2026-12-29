"""PGO checks use synthetic LLVM records and never execute a compiler or VM."""
from pathlib import Path
import runpy
import unittest


shape = runpy.run_path(str(Path(__file__).with_name("pgo-profile.py")))["shape"]


def report(hits):
    rows = ["Counters:"]
    for name in ("rvg_graphics_draw", "reims_vgpu", "metal2vulkan_runtime"):
        rows.extend([
            f"  {name}:",
            "    Hash: 0x0123456789abcdef",
            "    Counters: 2",
            f"    Block counts: [{hits}, 0]",
        ])
    rows.extend([
        "Instrumentation level: IR  entry_first = 0  instrument_loop_entries = 0",
        "Functions shown: 3",
        "Total functions: 3",
        f"Maximum function count: {hits}",
        "Maximum internal block count: 0",
        "Total number of blocks: 6",
        f"Total count: {3 * hits}",
    ])
    return ("\n".join(rows) + "\n").encode()


class ProfileTests(unittest.TestCase):
    def test_reference_can_be_empty(self):
        self.assertEqual(shape(report(0), False), shape(report(7), True))
        with self.assertRaises(ValueError):
            shape(report(0), True)

    def test_identity_covers_function_and_graph(self):
        ref = shape(report(0), False)
        for key, replacement in [(b"draw", b"blit"), (b"89abcdef", b"89abcdee")]:
            with self.subTest(key=key):
                self.assertNotEqual(ref, shape(report(7).replace(key, replacement), True))

    def test_reject_incomplete_and_inconsistent_records(self):
        for key, replacement in [
            (b"metal2vulkan_runtime", b"unrelated"),
            (b"Counters: 2", b"Counters: 3"),
            (b"Total functions: 3", b"Total functions: 2"),
            (b"Total count: 21", b"Total count: 22"),
            (b"Total number of blocks: 6", b"Total number of blocks: 8"),
            (b"[7, 0]", b"[7, -1]"),
            (b"level: IR", b"level: Front-end"),
        ]:
            with self.subTest(key=key), self.assertRaises(ValueError):
                shape(report(7).replace(key, replacement), True)

    def test_counters_are_read_at_fixed_positions(self):
        ref = shape(report(0), False)
        shifted = report(7).replace(b"entry_first = 0", b"entry_first = 1")
        self.assertNotEqual(ref, shape(shifted, True))
        self.assertEqual(ref, shape(report(8).replace(b"\n", b"\r\n"), True))


if __name__ == "__main__":
    unittest.main()
