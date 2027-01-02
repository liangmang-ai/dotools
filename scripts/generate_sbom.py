"""Generate a CycloneDX 1.5 inventory for the target's normal Cargo dependencies."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import subprocess

ROOT = Path(__file__).resolve().parents[1]


def command(*args):
    return subprocess.check_output(args, cwd=ROOT, encoding="utf-8").strip()


def inventory(target):
    # Use Cargo's exact feature selection for the shipping application. Avoid
    # embedding workstation paths from local crates or dev-only dependencies.
    tree = command("cargo", "tree", "--locked", "-p", "dotools", "--target", target,
                   "--edges", "normal", "--prefix", "depth", "--format", "|{p}")
    components = {}
    dependencies = {}
    stack = []
    for line in tree.splitlines():
        match = re.fullmatch(r"(\d+)\|([\w-]+) v(\S+)(?: .*)?", line)
        if not match:
            raise ValueError(f"Unexpected cargo tree output: {line}")
        depth, name, version = match.groups()
        depth = int(depth)
        if depth > len(stack):
            raise ValueError("Missing parent in dependency tree")
        key = f"{name}@{version}"
        component = {"type": "library" if depth else "application", "name": name,
                     "version": version, "bom-ref": key}
        if not name.startswith("dotools-") and name != "dotools":
            component["purl"] = f"pkg:cargo/{key.replace('+', '%2B')}"
        components[key] = component
        dependencies.setdefault(key, set())
        del stack[depth:]
        if stack:
            dependencies[stack[-1]].add(key)
        stack.append(key)
    root = components.pop(stack[0])
    return {
        "bomFormat": "CycloneDX", "specVersion": "1.5", "version": 1,
        "metadata": {
            "component": root,
            "properties": [
                {"name": "dotools:rust-target", "value": target},
                {"name": "dotools:cargo-lock-sha256",
                 "value": hashlib.sha256((ROOT / "Cargo.lock").read_bytes()).hexdigest()},
            ],
        },
        "components": [components[key] for key in sorted(components)],
        "dependencies": [{"ref": key, "dependsOn": sorted(children)}
                         for key, children in sorted(dependencies.items())],
    }


def host():
    return next(line[6:] for line in command("rustc", "-vV").splitlines() if line.startswith("host: "))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    args.out.write_text(json.dumps(inventory(host()), indent=2) + "\n", encoding="utf-8")
