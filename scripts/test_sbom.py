import json
import unittest
from scripts.generate_sbom import ROOT, host, inventory


class SbomTest(unittest.TestCase):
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
