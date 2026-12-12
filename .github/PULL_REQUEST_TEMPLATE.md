## Summary

<!-- Briefly describe what this PR changes and why. -->

## Related Issue

<!-- Link any related issue, e.g. Fixes #123 -->

## Type of Change

- [ ] Bug fix (non-breaking change that fixes an issue)
- [ ] Performance / frame-pacing optimization
- [ ] New feature or launcher improvement
- [ ] Documentation update

## Testing & Verification

<!-- Describe how you tested your changes. For performance PRs, include before/after metrics (Avg FPS, GPU ms, p95/p99, warmed shader cache). -->

- **Test System (CPU / GPU / RAM / OS):**
- **Profile & Resolution:**
- **Commands Run:**
  - [ ] `cargo test --locked` (relevant crates)
  - [ ] `cargo build --release --locked -p victory`
  - [ ] `cargo build --release --locked --manifest-path baslatici/Cargo.toml` *(if launcher changed)*
  - [ ] Visual check in-game (no regressions on **Default / Balanced**)

## Checklist

- [ ] My changes follow the [Asset Policy](docs/asset-policy.md) (no copyrighted game files, dumps, or binaries included).
- [ ] Default visual quality on **Default / Balanced** is preserved (experimental trade-offs are opt-in).
- [ ] Documentation (`README.md` / `docs/compatibility-map.md`) is updated if new settings or user-facing behavior were added.
