"""Check download instructions against the changelog and optional release assets."""

import argparse
import hashlib
import re
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
REPO = "https://github.com/liangmang-ai/dotools"


def check_docs():
    cargo = (ROOT / "Cargo.toml").read_text(encoding="utf-8")
    version = re.search(r'^version\s*=\s*"([^"]+)"', cargo, re.M)[1]
    changes = (ROOT / "CHANGELOG.md").read_text(encoding="utf-8")
    entry = re.search(rf"^## \[{re.escape(version)}\].*$", changes, re.M)
    if not entry:
        raise ValueError(f"Missing changelog entry for {version}")
    names = [f"dotools-{version}-{suffix}" for suffix in (
        "macos-arm64.tar.gz", "macos-x64.tar.gz", "windows-x64.zip"
    )]
    unpublished = "Unreleased" in entry[0]
    for filename in ("README.md", "README_EN.md"):
        guide = (ROOT / filename).read_text(encoding="utf-8")
        if unpublished:
            if f"badge/release-v{version}" in guide or f"/releases/download/v{version}/" in guide:
                raise ValueError(f"{filename} advertises unreleased v{version}")
            required = ["cargo build --release --locked", "/actions/workflows/release.yml",
                        "Artifacts", ".sha256"]
        else:
            required = [f"{REPO}/releases/download/v{version}/{name}"
                        for name in names + ["SHA256SUMS.txt"]]
        for text in required:
            if text not in guide:
                raise ValueError(f"{filename} missing {text}")
    return names


def check_assets(folder, names):
    manifest = folder / "SHA256SUMS.txt"
    records = manifest.read_text(encoding="ascii").splitlines() if manifest.exists() else None
    for name in names:
        archive = folder / name
        if not archive.is_file() or not archive.stat().st_size:
            raise ValueError(f"Missing or empty archive {name}")
        digest = hashlib.sha256(archive.read_bytes()).hexdigest()
        expected = f"{digest}  {name}"
        sidecar = (folder / (name + ".sha256")).read_text(encoding="ascii").strip()
        if sidecar != expected or (records is not None and records.count(expected) != 1):
            raise ValueError(f"Incorrect checksum for {name}")
    if records is not None and len(records) != len(names):
        raise ValueError("Unexpected checksum entries")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--assets", type=Path, help="merged artifacts from all three jobs")
    args = parser.parse_args()
    archives = check_docs()
    if args.assets:
        check_assets(args.assets, archives)
    print("Release checks passed")
