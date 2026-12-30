# Contributing to AGY Observer

Thanks for contributing! AGY Observer is built to be fast, accurate, memory-safe, and low-maintenance.

## Project Principles

Please keep these invariants intact in every PR:

1. **Pure safe Rust:** `#![forbid(unsafe_code)]` is enforced workspace-wide. Do not introduce `unsafe` blocks.
2. **Read-only on `~/.gemini/`:** Never modify, lock exclusively, or delete user Antigravity data. Always open external SQLite databases with `?mode=ro`.
3. **Zero hardcoding:** Never hardcode fallback model names, quota pool names, bucket IDs, or fake `$0` prices. Surface unseen values honestly (e.g. `unknown-model-<enum>`, `unpriced`).
4. **Honest measurements:** Preserve `NULL` for unknown token categories. Never silently convert missing fields to `0`.
5. **Respect host themes:** Avoid hardcoded neon/gradient palettes or emoji UI labels. Bind web/plugin UIs to Antigravity `--color-*` tokens, keep TUI on native ANSI defaults, and keep GPUI on semantic `ActiveTheme` tokens.
6. **Zero secret leaks:** Never log, persist, or commit CSRF tokens, OAuth credentials, API keys, emails, or personal home paths.

## Local Development Setup

You only need Rust stable (Edition 2024):

```bash
git clone https://github.com/Vishal-770/agy-observer.git
cd agy-observer
cargo test --workspace --locked
```

Optional — building the native GPUI desktop app (`crates/agy-desktop`, excluded from the default workspace):

```bash
# Fedora: wayland-devel libxkbcommon-devel fontconfig-devel freetype-devel
cargo build --manifest-path crates/agy-desktop/Cargo.toml --release
```

## Before Opening a Pull Request

Run all checks locally so CI passes on the first try:

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

If you touch `crates/agy-desktop/`, also run:

```bash
cargo fmt --manifest-path crates/agy-desktop/Cargo.toml -- --check
cargo clippy --manifest-path crates/agy-desktop/Cargo.toml --all-targets --locked -- -D warnings
cargo test --manifest-path crates/agy-desktop/Cargo.toml --locked
```

## Workflow

1. Branch from `main` (never push directly to `main`).
2. Keep changes focused and include unit or integration tests for new logic.
3. Open a pull request using the PR template.
4. Wait for all required CI checks (`fmt`, `clippy`, `safety`, `test` across Ubuntu/macOS/Windows, and GitGuardian) to pass before merging.

## Reporting Bugs & Requesting Features

Use the issue templates under `.github/ISSUE_TEMPLATE/`. Please **never** paste raw credentials, CSRF tokens, or unredacted `~/.gemini/` transcripts into public issues.
