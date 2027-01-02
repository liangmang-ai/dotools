## Summary

<!-- Briefly describe the problem solved or capability added. -->

## Self-review

- [ ] I reviewed the complete diff, including interactions with other changes and the failure or rollback path.
- [ ] I reproduced the reported behavior and checked that the new tests cover the intended user outcome.
- [ ] I checked whether README.md, README_EN.md, screenshots, ROADMAP.md or CHANGELOG.md need updates.

<!-- Record findings, remaining risks and links to related changes. Resolve every review thread before merging. -->

## Desktop verification

<!-- For UI changes attach a short recording. Give the OS version, inputs, expected and observed results. Mark untested platforms and explain missing evidence. Label automated tests separately. -->
- Windows
- macOS

## Verification

- [ ] `cargo fmt --all -- --check`
- [ ] `cargo test --workspace --locked`
- [ ] `cargo clippy --workspace --all-targets --locked -- -D warnings`
- [ ] `./scripts/ci-check.sh`
- [ ] `python3 -m unittest benchmarks/test_benchmark.py`

## Security & Architecture Checklist

- [ ] `dotools-mcp` still has zero dependency on `dotools-core` or `dotools-storage`
- [ ] Changes respect the MCP read-only switch, permission checks, locks and revision checks
- [ ] No sensitive clipboard / history / reminder body data leaks across privacy grants
