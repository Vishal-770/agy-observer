## Summary

<!-- Briefly describe what this PR changes and why. -->

## Changes

- 

## Type of change

- [ ] Bug fix
- [ ] New feature
- [ ] Performance / refactor
- [ ] Documentation / CI

## Checklist

- [ ] No `unsafe` code added (`#![forbid(unsafe_code)]`)
- [ ] Read-only against `~/.gemini/` and zero credential/token leaks
- [ ] No hardcoded fallback models, pool names, or fabricated `$0` prices
- [ ] `cargo fmt --all -- --check` passed
- [ ] `cargo clippy --workspace --all-targets --locked -- -D warnings` passed
- [ ] `cargo test --workspace --locked` passed
- [ ] Tested relevant surface (CLI / TUI / HTML / Plugin / Desktop)
