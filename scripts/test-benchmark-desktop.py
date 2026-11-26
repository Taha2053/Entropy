#!/usr/bin/env python3
"""Exercise complete-tree PSS accounting without depending on host proc permissions."""

import importlib.util
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("entropy_benchmark", Path(__file__).with_name("benchmark-desktop.py"))
benchmark = importlib.util.module_from_spec(spec)
spec.loader.exec_module(benchmark)


class ProportionalMemoryTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.paths = patch.object(benchmark, "Path", side_effect=lambda name: self.root / str(name).removeprefix("/proc/"))
        self.paths.start()
        self.addCleanup(self.paths.stop)

    def process(self, pid, started, payload=b"Pss: 123 kB\n", state="S"):
        directory = self.root / str(pid)
        directory.mkdir(exist_ok=True)
        (directory / "smaps_rollup").write_bytes(payload)
        fields = ["0"] * 22
        fields[0], fields[19] = state, str(started)
        (directory / "stat").write_text(f"{pid} (name with ) parentheses) {' '.join(fields)}")
        return (pid, started)

    def test_proportional_pages_are_summed_instead_of_rss_or_pss_subtotals(self):
        first = self.process(101, 50, b"Rss: 900 kB\nPss: 120 kB\nPss_Anon: 99 kB\n")
        second = self.process(102, 60, b"Pss: 30 kB\n")
        self.assertEqual(benchmark.process_tree_pss_kib({first: (0, 900), second: (0, 900)}), 150)

    def test_missing_child_never_becomes_a_partial_total(self):
        first, second = self.process(101, 50), self.process(102, 60)
        (self.root / "102/smaps_rollup").unlink()
        self.assertIsNone(benchmark.process_tree_pss_kib({first: (0, 900), second: (0, 900)}))

    def test_permission_denied_is_unavailable_not_zero(self):
        identity = self.process(101, 50)
        with patch.object(Path, "open", side_effect=PermissionError("sandboxed child")):
            self.assertIsNone(benchmark.process_tree_pss_kib({identity: (0, 900)}))

    def test_reused_and_exiting_identities_are_not_counted(self):
        self.process(101, 51)
        self.assertIsNone(benchmark.process_tree_pss_kib({(101, 50): (0, 900)}))
        for state in ("Z", "X"):
            with self.subTest(state=state):
                identity = self.process(101, 50, state=state)
                self.assertIsNone(benchmark.process_tree_pss_kib({identity: (0, 900)}))

    def test_malformed_or_oversized_rollups_are_not_measurements(self):
        for payload in (b"Rss: 123 kB\n", b"Pss: 1 kB\nPss: 2 kB\n", b"Pss: -1 kB\n", b"Pss: 1 MB\n", b"Pss: 1 kB extra\n", b"x" * 65537):
            with self.subTest(payload=payload[:40]):
                identity = self.process(101, 50, payload)
                self.assertIsNone(benchmark.process_tree_pss_kib({identity: (0, 900)}))

    def test_empty_tree_and_missing_or_oversized_identity_are_unavailable(self):
        self.assertIsNone(benchmark.process_tree_pss_kib({}))
        identity = self.process(101, 50)
        status = self.root / "101/stat"
        for payload in (b"", b"101 (name) S", b"x" * 4097):
            with self.subTest(size=len(payload)):
                status.write_bytes(payload)
                self.assertIsNone(benchmark.process_tree_pss_kib({identity: (0, 900)}))
        status.unlink()
        self.assertIsNone(benchmark.process_tree_pss_kib({identity: (0, 900)}))


if __name__ == "__main__":
    unittest.main()
