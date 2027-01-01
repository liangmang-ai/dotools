#!/usr/bin/env python3
"""Generate THIRD_PARTY_NOTICES.txt from locked Cargo metadata and unpacked crate license files.

Zero external Python dependencies; runs identically on macOS and Windows after `cargo build --locked`.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import subprocess
import sys
from pathlib import Path

LICENSE_CANDIDATES = (
    "LICENSE",
    "LICENSE.txt",
    "LICENSE.md",
    "LICENSE-MIT",
    "LICENSE-MIT.txt",
    "LICENSE-MIT.md",
    "LICENSE-APACHE",
    "LICENSE-APACHE.txt",
    "LICENSE-APACHE.md",
    "LICENSE-BSD",
    "LICENSE-ISC",
    "LICENSE-MPL",
    "LICENSE-ZLIB",
    "COPYING",
    "COPYING.txt",
    "NOTICE",
    "NOTICE.txt",
)


def find_notice_files(crate_dir: Path, declared_license_file: str | None) -> list[Path]:
    found: list[Path] = []
    seen: set[Path] = set()
    if declared_license_file:
        p = (crate_dir / declared_license_file).resolve()
        if p.is_file():
            found.append(p)
            seen.add(p)
    if crate_dir.is_dir():
        for entry in sorted(crate_dir.iterdir(), key=lambda x: x.name.upper()):
            if not entry.is_file():
                continue
            upper = entry.name.upper()
            if (
                entry.name in LICENSE_CANDIDATES
                or upper.startswith(("LICENSE", "COPYING", "NOTICE"))
            ):
                resolved = entry.resolve()
                if resolved not in seen:
                    found.append(resolved)
                    seen.add(resolved)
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
        text=True,
        check=True,
    )
    metadata = json.loads(proc.stdout)

    external = [
        pkg for pkg in metadata["packages"] if pkg.get("source") is not None
    ]
    external.sort(key=lambda p: (p["name"].lower(), p["version"]))

    # Deduplicate verbatim license bodies while preserving every crate's exact attribution header.
    text_pool: dict[str, tuple[str, str]] = {}  # sha256 -> (ref_id, text)
    lines: list[str] = [
        "DoTools — Third-Party Software Notices and Licenses",
        "===================================================",
        "",
        "This distribution of DoTools (licensed under Apache-2.0) bundles or links",
        f"the following {len(external)} third-party Rust crates from Cargo.lock.",
        "Each crate's copyright/license notice text is preserved below.",
        "",
        "1. Package Index",
        "----------------",
    ]

    crate_refs: list[tuple[dict, list[tuple[str, str]]]] = []
    for pkg in external:
        manifest_path = Path(pkg["manifest_path"])
        crate_dir = manifest_path.parent
        notice_files = find_notice_files(crate_dir, pkg.get("license_file"))
        refs: list[tuple[str, str]] = []
        for nf in notice_files:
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
            refs.append((nf.name, ref_id))
        crate_refs.append((pkg, refs))
        lic = pkg.get("license") or pkg.get("license_file") or "UNKNOWN"
        repo = pkg.get("repository") or pkg.get("homepage") or ""
        ref_summary = ", ".join(f"{name}=[{rid}]" for name, rid in refs) if refs else "metadata-only"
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
        f"Generated {out_path} ({len(external)} crates, {len(text_pool)} unique license/notice texts)"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
