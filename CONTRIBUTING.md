# Contributing to Khyzro VIctory

Thank you for your interest in contributing to **Khyzro VIctory**! Bug reports, performance measurements on different GPUs, launcher improvements, and runtime/HLE fixes are all welcome.

> [!IMPORTANT]
> **Strict Asset Policy:** Never include, upload, or link to copyrighted game files, decrypted archives, shaders extracted from a title, or prebuilt game binaries in issues, pull requests, or commits. See [docs/asset-policy.md](docs/asset-policy.md).

---

## How to Contribute

### Reporting Bugs
Before opening a new issue, please search existing issues to avoid duplicates. When filing a [Bug Report](.github/ISSUE_TEMPLATE/bug_report.md), include:
- Your **GPU, CPU, RAM, and Windows version** (plus GPU driver version)
- Which **Launcher profile** and resolution you used (`Default / Balanced` vs. `Performance (Experimental)`)
- Clear **steps to reproduce**
- The relevant snippet from `player.log` (under `%LOCALAPPDATA%\Khyzro\Launcher` or `preparation\benchmarks\player-live\sessions`)

### Suggesting Features or Optimizations
Use the [Feature Request](.github/ISSUE_TEMPLATE/feature_request.md) template to describe the problem you want to solve, your proposed approach, and any visual or compatibility trade-offs.

### Submitting a Pull Request

1. **Fork & Branch:** Create a focused branch from `main` (e.g. `fix/audio-dsp-gain` or `feat/launcher-profile-ui`).
2. **Keep Changes Scoped:** One logical fix or feature per PR makes review much faster.
3. **Follow Project Standards:**
   - Use the pinned Rust toolchain in `rust-toolchain.toml`.
   - Keep default visual fidelity intact on **Default / Balanced** — aggressive or experimental visual shortcuts belong behind opt-in settings or **Performance (Experimental)**.
   - Include unit tests for new logic (especially loader patches, HLE modules, DXIL passes, or launcher settings serialization).
4. **Verify Locally on Windows:**
   ```powershell
   # Run tests for the crates you touched
   cargo test --locked -p victory-hle
   cargo test --locked -p victory-loader
   cargo test --locked -p victory-dxil

   # Build release runtime and launcher
   cargo build --release --locked -p victory
   cargo build --release --locked --manifest-path baslatici/Cargo.toml
   ```
5. **Performance Changes Require Evidence:** If your PR claims a performance or frame-pacing improvement, include before/after measurements (average FPS, active GPU time, 95th/99th percentile or worst frame time) with a warmed shader cache (`0` pending PSOs) and confirm there are no visual regressions.
6. **Open the PR:** Fill out the pull request template clearly and link any related issue.

## Code Layout

- `apps/victory/` — CLI entry point and runtime startup wiring
- `crates/victory-gpu/` — Direct3D 12 command translation, memory/pool management, descriptor heaps, frame pacing
- `crates/victory-shader/` & `crates/victory-dxil/` — Console shader translation and DXIL optimization passes
- `crates/victory-hle/` — High-level emulation of Xbox Series system, audio (`AcpHal`, `xapu`, `chad`), storage, and input APIs
- `crates/victory-loader/` — PE image loading, memory patches, resolution/pool scaling
- `baslatici/` — **Khyzro Launcher** GUI (`egui`) and profile management
- `docs/` — Compatibility map and asset policy

## License

By contributing, you agree that your contributions will be licensed under the same [GPL-3.0](LICENSE) license as the project.
