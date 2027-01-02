"""Check workspace policy against Cargo's effective package metadata."""
import json
from pathlib import Path
import re
import subprocess
import unittest

ROOT = Path(__file__).resolve().parents[1]


class WorkspacePolicy(unittest.TestCase):
    def test_members_use_pinned_rust_and_workspace_policy(self):
        toolchain = (ROOT / "rust-toolchain.toml").read_text(encoding="utf-8")
        match = re.search(r'channel = "(\d+\.\d+)\.\d+"', toolchain)
        self.assertIsNotNone(match)
        manifest = (ROOT / "Cargo.toml").read_text(encoding="utf-8")
        self.assertIn('undocumented_unsafe_blocks = "deny"', manifest)
        metadata = json.loads(subprocess.check_output(
            ["cargo", "metadata", "--locked", "--no-deps", "--format-version=1"],
            cwd=ROOT, encoding="utf-8"
        ))
        for member in metadata["packages"]:
            with self.subTest(package=member["name"]):
                self.assertEqual(member["rust_version"], match[1])
                self.assertEqual(member["publish"], [])
                self.assertTrue(member["description"])
                self.assertEqual(member["repository"], "https://github.com/liangmang-ai/dotools")
                source = Path(member["manifest_path"]).read_text(encoding="utf-8")
                self.assertRegex(source, r"\[lints\]\s+workspace = true")
