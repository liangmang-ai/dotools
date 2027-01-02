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
