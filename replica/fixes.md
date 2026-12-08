# Replica-Entrepreneur Fix Plan & Positioning (`zzzzops`)

## Sample & Coverage Disclosure
- **Sample size:** 8 verbatim, URL-linked engineering friction records extracted directly from `david-rzepa/zzzops` GitHub PRs and issues (#790, #789, #788, #787, #710, #709, #706, #693).
- **External source check:** DeepWiki has no index for `david-rzepa/zzzops`; Hacker News Algolia (`hn.algolia.com/api/v1/search?query=zzzops`) returned 0 threads about `david-rzepa/zzzops` (only an unrelated 2018 comment mentioning "ZZTop's"). No reviews or ratings were fabricated; all 8 items come from a single source (`github_issues`), so trends are marked thin per protocol.

## Three Lists (Grounded in GitHub Issue/PR Evidence)
1. **What causes friction:**
   - Python runtime & `.pyc` bytecode caching races during packaging/testing (1 source, [PR #787](https://github.com/david-rzepa/zzzops/pull/787)).
   - Windows file-replacement / heartbeat read access denials and concurrency deadline flakes (2 issues, 1 source: [#710](https://github.com/david-rzepa/zzzops/issues/710), [#693](https://github.com/david-rzepa/zzzops/issues/693), [#709](https://github.com/david-rzepa/zzzops/issues/709)).
   - Reopened test phases capturing implementation paths and integration PRs dropping pre-existing base review subtrees (2 PRs, 1 source: [#790](https://github.com/david-rzepa/zzzops/pull/790), [#789](https://github.com/david-rzepa/zzzops/pull/789)).
2. **What is missing:**
   - First-class single-binary zero-dependency CLI & built-in `bootstrap` command (upstream relies on Python 3.10+ launcher wrappers and multi-step skill prompts).
   - Native stdio MCP server interface so coding agents call deterministic verbs directly via JSON-RPC instead of fragile shell quoting.
3. **What is unsolved:**
   - Deterministic, compiled-in schema & workflow validation before any Git mutation without runtime interpreter overhead or platform file-locking races.

## Top 6 Fix Plan
1. **Single static Rust binary (`zzzzops`)** — `[L]` Zero runtime dependencies, sub-10ms startup, zero `.pyc` cache races.
2. **256 KiB (`262,144` bytes) goal document limit + strict float/int64-safe canonical JSON** — `[S]` Prevents G14-style record ceiling blocks from day one.
3. **Atomic temp-file + rename local writes & Git CAS ref updates** — `[M]` Eliminates Windows policy/heartbeat lock contention.
4. **Built-in `zzzzops bootstrap` with `include_str!` templates** — `[M]` Atomically initializes and validates `.zzzops/` in one command.
5. **Preserved test-scope & base-review-subtree preservation in `integrate`** — `[M]` Ports PR #789 & #790 safety invariants natively.
6. **Built-in `zzzzops mcp` stdio JSON-RPC 2.0 server** — `[M]` Direct structured tool invocation for Claude Code, Codex, and Antigravity.

## Positioning Angle (Recommended)
For autonomous coding agent teams who love `zzzops`'s Git-native goal/review model but hit Python runtime dependencies, `.pyc`/file-lock races, and manual bootstrap/CLI quoting friction, `zzzzops` is a single static Rust binary with built-in `bootstrap`, 256 KiB goal records, atomic CAS/file I/O, and a native MCP server—preserving 100% wire compatibility with the `.zzzops/` and `zzzops/*` Git layout.
Evidence: 8 verbatim GitHub issue/PR friction records across `david-rzepa/zzzops` (single-source thin sample; Apache-2.0 clean-room rebuild).
