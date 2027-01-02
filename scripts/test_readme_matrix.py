"""Check the bilingual feature matrices against the tests they cite."""
from pathlib import Path
import re
import struct
import unittest


ROOT = Path(__file__).resolve().parents[1]
EVIDENCE = {
    "crates/dotools-ui/src/launcher/window_tests.rs": (
        "keyboard_navigation_activates_the_selected_result_and_hides",
        "hotkey_conflict_offers_a_replacement_in_diagnostics",
    ),
    "crates/dotools-ui/src/launcher/editor_tests.rs": ("inline_editing_and_selection_replace_at_the_caret",),
    "crates/dotools-search/src/tests.rs": (
        "s04_scan_to_search_uses_display_name_and_original_stem",
        "multiword_queries_require_every_word_across_chinese_pinyin_and_initials",
    ),
    "crates/dotools-core/src/lib.rs": ("instant_calculator_and_timestamp_builtins_work",),
    "crates/dotools-mcp/src/tests.rs": (
        "every_tool_routes_over_rmcp_and_local_ipc_with_lossless_errors",
        "schema_guidance_works_for_clients_with_tools_only",
    ),
    "crates/dotools-ui/src/launcher/mcp_tests.rs": (
        "clipboard_and_file_grants_are_independent_and_reversible",
        "long_config_paths_and_many_clients_keep_mcp_controls_reachable",
    ),
    "crates/dotools-plugin/src/tests/execution.rs": ("notify_respects_os_permissions_and_reports_submission_outcomes",),
    "crates/dotools-core/src/tests/app_launch.rs": ("running_app_policies_continue_to_the_next_workflow_step",),
    "crates/dotools-ui/src/launcher/settings_tests.rs": ("settings_replaces_approval_mcp_and_diagnostics_tabs",),
    "crates/dotools-ui/src/launcher/management_tests.rs": ("lock_toggle_trash_and_restore_require_confirmation",),
    "crates/dotools-core/src/reminders/tests.rs": ("daily_successor_is_durable_before_the_notification_returns",),
    "crates/dotools-core/src/tests/clipboard.rs": ("restart_restores_policy_and_treats_offline_contents_as_the_baseline",),
    "crates/dotools-cli/src/tests.rs": ("pack_is_deterministic_verifiable_and_excludes_unlisted_files",),
    "scripts/ci-check.sh": ("Temperature-converter worker OK",),
}


