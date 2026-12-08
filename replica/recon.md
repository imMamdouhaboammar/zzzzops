# Architectural Reconnaissance: `david-rzepa/zzzops` (v3.1.0, `9972a52`)

## Summary
`david-rzepa/zzzops` is a Git-native deterministic workflow coordination engine for autonomous coding agents. Goal state, lease locks, and stacked PR worktrees live directly as Git branches (`<ns>/goal/g<id>`, `<ns>/lease/g<id>/<node>`, `<ns>/work/g<id>`, `<ns>/stack/g<id>`), synchronized with atomic compare-and-swap (`--force-with-lease`) pushes and `gh` CLI wrappers.

## Core Subsystems Dissected
1. **Canonical JSON & Hashing (`canon.py`, `fingerprint.py`)**:
   - Strict sorted-key compact UTF-8 JSON (`canonical`), SHA-256 hex digest (`H`), and 2-space indented `goal.json` serialization.
   - Explicit rejection of JSON floats (`f64`) and integers exceeding `2^53 - 1`.
   - Deterministic `ZZZOPS_NOW` time override for reproducible timestamps.
   - `v1` fingerprints over checkpoint `change`, artifact `blob`, or `sha256` of canonical value; `fp_selected` aggregates map-valued `deps.*` inputs.
2. **Git-Native Store & Lease CAS (`store.py`, `leases.py`, `worktree.py`)**:
   - Per-goal JSON document on `refs/heads/<ns>/goal/g<id>` with `Outcome:` and `Engine:` commit trailers.
   - Empty-tree lease commits on `refs/heads/<ns>/lease/g<id>/<node>` with structured trailers (`Goal`, `Node`, `Attempt`, `Holder`, `Reason`, `Timeout`, `Work`, `Input-Fp`, `Fp-Parts`, `Prompt`, `Nonce`) and `zzzops lease|renew|abandon` subjects.
   - Isolated per-goal worktrees under `.zzzops/worktrees/g<id>` with `.zzzops/reviews/` exclusion when computing `code_tree` and PR commits.
3. **Two-Pass Frontier & Findings Graph (`frontier.py`, `records.py`, `schemas.py`)**:
   - Topological DAG evaluation over `default`, `release`, and `forward_port` graphs.
   - Pass 1 resolves inputs and staleness via `input_fp`; Pass 2 overlays live findings (`material: true` vs filter `verdicts` `keep`/`note`), dispute escalation (`rounds >= 2` -> `needs_human`), `owner question:` blocking, `round_budget` (default 10) vs legacy budget (`3 * agent_nodes`), and lease capacity.
   - Numeric `ReleaseId` ordering (`2.1 < 2.10`, stripping trailing zeros like `2.0` -> `2`).
4. **Deterministic Progressive Disclosure (`card.py`, `render.rs`)**:
   - Agent task cards (`start`) bounded to `4,096` bytes via ordered shrinking that never corrupts checkpoint views.
   - Portfolio `next` output bounded to `8,192` bytes unless `--all` is passed.
5. **Deterministic Ops (`ops/*.py`)**:
   - `git.base`, `checks.run`, `git.integrate`, `github.merge`, `git.line_sync`, `git.line_finish`, `git.forward_prepare`, `git.forward_finish`.

## Upstream Evidence
All file digests and Git blob SHAs are recorded in [evidence.json](file:///Users/mamdouhaboammar/Documents/M-Research/zzzzops/replica/evidence.json).
