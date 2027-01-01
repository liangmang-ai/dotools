## Summary

<!-- Briefly describe the problem solved or capability added. -->

## Verification

- [ ] `cargo fmt --all -- --check`
- [ ] `cargo test --workspace --locked`
- [ ] `cargo clippy --workspace --all-targets --locked -- -D warnings`
- [ ] `./scripts/ci-check.sh`
- [ ] `python3 -m unittest benchmarks/test_benchmark.py`

## Security & Architecture Checklist

- [ ] `dotools-mcp` still has zero dependency on `dotools-core` or `dotools-storage`
- [ ] No high-risk permission or deletion bypasses the native GPUI Approval Center
- [ ] No sensitive clipboard / history / reminder body data leaks across privacy grants
