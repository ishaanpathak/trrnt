# trrnt — recorded project posture

- **Edition:** 2024 (`Cargo.toml`), MSRV 1.85.
- **Async runtime:** tokio (multi-threaded), started once in `main`.
- **No-std:** no — the CLI uses the standard library, filesystem, and sockets.
- **Unsafe policy:** forbidden (`unsafe_code = "forbid"`). No `unsafe` block exists in the crate.
- **Lints:** `[lints.rust]` and `[lints.clippy]` in `Cargo.toml`; `clippy.toml` carries the
  test carve-outs for `unwrap_used`/`expect_used` and the MSRV.
- **Public surface:** binary-only crate; no library target, so there is no published API
  to keep semver-compatible.
- **Tests:** `cargo test --all-targets` (unit tests in modules, CLI/integration tests in
  `tests/`, recorded parity corpus in `tests/fixtures/`).
- **Verification:**
  - `cargo test --all-targets`
  - `cargo clippy --all-targets` (at the lint level configured in `Cargo.toml`)
  - `cargo fmt --check`
- **Network tests:** the live Linux ISO download test is opt-in
  (`tests/linux_iso.rs`, marked `#[ignore]`) and is run by hand with:
  `cargo test --test linux_iso -- --ignored --nocapture`.
