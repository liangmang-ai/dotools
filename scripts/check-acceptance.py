#!/usr/bin/env python3
"""Check the Appendix A matrix against the target's Cargo test discovery output."""

from pathlib import Path
import re
import sys


ROOT = Path(__file__).resolve().parents[1]


def check_matrix(prd, matrix, test_lines):
    appendix = prd.split("## 附录 A", 1)[-1].split("\n## ", 1)[0]
    ids = re.findall(r"^\|\s*(?:\*\*)?([A-Z]+\d+)(?:\*\*)?\s*\|", appendix, re.M)
    if not ids or len(set(ids)) != len(ids):
        raise ValueError("PRD Appendix A is missing, empty or contains duplicate IDs")
    available = {line.strip().removesuffix(": test").split("::")[-1]
                 for line in test_lines if line.strip().endswith(": test")}
    mapped = {}
    for line in matrix.splitlines():
        if not re.match(r"^\|\s*[A-Z]+\d+\s*\|", line):
            continue
        key, tests, gap = (field.strip() for field in line.strip("|").split("|"))
        tests = tests.removesuffix(f' <a id="{key.lower()}"></a>')
        names = re.findall(r"`(\w+)`", tests)
        if key in mapped or not gap or (not names and (tests != "—" or gap == "—")):
            raise ValueError(f"{key} has an invalid or duplicate mapping")
        mapped[key] = names, gap
    if set(ids) != set(mapped):
        raise ValueError(f"Unmapped or obsolete IDs: {sorted(set(ids) ^ set(mapped))}")

    broken = []
    gaps = 0
    for key in ids:
        names, gap = mapped[key]
        state = "核心已覆盖" if gap == "—" else "部分覆盖" if names else "待验证"
        row = next(line for line in appendix.splitlines() if f"**{key}**" in line)
        if f"[{state}](ACCEPTANCE.md#{key.lower()})" not in row or f'id="{key.lower()}"' not in matrix:
            broken.append(f"{key}: expected a linked {state} status")
        missing = set(names) - available
        if missing:
            broken.append(f"{key}: {', '.join(sorted(missing))}")
        if gap != "—":
            gaps += 1
            print(f"  {key} [{'partial' if names else 'uncovered'}] {gap}")
    print(f"PRD Appendix A: {len(ids)} entries, {gaps} with outstanding verification")
    if broken:
        raise ValueError("Acceptance mapping errors:\n" + "\n".join(broken))


if __name__ == "__main__":
    check_matrix((ROOT / "docs/PRD.md").read_text(encoding="utf-8"),
                 (ROOT / "docs/ACCEPTANCE.md").read_text(encoding="utf-8"), sys.stdin)