class ReadmeMatrixTests(unittest.TestCase):
    def test_preview_downloads_include_checksums_and_signing_status(self):
        changes = (ROOT / "CHANGELOG.md").read_text(encoding="utf-8")
        version = re.search(r"^## \[([0-9.]+)\] - \d{4}-\d{2}-\d{2}", changes, re.M)[1]
        base = f"https://github.com/liangmang-ai/dotools/releases/download/v{version}/"
        for filename in ("README.md", "README_EN.md"):
            guide = (ROOT / filename).read_text(encoding="utf-8")
            with self.subTest(filename=filename):
                for archive in (f"dotools-{version}-macos-arm64.tar.gz",
                                f"dotools-{version}-macos-x64.tar.gz",
                                f"dotools-{version}-windows-x64.zip", "SHA256SUMS.txt"):
                    self.assertIn(f"]({base}{archive})", guide)
                for term in ("ad-hoc", "Developer ID", "Authenticode", "gh attestation verify"):
                    self.assertIn(term, guide)
                self.assertNotIn("status-in%20development", guide)

    def test_preview_warning_guidance_follows_verification_in_both_languages(self):
        notes = (ROOT / "docs/releases/v0.1.0.md").read_text(encoding="utf-8")
        for filename, locale, steps in (
            ("README.md", "zh-cn", ("应用程序", "隐私与安全性", "仍要打开", "更多信息", "仍然运行", "恶意软件")),
            ("README_EN.md", "en-us", ("Applications", "Privacy & Security", "Open Anyway", "More info", "Run anyway", "malware")),
        ):
            for guide in ((ROOT / filename).read_text(encoding="utf-8"), notes):
                with self.subTest(filename=filename, release=guide == notes):
                    for text in (*steps, "SmartScreen", "SHA256SUMS.txt",
                                 f"https://support.apple.com/{locale}/102445",
                                 f"https://learn.microsoft.com/{locale}/windows/apps/package-and-deploy/smartscreen-reputation",
                                 "macos-sequoia-system-settings-privacy-and-security-open-app-anyway.png"):
                        self.assertIn(text, guide)
                    self.assertLess(guide.index("gh attestation verify"), guide.index(steps[2]))

    def test_bilingual_launcher_demo(self):
        """Both READMEs embed the same short animation and full-size stills."""
        assets = ROOT / "docs" / "assets"
        gif = (assets / "dotools-demo.gif").read_bytes()
        self.assertEqual(gif[:6], b"GIF89a")
        self.assertEqual(struct.unpack_from("<HH", gif, 6), (800, 460))
        # Frame delays in GIF graphic control extensions are centiseconds.
        delays = re.findall(rb"\x21\xf9\x04.(..).\x00", gif, re.DOTALL)
        self.assertGreater(len(delays), 1)
        duration = sum(int.from_bytes(delay, "little") for delay in delays)
        self.assertGreater(duration, 0)
        self.assertLessEqual(duration, 2000)
        for name, height in (("dotools-search.png", 376), ("dotools-shortcut.png", 460)):
            image = (assets / name).read_bytes()
            self.assertEqual(image[:8], b"\x89PNG\r\n\x1a\n")
            self.assertEqual(struct.unpack_from(">II", image, 16), (800, height))
        for path in ("README.md", "README_EN.md"):
            content = (ROOT / path).read_text(encoding="utf-8")
            demo = content.split("\n---", 2)[-1].split("\n---", 1)[0]
            for asset in ("dotools-demo.gif", "dotools-search.png", "dotools-shortcut.png"):
                self.assertIn(f"](./docs/assets/{asset})", demo)
            self.assertNotIn("dotools-approval.png", content)
            menu = "四格菜单" if path == "README.md" else "Grid menu"
            for term in ("GPUI", "macOS", menu, "快捷指令", "rel", "/dotools/releases"):
                self.assertIn(term, demo)

    def test_development_and_preview_docs_track_the_right_features(self):
        changes = (ROOT / "CHANGELOG.md").read_text(encoding="utf-8")
        roadmap = (ROOT / "ROADMAP.md").read_text(encoding="utf-8")
        template = (ROOT / ".github/PULL_REQUEST_TEMPLATE.md").read_text(encoding="utf-8")
        self.assertIn("## [Unreleased]", changes)
        self.assertIn("4 Resources + 24 Tools", roadmap.split("## M1", 1)[1])
        self.assertIn("README", template)
        self.assertIn("CHANGELOG", template)
        for path in ("README.md", "README_EN.md"):
            content = (ROOT / path).read_text(encoding="utf-8")
            self.assertIn("四格菜单 → 设置 → 语言", content)
            self.assertNotIn("DT →", content)
            self.assertIn("800 点" if path == "README.md" else "800 points", content)
            self.assertIn("v0.1.0", content)
            self.assertIn("git clone https://github.com/liangmang-ai/dotools.git", content)
            self.assertNotRegex(changes + content, r"sub-millisecond|P95 < 2\.2|verified DoTools vs|25\.24 MiB")

    def test_matrix_rows_link_to_live_checks_in_both_languages(self):
        for path, symbols in EVIDENCE.items():
            source = (ROOT / path).read_text(encoding="utf-8")
            for symbol in symbols:
                self.assertIn(symbol, source, path)
        for file, title in [("README.md", "功能可用性矩阵"), ("README_EN.md", "Platform & Feature Matrix")]:
            with self.subTest(file=file):
                content = (ROOT / file).read_text(encoding="utf-8")
                matrix = content.split("## " + title, 1)[1].split("\n---", 1)[0]
                self.assertNotRegex(matrix, r"✅|\| (Available|Verified|已验证) \|")
                self.assertIn("actions/workflows/ci.yml", matrix)
                self.assertIn("Experimental", matrix)
                self.assertIn("get_plugin_schema", matrix)
                routing = (ROOT / "crates/dotools-mcp/src/tests.rs").read_text(encoding="utf-8")
                resources, tools = re.search(r"(\d+) Resources \+ (\d+) Tools", matrix).groups()
                roadmap = (ROOT / "ROADMAP.md").read_text(encoding="utf-8")
                self.assertIn(f"{resources} Resources + {tools} Tools", roadmap.split("## M1", 1)[0])
                for variable, count in (("listed", tools), ("resources", resources)):
                    self.assertRegex(routing, rf"assert_eq!\({variable}\.len\(\),\s*{count}\)")
                links = set()
                rows = [line for line in matrix.splitlines() if line.startswith("|")][2:]
                self.assertTrue(rows)
                for row in rows:
                    tests = re.findall(r"\]\(\./((?:crates|scripts)/[^)]+)\)", row)
                    self.assertTrue(tests, row)
                    links.update(tests)
                self.assertEqual(links, set(EVIDENCE))


if __name__ == "__main__":
    unittest.main()
