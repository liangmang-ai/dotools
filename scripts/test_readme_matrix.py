"""Check the bilingual feature matrices against the tests they cite."""
from pathlib import Path
import re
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
    "crates/dotools-ui/src/launcher/approval_tests.rs": ("same_version_approval_shows_old_and_new_targets_and_keywords",),
    "crates/dotools-ui/src/launcher/management_tests.rs": ("lock_toggle_trash_and_restore_require_confirmation",),
    "crates/dotools-core/src/reminders/tests.rs": ("daily_successor_is_durable_before_the_notification_returns",),
    "crates/dotools-core/src/tests/clipboard.rs": ("restart_restores_policy_and_treats_offline_contents_as_the_baseline",),
    "crates/dotools-cli/src/tests.rs": ("pack_is_deterministic_verifiable_and_excludes_unlisted_files",),
    "scripts/ci-check.sh": ("Temperature-converter worker OK",),
}


class ReadmeMatrixTests(unittest.TestCase):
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
