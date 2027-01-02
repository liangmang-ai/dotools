"""Offline tests for process accounting and the two host launch modes."""
import ctypes as ct
import os
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

if __package__:
    from . import benchmark as bench, index_idle
else:
    import benchmark as bench, index_idle


class ProcessMetricsTests(unittest.TestCase):
    def test_proxy_lifecycle_closes_first_session_and_checks_survivor(self):
        from contextlib import contextmanager
        alive = {10}
        host = Mock(pid=10)
        host.poll.return_value = None

        @contextmanager
        def session(_, name):
            pid = 11 if name == "bench-a" else 12
            proxy = Mock(pid=pid)
            proxy.poll.return_value = None
            alive.add(pid)

            def calculate(request, method, params):
                self.assertIn(pid, alive)
                if request == 11:
                    self.assertEqual(alive, {10, 12})
                return 1.25, {"structuredContent": {"items": [{"kind": "calculator", "title": "408"}]}}

            try:
                yield proxy, calculate
            finally:
                alive.remove(pid)

        def snapshot(_api, _processes, roots):
            self.assertEqual(set(roots), alive)
            return {"process_count": len(roots)}

        with patch.object(bench, "mcp_session", session), patch.object(bench, "summarize", snapshot):
            report = bench.proxy_lifecycle(Mock(), host, "isolated")
        self.assertEqual([s["process_count"] for s in report["stages"]], [1, 2, 3, 2, 1])
        self.assertEqual(report["remaining_proxy_calculator_ms"], 1.25)

    def test_idle_probe_only_emits_index_counts_and_durations(self):
        log = (
            b"noise unrelated files scanned=99 changed=0 elapsed_us=3\n"
            b"DEBUG dotools_index: apps scanned=2 changed=0 discovery_us=70 elapsed_us=72 private-name\n"
            b"DEBUG dotools_index: files scanned=3 changed=1 elapsed_us=9 /private\n"
            b"DEBUG dotools_index: files scanned=0 changed=1\n"
        )
        self.assertEqual(list(index_idle.refreshes(log)), [
            "apps scanned=2 changed=0 elapsed_us=72 discovery_us=70",
            "files scanned=3 changed=1 elapsed_us=9",
        ])

    def test_idle_probe_reads_only_its_child_and_releases_the_query_handle(self):
        child = Mock(pid=123)
        child.poll.return_value = None
        api = Mock()
        api.open.return_value = 42

        def read_io(handle, pointer):
            self.assertEqual(handle, 42)
            pointer._obj.read_bytes = 12345
            return True

        def read_times(handle, created, exited, kernel, user):
            self.assertEqual(handle, 42)
            kernel._obj.value = 2_500_000
            user._obj.value = 5_000_000
            return True

        self.assertEqual(index_idle.process_counters(child, api, read_io, read_times),
                         (12345, 0.75))
        api.open.assert_called_once_with(0x1000, False, 123)
        api.close.assert_called_once_with(42)

    def test_calculator_samples_are_labeled_and_reject_a_non_calculator_hit(self):
        def rpc(request_id, method, params):
            self.assertEqual(method, "tools/call")
            self.assertEqual(params["arguments"]["query"], "=12*34")
            return float(request_id - 9), {
                "structuredContent": {"items": [{"kind": "calculator", "title": "408"}]}
            }

        metrics = bench.sample_calculator(rpc)
        self.assertEqual(metrics["mcp_calculator_samples"], 200)
        self.assertEqual(metrics["mcp_calculator_p50_ms"], 100.5)
        self.assertEqual(metrics["mcp_calculator_p95_ms"], 190)
        self.assertNotIn("mcp_search_p95_ms", metrics)
        with self.assertRaises(RuntimeError):
            bench.sample_calculator(lambda *_: (0, {
                "structuredContent": {"items": [{"kind": "file", "title": "408"}]}
            }))

    def test_nested_helpers_multiple_roots_and_shared_bundle_are_counted_once(self):
        with tempfile.TemporaryDirectory() as temp:
            bundle = Path(temp) / "Demo App.app"
            helper = bundle / "Contents" / "Helpers" / "Renderer.app" / "renderer"
            helper.parent.mkdir(parents=True)
            helper.write_bytes(bytes(bench.MIB))
            main = bundle / "demo app"
            main.write_bytes(bytes(bench.MIB))
            processes = {
                10: bench.Process(1, "Demo App", main),
                11: bench.Process(10, "renderer", helper),
                12: bench.Process(11, "demo app", main),
                13: bench.Process(12, "different name", helper),
                14: bench.Process(1, "Demo App", main),
                15: bench.Process(1, "Demo App Other"),
            }
            api = Mock()
            api.sample.side_effect = lambda pid, proc: bench.Sample(proc.path, 2 * bench.MIB, bench.MIB)
            result = bench.compare_app(api, processes, "DEMO APP.app")
            self.assertEqual(result["process_count"], 5)
            self.assertEqual(result["memory_sample_count"], 5)
            self.assertEqual(result["rss_mib"], 10)
            self.assertEqual(result["phys_footprint_mib"], 5)
            self.assertEqual(result["disk_size_mib"], 2)
            self.assertIsNone(result["private_usage_mib"])

    def test_missing_and_inaccessible_processes_do_not_report_false_totals(self):
        processes = {1: bench.Process(0, "Demo.exe"), 2: bench.Process(1, "child.exe")}
        api = Mock()
        api.sample.side_effect = [bench.Sample(None, bench.MIB), bench.Sample(None)]
        missing = bench.compare_app(api, processes, "absent")
        self.assertEqual(missing["process_count"], 0)
        self.assertIsNone(missing["rss_mib"])
        incomplete = bench.compare_app(api, processes, "demo")
        self.assertEqual(incomplete["process_count"], 2)
        self.assertEqual(incomplete["memory_sample_count"], 1)
        self.assertIsNone(incomplete["rss_mib"])
        self.assertIsNone(incomplete["disk_size_mib"])

    def test_windows_counters_preserve_pointer_width_and_release_handles(self):
        api = object.__new__(bench.WindowsProcesses)
        api.open = Mock(return_value=123)
        api.close = Mock()
        api.image = Mock(return_value=False)

        def memory(handle, pointer, size):
            self.assertEqual(handle, 123)
            self.assertEqual(size, 8 + 9 * ct.sizeof(ct.c_size_t))
            counters = ct.cast(pointer, ct.POINTER(api.MemoryCountersEx)).contents
            self.assertEqual(counters.cb, size)
            counters.WorkingSetSize = 8 * bench.MIB
            counters.PrivateUsage = 12 * bench.MIB
            return True

        api.memory = memory
        processes = {4: bench.Process(1, "demo.exe"), 5: bench.Process(4, "renderer.exe")}
        result = bench.compare_app(api, processes, "Demo")
        self.assertEqual(result["working_set_mib"], 16)
        self.assertEqual(result["private_usage_mib"], 24)
        self.assertIsNone(result["phys_footprint_mib"])
        api.memory = Mock(return_value=False)
        self.assertIsNone(api.sample(4, processes[4]).rss)
        self.assertEqual(api.close.call_count, 3)

    @unittest.skipUnless(sys.platform in ("darwin", "win32"), "native process APIs")
    def test_native_snapshot_and_memory_of_running_process(self):
        api = bench.MacProcesses() if sys.platform == "darwin" else bench.WindowsProcesses()
        process = api.snapshot()[os.getpid()]
        self.assertEqual(process.parent, os.getppid())
        sample = api.sample(os.getpid(), process)
        self.assertGreater(sample.rss, 0)
        self.assertGreater(sample.footprint if sys.platform == "darwin" else sample.private, 0)
        self.assertTrue(sample.path.is_file())

    def test_gui_waits_for_trim_and_headless_keeps_baseline(self):
        for mode, flag, seconds in [("gui", "--hidden", 32), ("headless", "--headless", 2)]:
            with self.subTest(mode=mode), patch.object(bench, "BIN_MAIN", Path(sys.executable)), \
                    patch.object(bench, "BIN_WORKER", Path(sys.executable)), \
                    patch.object(bench.subprocess, "Popen") as popen, \
                    patch.object(bench, "wait_ready", return_value=1.0), \
                    patch.object(bench.time, "sleep") as sleep, \
                    patch.object(bench, "benchmark_mcp", return_value={}):
                host = popen.return_value.__enter__.return_value
                host.pid = 7
                host.poll.return_value = None
                api = Mock()
                api.snapshot.return_value = {7: bench.Process(1, "dotools")}
                api.sample.return_value = bench.Sample(None, bench.MIB)
                report = {"mode": mode}
                bench.benchmark(api, report)
                self.assertEqual(popen.call_args.args[0][1], flag)
                sleep.assert_called_once_with(seconds)
                host.terminate.assert_called_once()
                self.assertEqual(report["idle_host"]["rss_mib"], 1)
                self.assertEqual(report["idle_scenario"],
                                 "never_shown_clipboard_off" if mode == "gui" else "headless")
                self.assertEqual("idle_headless_host_rss_mib" in report, mode == "headless")


if __name__ == "__main__":
    unittest.main()
