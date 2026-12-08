# Contributing to zzzzops

## Local Checks

Run formatting, lints, and the full test suite before opening a pull request:

```sh
cargo fmt --all -- --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
```

## Conventions

- Keep `not_checked != clean` intact in all QualityLayer scanners and reports.
- Preserve deterministic JSON output and structured refusal codes in `src/error.rs`.
- Add integration coverage under `tests/` for new CLI or MCP behaviors.
