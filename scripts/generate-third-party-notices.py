#!/usr/bin/env python3
"""Generate THIRD_PARTY_NOTICES.txt from locked Cargo metadata and unpacked crate license files.

Zero external Python dependencies; runs identically on macOS and Windows after `cargo build --locked`.
Walks top-level and nested vendored subdirectories (e.g. `rquickjs-sys/quickjs/LICENSE`) so
required copyright and permission notices for both Rust crates and bundled C libraries are preserved.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import subprocess
import sys
from pathlib import Path

SKIP_DIRS = {"target", ".git", "tests", "test", "benches", "examples", "fixtures", "testdata"}
MAX_DEPTH = 3


def is_notice_filename(name: str) -> bool:
    upper = name.upper()
    if upper.endswith((".RS", ".C", ".H", ".CPP", ".CC", ".JS", ".TS", ".PY", ".SH", ".TOML", ".JSON", ".YML", ".YAML")):
        return False
    return (
        upper.startswith(("LICENSE", "LICENCE", "COPYING", "NOTICE", "UNLICENSE"))
        or upper in ("COPYRIGHT", "COPYRIGHT.TXT", "COPYRIGHT.MD", "AUTHORS", "AUTHORS.TXT")
    )


def find_notice_files(crate_dir: Path, declared_license_file: str | None) -> list[tuple[str, Path]]:
    found: list[tuple[str, Path]] = []
    seen: set[Path] = set()
    root_resolved = crate_dir.resolve()

    if declared_license_file:
        p = (crate_dir / declared_license_file).resolve()
        if p.is_file():
            try:
                rel = p.relative_to(root_resolved).as_posix()
            except ValueError:
                rel = p.name
            found.append((rel, p))
            seen.add(p)

    if not crate_dir.is_dir():
        return found

    for dirpath, dirnames, filenames in os.walk(crate_dir):
        current = Path(dirpath)
        rel_dir = current.relative_to(crate_dir)
        depth = 0 if rel_dir == Path(".") else len(rel_dir.parts)
        if depth >= MAX_DEPTH:
            dirnames[:] = []
        else:
            dirnames[:] = sorted(d for d in dirnames if d.lower() not in SKIP_DIRS)
        for fname in sorted(filenames, key=str.upper):
            if not is_notice_filename(fname):
                continue
            full = (current / fname).resolve()
            if not full.is_file() or full in seen:
                continue
            rel = (rel_dir / fname).as_posix() if rel_dir != Path(".") else fname
            found.append((rel, full))
            seen.add(full)
    return found


def main() -> int:
    parser = argparse.ArgumentParser(description="Generate THIRD_PARTY_NOTICES.txt")
    parser.add_argument("--out", required=True, help="Output file path")
    parser.add_argument(
        "--manifest-path",
        default=str(Path(__file__).resolve().parent.parent / "Cargo.toml"),
        help="Path to workspace Cargo.toml",
    )
    args = parser.parse_args()

    proc = subprocess.run(
        [
            "cargo",
            "metadata",
            "--format-version=1",
            "--locked",
            "--manifest-path",
            args.manifest_path,
        ],
        capture_output=True,
        encoding="utf-8",
        check=True,
    )
    metadata = json.loads(proc.stdout)

    external = [
        pkg for pkg in metadata["packages"] if pkg.get("source") is not None
    ]
    external.sort(key=lambda p: (p["name"].lower(), p["version"]))

    text_pool: dict[str, tuple[str, str]] = {}  # sha256 -> (ref_id, text)
    lines: list[str] = [
        "DoTools — Third-Party Software Notices and Licenses",
        "===================================================",
        "",
        "This distribution of DoTools (licensed under Apache-2.0) bundles or links",
        f"the following {len(external)} third-party Rust crates (and nested C/vendored libraries)",
        "resolved from Cargo.lock. Copyright and permission notices are preserved below.",
        "",
        "1. Package Index",
        "----------------",
    ]

    metadata_only_count = 0
    for pkg in external:
        manifest_path = Path(pkg["manifest_path"])
        crate_dir = manifest_path.parent
        notice_files = find_notice_files(crate_dir, pkg.get("license_file"))
        refs: list[tuple[str, str]] = []
        for rel_name, nf in notice_files:
            try:
                content = nf.read_text(encoding="utf-8", errors="replace").strip()
            except OSError:
                continue
            if not content:
                continue
            digest = hashlib.sha256(content.encode("utf-8")).hexdigest()
            if digest not in text_pool:
                ref_id = f"NOTICE-{len(text_pool) + 1:03d}"
                text_pool[digest] = (ref_id, content)
            else:
                ref_id = text_pool[digest][0]
            refs.append((rel_name, ref_id))

        lic = pkg.get("license") or pkg.get("license_file") or "UNKNOWN"
        repo = pkg.get("repository") or pkg.get("homepage") or ""
        authors = ", ".join(pkg.get("authors") or [])
        if refs:
            ref_summary = ", ".join(f"{name}=[{rid}]" for name, rid in refs)
        else:
            metadata_only_count += 1
            ref_summary = f"spdx-only ({authors})" if authors else "spdx-only"

        entry = f"- {pkg['name']} {pkg['version']} | {lic}"
        if repo:
            entry += f" | {repo}"
        entry += f" | {ref_summary}"
        lines.append(entry)

    lines.extend(
        [
            "",
            "2. Full Third-Party Copyright & License Texts",
            "---------------------------------------------",
            "",
        ]
    )

    for ref_id, text in text_pool.values():
        lines.append(f"===== [{ref_id}] =====")
        lines.append(text)
        lines.append("")

    out_path = Path(args.out)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text("\n".join(lines), encoding="utf-8")
    print(
        f"Generated {out_path} ({len(external)} crates, {len(text_pool)} unique texts, {metadata_only_count} spdx-only)"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
