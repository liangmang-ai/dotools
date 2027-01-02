#!/usr/bin/env python3
"""Generate THIRD_PARTY_NOTICES.txt from locked Cargo metadata, unpacked crate license files,
and version-pinned supplemental license texts (`scripts/third_party_licenses/overrides.json`).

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
OVERRIDES_DIR = Path(__file__).resolve().parent / "third_party_licenses"


def is_notice_filename(name: str) -> bool:
    upper = name.upper()
    if upper.endswith(
        (".RS", ".C", ".H", ".CPP", ".CC", ".JS", ".TS", ".PY", ".SH", ".TOML", ".JSON", ".YML", ".YAML")
    ):
        return False
    return upper.startswith(("LICENSE", "LICENCE", "COPYING", "NOTICE", "UNLICENSE")) or upper in (
        "COPYRIGHT",
        "COPYRIGHT.TXT",
        "COPYRIGHT.MD",
        "AUTHORS",
        "AUTHORS.TXT",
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


def load_overrides() -> dict[str, dict]:
    path = OVERRIDES_DIR / "overrides.json"
    if not path.is_file():
        return {}
    return json.loads(path.read_text(encoding="utf-8"))


def target_normal_deps(manifest_path: str, targets: list[str]) -> set[tuple[str, str]]:
    needed: set[tuple[str, str]] = set()
    for target in targets:
        proc = subprocess.run(
            [
                "cargo",
                "tree",
                "--locked",
                "--manifest-path",
                manifest_path,
                "--target",
                target,
                "-p",
                "dotools",
                "--edges",
                "normal",
                "--prefix",
                "none",
                "--format",
                "{p}",
                "--no-dedupe",
            ],
            capture_output=True,
            encoding="utf-8",
            check=True,
        )
        for line in proc.stdout.splitlines():
            parts = line.split()
            if len(parts) >= 2 and parts[1].startswith("v"):
                needed.add((parts[0], parts[1][1:]))
    return needed


def has_substantive_license_terms(text: str) -> bool:
    """Reject overview-only or link-only files (e.g. a Markdown index pointing to URLs)."""
    lower = " ".join(text.lower().split())
    if "permission is hereby granted" in lower:
        return True
    if "permission to use, copy, modify" in lower:
        return True
    if "redistribution and use in source and binary forms" in lower:
        return True
    if "terms and conditions for use, reproduction, and distribution" in lower:
        return True
    if "mozilla public license" in lower and "covered software" in lower:
        return True
    if "boost software license" in lower and "free of charge" in lower:
        return True
    if "provided 'as-is'" in lower or 'provided "as-is"' in lower or "provided “as-is”" in lower:
        return True
    if "this is free and unencumbered software released into the public domain" in lower:
        return True
    if "cc0 1.0 universal" in lower and "statement of purpose" in lower:
        return True
    if "creative commons" in lower and "public domain dedication" in lower:
        return True
    return False


def detect_host_target() -> str:
    proc = subprocess.run(["rustc", "-vV"], capture_output=True, encoding="utf-8", check=True)
    for line in proc.stdout.splitlines():
        if line.startswith("host: "):
            return line.split(": ", 1)[1].strip()
    raise SystemExit("Unable to detect rustc host target")


def main() -> int:
    parser = argparse.ArgumentParser(description="Generate THIRD_PARTY_NOTICES.txt")
    parser.add_argument("--out", required=True, help="Output file path")
    parser.add_argument(
        "--manifest-path",
        default=str(Path(__file__).resolve().parent.parent / "Cargo.toml"),
        help="Path to workspace Cargo.toml",
    )
    parser.add_argument(
        "--strict-targets",
        default="",
        help="Comma-separated target triples whose normal dependencies must all have full license texts",
    )
    parser.add_argument(
        "--strict-host",
        action="store_true",
        help="Enforce 100%% full license text coverage for all normal dependencies of the current rustc host target",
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
    overrides = load_overrides()

    strict_targets = [t.strip() for t in args.strict_targets.split(",") if t.strip()]
    if args.strict_host:
        host = detect_host_target()
        if host not in strict_targets:
            strict_targets.append(host)
    strict_deps = (
        target_normal_deps(args.manifest_path, strict_targets) if strict_targets else set()
    )

    external = [pkg for pkg in metadata["packages"] if pkg.get("source") is not None]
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
    strict_missing: list[str] = []

    for pkg in external:
        name = pkg["name"]
        version = pkg["version"]
        manifest_path = Path(pkg["manifest_path"])
        crate_dir = manifest_path.parent
        notice_files = find_notice_files(crate_dir, pkg.get("license_file"))

        if not notice_files:
            override = overrides.get(f"{name}@{version}")
            if override:
                for entry in override.get("files", []):
                    candidate = (OVERRIDES_DIR / entry["file"]).resolve()
                    if not candidate.is_file():
                        raise SystemExit(
                            f"Missing supplemental license file `{candidate}` for {name}@{version}"
                        )
                    notice_files.append((f"supplemental:{entry['label']}", candidate))

        refs: list[tuple[str, str]] = []
        substantive = False
        for rel_name, nf in notice_files:
            try:
                content = nf.read_text(encoding="utf-8", errors="replace").strip()
            except OSError:
                continue
            if not content:
                continue
            if has_substantive_license_terms(content):
                substantive = True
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
            if not substantive and (name, version) in strict_deps:
                strict_missing.append(f"{name}@{version} ({lic}) [overview-only, no full license terms]")
            ref_summary = ", ".join(f"{rname}=[{rid}]" for rname, rid in refs)
        else:
            metadata_only_count += 1
            if (name, version) in strict_deps:
                strict_missing.append(f"{name}@{version} ({lic})")
            ref_summary = f"spdx-only ({authors})" if authors else "spdx-only"

        entry = f"- {name} {version} | {lic}"
        if repo:
            entry += f" | {repo}"
        entry += f" | {ref_summary}"
        lines.append(entry)

    if strict_missing:
        raise SystemExit(
            "Strict third-party notice coverage FAILED; missing full license texts for release-target crates:\n  - "
            + "\n  - ".join(strict_missing)
        )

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
        f"Generated {out_path} ({len(external)} crates, {len(text_pool)} unique texts, {metadata_only_count} non-release spdx-only)"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
