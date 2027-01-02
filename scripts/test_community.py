"""Keep non-bug questions and private reports routed to distinct channels."""
from pathlib import Path
import unittest


ROOT = Path(__file__).resolve().parents[1]


class CommunityPolicy(unittest.TestCase):
    def test_contributors_can_find_support_and_reporting_routes(self):
        config = (ROOT / ".github/ISSUE_TEMPLATE/config.yml").read_text(encoding="utf-8")
        security = (ROOT / "SECURITY.md").read_text(encoding="utf-8")
        conduct = (ROOT / "CODE_OF_CONDUCT.md").read_text(encoding="utf-8")
        for path in ("/dotools/discussions", "/dotools/security/advisories/new"):
            self.assertIn(path, config)
            self.assertIn(path, security)
        self.assertIn("## Supported versions", security)
        self.assertIn("`main`", security)
        self.assertIn("https://github.com/contact/report-abuse", conduct)

    def test_mcp_policy_distinguishes_edits_from_execution(self):
        for name in ("SECURITY.md", "CONTRIBUTING.md"):
            with self.subTest(name=name):
                text = " ".join((ROOT / name).read_text(encoding="utf-8").lower().split())
                self.assertNotRegex(
                    text,
                    r"native ui approval gate|human-in-the-loop approvals|approval rules|"
                    r"always require explicit user confirmation|must always be approved",
                )
                for term in (
                    "read-only", "locked", "user_manual", "per-client", "off by default",
                    "run_plugin", "local launcher", "restore_plugin",
                ):
                    self.assertIn(term, text)
        security = (ROOT / "SECURITY.md").read_text(encoding="utf-8")
        for term in (
            "expected_revision", "launch_app", "open_path", "clipboard_set",
            "clipboard_write", "notify", "DOTOOLS_MCP_READ_ONLY=1",
        ):
            self.assertIn(f"`{term}`", security)
        self.assertIn("HTTPS", security)

    def test_conduct_reports_can_go_directly_to_the_maintainer(self):
        conduct = (ROOT / "CODE_OF_CONDUCT.md").read_text(encoding="utf-8")
        enforcement = conduct.partition("## Enforcement")[2].partition("\n## ")[0]
        address = "xykyankun123@gmail.com"
        self.assertIn(f"[{address}](mailto:{address})", enforcement)
        self.assertIn("[SECURITY.md](SECURITY.md)", enforcement)
