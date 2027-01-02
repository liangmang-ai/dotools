import hashlib
import json
from pathlib import Path
import runpy
import tempfile
import unittest
from scripts.generate_sbom import ROOT, host, inventory


class SbomTest(unittest.TestCase):
    def test_preview_uses_verified_archives_and_discloses_signing_limits(self):
        workflow = (ROOT / ".github/workflows/release.yml").read_text(encoding="utf-8")
        attest, publish = workflow.split("  attest-archives:", 1)[1].split("  publish-release:", 1)
        self.assertIn("steps.verify.outputs.digest", attest)
        self.assertIn("needs.attest-archives.outputs.digest", publish)
        self.assertLess(publish.index("sha256sum --check"), publish.index("gh release create"))
        # A CR before the line feed is treated as part of the ZIP name by some checksum tools.
        windows = (ROOT / "scripts/package-windows.ps1").read_text(encoding="utf-8")
        self.assertIn('`n" | Set-Content -Encoding ascii -NoNewline', windows)
        for flag in ("--verify-tag", "--prerelease", "--latest=false", "--notes-file"):
            self.assertIn(flag, publish)
        notes = (ROOT / "docs/releases/v0.1.0.md").read_text(encoding="utf-8")
        for text in ("ad-hoc", "Developer ID", "Authenticode", "SHA256SUMS.txt",
                     "gh attestation verify", "macos-arm64", "macos-x64", "windows-x64"):
            self.assertIn(text, notes)

    def test_attested_manifest_covers_only_the_verified_release_archives(self):
        release = runpy.run_path(str(ROOT / "scripts/check-release.py"))
        names = release["check_docs"]()
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp)
            lines = []
            for name in names:
                data = name.encode("ascii")
                (folder / name).write_bytes(data)
                line = f"{hashlib.sha256(data).hexdigest()}  {name}\n"
                (folder / (name + ".sha256")).write_text(line, encoding="ascii")
                lines.append(line)
            manifest = folder / "SHA256SUMS.txt"
            manifest.write_text("".join(lines), encoding="ascii")
            release["check_assets"](folder, names)
            (folder / names[0]).write_bytes(b"changed")
            with self.assertRaises(ValueError):
                release["check_assets"](folder, names)
            (folder / names[0]).write_bytes(names[0].encode("ascii"))
            manifest.write_text("".join(lines + [lines[0]]), encoding="ascii")
            with self.assertRaises(ValueError):
                release["check_assets"](folder, names)

        workflow = (ROOT / ".github/workflows/release.yml").read_text(encoding="utf-8")
        attest, publish = workflow.split("  attest-archives:", 1)[1].split("  publish-release:", 1)
        self.assertLess(attest.index("check-release.py --assets release-assets"),
                        attest.index("uses: actions/attest@"))
        self.assertIn("subject-checksums: release-assets/SHA256SUMS.txt", attest)
        self.assertIn("needs: [attest-archives]", publish)
        self.assertIn("if: startsWith(github.ref, 'refs/tags/v')", publish)

    def test_shipping_graph_is_closed_and_has_no_local_paths(self):
        bom = inventory(host())
        self.assertEqual(bom["metadata"]["component"]["name"], "dotools")
        nodes = [bom["metadata"]["component"], *bom["components"]]
        refs = {item["bom-ref"] for item in nodes}
        self.assertEqual(len(refs), len(nodes))
        self.assertEqual(refs, {edge["ref"] for edge in bom["dependencies"]})
        for edge in bom["dependencies"]:
            self.assertTrue(set(edge["dependsOn"]).issubset(refs))
        self.assertTrue({"gpui", "rquickjs-sys", "dotools-core"}.issubset(
            {item["name"] for item in nodes}))
        self.assertNotIn(ROOT.name + "/", json.dumps(bom))
        for script in ("package-windows.ps1", "package-macos.sh"):
            text = (ROOT / "scripts" / script).read_text(encoding="utf-8")
            self.assertIn("generate_sbom.py", text)
            self.assertIn("sbom.cdx.json", text)
