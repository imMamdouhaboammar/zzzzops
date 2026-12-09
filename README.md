<div align="center">

<img src="assets/zzzzops-banner.svg" alt="zzzzops — Autonomous Git-Native Software Factory for GitHub Issues & PRs" width="100%" />

<br />

[![Install GitHub App](https://img.shields.io/badge/Install%20GitHub%20App-zzzzops-ff6a00?style=for-the-badge&logo=github)](https://github.com/apps/zzzzops)
[![Release](https://img.shields.io/badge/version-v0.3.0-0f172a?style=for-the-badge)](https://github.com/imMamdouhaboammar/zzzzops/releases/tag/v0.3.0)
[![Setup Page](https://img.shields.io/badge/Live%20Setup-zzzzops--app.fly.dev-1d4ed8?style=for-the-badge)](https://zzzzops-app.fly.dev)
[![License](https://img.shields.io/badge/license-Apache--2.0-15803d?style=for-the-badge)](LICENSE)

**Install on any GitHub repository. Open an Issue or PR. Wake up to a green, reviewed, merge-ready Pull Request — with the Merge button always left to you.**

</div>

---

## Why zzzzops?

Most AI coding bots leave half-finished diffs or require hosting expensive external sandboxes. **`zzzzops`** runs **entirely inside your repository's own GitHub Actions runner** (free on public repositories) and coordinates multi-stage software engineering directly in Git refs:

- **End-to-End Autonomous Delivery:** Turns any GitHub Issue into a designed, implemented, adversarially reviewed, tested, CI-verified Pull Request — and automatically repairs failing CI checks or merge conflicts on PRs.
- **Never Auto-Merges:** Every goal parks at `approve_merge`. Maintainers always hold final approval and the Merge click.
- **Any AI Provider (BYOK):** Plug in **NVIDIA Build**, **OpenAI / Codex**, **Anthropic Claude**, **OpenRouter**, **OpenCode**, **MiniMax**, **Kimi / Moonshot**, **DeepSeek**, **Google Gemini**, **Groq**, **Together**, **xAI**, or any custom OpenAI/Anthropic-compatible endpoint.
- **Fully-Powered Repo-Aware Agent:** Automatically reads your `AGENTS.md`, `CLAUDE.md`, `.cursor/rules/*`, `.agents/skills/*/SKILL.md`, and project manifests (`package.json`, `Cargo.toml`, `pyproject.toml`, `go.mod`) before writing a single line of code, with surgical `edit_file`, `grep_search`, sliced `read_file`, and auto dependency bootstrapping.
- **Zero-Trust Security by Design:**
  - Untrusted code & LLM tool execution run as an isolated OS user (`zzzzops-sandbox`).
  - Your API key **never** enters the agent's environment — it stays inside a localhost-only Key Proxy (`127.0.0.1`) that scrubs `*_API_KEY` from child processes.
  - Scoped GitHub App installation tokens are minted via Actions OIDC (`https://zzzzops-app.fly.dev/token`, without `workflows` write permission) and auto-refreshed every 40 minutes for long-running tasks.
- **Single Static Rust Binary + 15-Tool MCP Server:** Zero external database; all state, leases, reviews, and BM25 project memory live in Git.

---

## 60-Second GitHub App Quickstart

1. **Install the GitHub App:** Visit [github.com/apps/zzzzops](https://github.com/apps/zzzzops) and select your repository.
2. **Merge the Onboarding PR:** `zzzzops` automatically opens a `Set up zzzzops` PR adding `.github/workflows/zzzzops.yml` and `.zzzops/`.
3. **Add Your API Key Secret:** In **Settings → Secrets and variables → Actions**, add `NVIDIA_API_KEY` (or your preferred provider's key).
4. **Open an Issue or PR:** `zzzzops` picks it up automatically, runs the full engineering loop, posts a transparent QualityLayer status report, and leaves a clean, mergeable PR ready for your review.

### Using Any AI Provider

```yaml
- uses: imMamdouhaboammar/zzzzops/action@v0.3.0
  with:
    provider: anthropic # nvidia (default) | openai | codex | anthropic | claude | openrouter | opencode | minimax | kimi | deepseek | gemini | groq | together | xai | custom
    api-key: ${{ secrets.ANTHROPIC_API_KEY }}
    model: claude-sonnet-4-5 # optional override
    # api-base-url: https://your-endpoint.example.com/v1  # for custom providers
    # api-protocol: openai                                # openai | anthropic
```

---

## Contents

- [Architecture](#architecture)
- [Workflow Graphs](#workflow-graphs)
- [Installation & Quickstart](#installation--quickstart)
  - [GitHub Actions Integration](#github-actions-integration)
- [Git-Native State Layout](#git-native-state-layout)
- [Core Subsystems](#core-subsystems)
  - [Integrated QualityLayer](#integrated-qualitylayer)
  - [Autonomous Factory Supervisor & Adapters](#autonomous-factory-supervisor--adapters)
  - [Stability & Bounded Execution](#stability--bounded-execution)
  - [Local Persistent Project Memory](#local-persistent-project-memory)
- [MCP Server & Client Integration](#mcp-server--client-integration)
- [CLI Reference](#cli-reference)
- [Environment Variables](#environment-variables)
- [Exit Codes & Structured Refusals](#exit-codes--structured-refusals)
- [Development & Testing](#development--testing)
- [License & Provenance](#license--provenance)

---

## Architecture

```mermaid
flowchart LR
    subgraph Clients ["Clients & Interfaces"]
        CLI["zzzzops CLI (23 commands)"]
        MCP["zzzzops mcp (15 stdio JSON-RPC 2.0 tools)"]
        AI["AI Clients (Antigravity, Claude, Codex, Cursor, OpenCode)"]
        AI -->|"stdio MCP"| MCP
    end

    subgraph Engine ["Rust Coordination Engine"]
        DAG["DAG Frontier & Policy Evaluator"]
        STAB["Stability Guards (Independence, CrashLoop, Budget, MassExpiry)"]
        MEM["BM25 Project Memory (<= 4,096 B card injection)"]
        QL["QualityLayer (6 ScanKinds, CheckReceipts, Done-means)"]
        SUP["Factory Supervisor (parallel dispatch + lease heartbeats)"]
    end

    subgraph Storage ["Git-Native Store & Runtime"]
        REFS["Git Refs (goal / lease / stack)"]
        WT["Isolated Worktrees (.zzzops/worktrees/g{id})"]
        JSONL["Local JSONL (.zzzops/memory/lessons.jsonl)"]
        HB["Atomic Heartbeat (.zzzops/runtime/factory-heartbeat.json)"]
    end

    subgraph Workers ["Declarative Agent Adapters"]
        AD["claude | codex | gemini | nvidia-parallel | opencode | openreview | script"]
    end

    CLI --> DAG
    MCP --> DAG
    DAG --> STAB
    DAG --> MEM
    DAG --> QL
    DAG -->|"CAS ref updates"| REFS
    SUP -->|"claim / renew / submit"| DAG
    SUP -->|"process-group bounded exec"| AD
    SUP -->|"atomic write"| HB
    AD -->|"isolated edits"| WT
    MEM --> JSONL
```

---

## Workflow Graphs

`templates/default/workflow.json` ships three graphs: `default` (feature delivery), `release` (`approve_start` -> `sync` -> `approve_finish` -> `finish`), and `forward_port` (`prepare` -> `approve` -> `finish`).

```mermaid
flowchart LR
    subgraph Discovery ["Discovery Stage"]
        D["design (agent)"]
        RD["review_design (7 lenses)"]
        AD["adversary_design (agent)"]
        FD["filter_design (agent)"]
        APD["approve_design (human)"]
        D --> RD --> FD
        D --> AD --> FD
        FD --> APD
    end

    subgraph Delivery ["Delivery Stage"]
        BASE["base (op: git.base)"]
        SC["scaffold (agent)"]
        RSC["review_scaffold (agent)"]
        TD["test_design (agent)"]
        RT["review_tests (agent)"]
        IMP["implement (agent)"]
        CHK["run_tests (op: checks.run)"]
        RIMP["review_impl (agent)"]
        FIMP["filter_impl (agent)"]
        INT["integrate (op: git.integrate)"]
        APM["approve_merge (human)"]
        MRG["merge (op: github.merge)"]

        BASE --> SC --> RSC --> TD --> RT --> IMP --> CHK --> RIMP --> FIMP --> INT --> APM --> MRG
    end

    APD -->|"approved"| BASE
```

Built-in deterministic operations (`src/ops/mod.rs`): `git.base`, `checks.run`, `quality.scan`, `git.integrate`, `github.merge`, `git.line_sync`, `git.line_finish`, `git.forward_prepare`, and `git.forward_finish`.

---

## Installation & Quickstart

### Prerequisites

| Requirement | Purpose |
| :--- | :--- |
| Rust toolchain (Edition 2021) | Build the `zzzzops` static binary (`Cargo.toml`) |
| `git` | Batched ref storage, CAS lease updates, and isolated worktrees |
| `gh` (optional) | Required only for `github.merge` and PR integration flows (`ZZZOPS_GH_BIN`) |

### Build

```sh
cargo build --release
./target/release/zzzzops version
```

### GitHub Actions Integration

Add [`templates/github/zzzzops.yml`](templates/github/zzzzops.yml) as `.github/workflows/zzzzops.yml` in your repository and configure the `NVIDIA_API_KEY` repository secret:

```yaml
name: zzzzops
on:
  issues: { types: [opened, reopened] }
  pull_request_target: { types: [opened, synchronize, reopened, ready_for_review] }
  issue_comment: { types: [created] }
permissions:
  contents: read
  id-token: write
concurrency:
  group: zzzzops-${{ github.event.issue.number || github.event.pull_request.number }}
  cancel-in-progress: false
jobs:
  zzzzops:
    if: github.actor != 'zzzzops[bot]'
    runs-on: ubuntu-latest
    timeout-minutes: 120
    steps:
      - uses: actions/checkout@v4
        with: { fetch-depth: 0, persist-credentials: false }
      - uses: imMamdouhaboammar/zzzzops/action@v0.3.0
        with:
          nvidia-api-key: ${{ secrets.NVIDIA_API_KEY }}
```

| Input | Required | Default | Description |
| :--- | :--- | :--- | :--- |
| `nvidia-api-key` | Yes | — | NVIDIA NIM API key (if empty, posts a setup comment and exits `0`) |
| `github-token` | No | `""` | Explicit GitHub token; when omitted, exchanges the job's OIDC JWT at `app-url` |
| `app-url` | No | `https://zzzzops-app.fly.dev` | Gateway base URL for OIDC token exchange |
| `max-workers` | No | `2` | Maximum concurrent factory workers |
| `version` | No | *(action ref / latest)* | `zzzzops` release tag to download and SHA-256 verify |

The composite action ([`action/action.yml`](action/action.yml)) verifies the `zzzzops` release tarball SHA-256 checksum, isolates worker execution under the unprivileged `zzzzops-sandbox` user, and keeps `NVIDIA_API_KEY` out of child processes behind a localhost-only proxy ([`action/agent/key-proxy.ts`](action/agent/key-proxy.ts)).

For self-hosting the `zzzzops-app` OIDC/webhook gateway or registering your own GitHub App, see [`docs/github-app.md`](docs/github-app.md).

### Initialize a Repository & Run a Goal

```sh
# 1. Bootstrap .zzzops/POLICY.json, workflow.json, and 25 embedded prompts
./target/release/zzzzops bootstrap --commit

# 2. Verify repository, policy, worktrees, leases, scanners, and stability state
./target/release/zzzzops doctor

# 3. Create a durable Git-native goal
cat <<'EOF' > goal.json
{
  "title": "Add rate-limit headers to API responses",
  "spec": "Emit X-RateLimit-Remaining and Retry-After on HTTP 429 responses.",
  "priority": 1
}
EOF
./target/release/zzzzops new --file goal.json

# 4. Inspect eligible actions, human decisions, and active leases
./target/release/zzzzops next --json

# 5. Inspect available adapters and execute one bounded factory pass
./target/release/zzzzops factory adapters
./target/release/zzzzops factory run --adapter script --stop-when-idle
```

### Failure Path & Structured Refusal Envelope

Mutating and read commands emit deterministic JSON refusal envelopes with non-zero exit codes when a precondition fails (e.g., stale decision fingerprint, active lease collision, or open policy branch):

```json
{
  "ok": false,
  "error": {
    "code": "fp_mismatch",
    "message": "stale question",
    "details": {
      "expected": "v1:abc"
    },
    "hint": "re-run next"
  },
  "coordinator": {}
}
```

Re-run `zzzzops next --json` to read the current fingerprint or lease state before retrying.

---

## Git-Native State Layout

| Location | Kind | Purpose |
| :--- | :--- | :--- |
| `refs/heads/<ns>/goal/g<id>` | Git ref | Durable goal document, node records, and review artifacts (default `<ns>` = `zzzops`) |
| `refs/heads/<ns>/lease/g<id>/<node>` | Git ref | Ephemeral worker lease updated via compare-and-swap (CAS) |
| `refs/heads/<ns>/stack/g<id>` | Git ref | Stacked delivery branch per goal |
| `.zzzops/POLICY.json` | Repo file | Schema v2 policy: verification commands, leases, parallelism, quality, memory, stability, routing |
| `.zzzops/workflow.json` | Repo file | Declarative workflow DAG (`default`, `release`, `forward_port`) |
| `.zzzops/prompts/*.md` | Repo files | Embedded stage and review-lens prompts |
| `.zzzops/worktrees/g<id>` | Local dir | Isolated Git worktree per goal |
| `.zzzops/memory/lessons.jsonl` | Local file | Persistent project memory store |
| `.zzzops/runtime/factory-heartbeat.json` | Local file | Atomic supervisor watchdog telemetry |

Synchronization uses single-pass `ls-remote`, conditional `fetch`, `for-each-ref`, `git cat-file --batch`, and content-addressed prompt caching. Pass `--offline` or set `ZZZOPS_OFFLINE=1` to skip remote Git network fetches.

---

## Core Subsystems

### Integrated QualityLayer

Changed-file security, health, and review scanning (`src/quality/`) with cryptographic receipts and contract tracking.

| `ScanKind` | Built-in Rust Engine | Optional External SARIF / CLI Tool |
| :--- | :--- | :--- |
| `secrets` | Token & credential scanner with strict redaction | `betterleaks` |
| `dependencies` | Dependency manifest inspection | `osv-scanner` |
| `workflows` | GitHub Actions workflow security guards | `zizmor` |
| `code` | Changed-file static checks | `opengrep` |
| `health` | Code-health checks | `qlty` |
| `review` | Diff review integration | `openreview` |

**Core Invariants:**
- **`not_checked != clean`**: Every scan reports one of five states — `clean`, `findings`, `not_needed`, `not_checked`, or `off`. Missing, skipped, or timed-out external scanners report `not_checked`, never `clean`.
- **`CheckReceipt` Standing**: Receipts are cryptographically hashed against the goal's `code_tree` and verified as `valid`, `stale_code_changed`, or `tampered_hash`.
- **Human-Only `attest`**: `done-means` parses acceptance points from `design.doc` (falling back to `goal.spec`). Points classified as `user` require explicit human attestation via `zzzzops attest`.

```sh
zzzzops quality scan --goal 1
zzzzops quality receipts 1
zzzzops done-means 1
zzzzops attest 1 done:2 "Verified in staging" --evidence docs/staging-proof.txt
```

### Autonomous Factory Supervisor & Adapters

`src/factory/supervisor.rs` dispatches parallel workers across eligible DAG nodes, renews leases on heartbeat intervals, cancels workers on input drift, updates `.zzzops/runtime/factory-heartbeat.json` atomically, and handles graceful `SIGINT`/`SIGTERM` shutdown.

| Adapter ID | Default Program | Default Args | Default Timeout | Output Mode |
| :--- | :--- | :--- | :--- | :--- |
| `claude` | `claude` | `-p --output-format json` | `1,800,000 ms` | `file_or_stdout_json` |
| `codex` | `codex` | `exec` | `1,800,000 ms` | `file_or_stdout_json` |
| `gemini` | `gemini` | `-p` | `1,800,000 ms` | `file_or_stdout_json` |
| `nvidia-parallel` | `bun` | `run` | `360,000 ms` | `stdout_json` |
| `opencode` | `opencode` | `run` | `1,800,000 ms` | `file_or_stdout_json` |
| `openreview` | `openreview` | `review --dry-run` | `600,000 ms` | `file_or_stdout_json` |
| `script` | `sh` | *(none)* | `600,000 ms` | `file_or_stdout_json` |

Override or add custom adapters under `settings.factory.adapters` in `.zzzops/POLICY.json`.

```sh
zzzzops factory tick --max-workers 4 --adapter claude
zzzzops factory run --adapter codex --interval-ms 2000 --stop-when-idle
zzzzops factory status
```

### Stability & Bounded Execution

Implemented in `src/exec.rs`, `src/fs_lock.rs`, and `src/engine/stability.rs`:

- **Bounded Subprocesses**: Hard wall-clock timeouts with Unix process-group (`setpgid` + `killpg`) termination and bounded `stdout`/`stderr` capture caps.
- **Advisory File Locking**: PID-aware locks with jittered exponential backoff.
- **Runtime Circuit Breakers** (defaults in `templates/default/POLICY.json`):

| Guard | Default Setting | Refusal Code |
| :--- | :--- | :--- |
| Consecutive failure breaker | `max_consecutive_failures: 3` | `crash_loop` |
| Per-node attempt cap | `max_attempts_per_node: 12` | `budget_exceeded` |
| Per-goal attempt cap | `max_total_attempts_per_goal: 60` | `budget_exceeded` |
| Mass lease expiry detector | `mass_expiry_threshold: 3` | `mass_expiry` |
| Independent review enforcement | `allow_self_review: false`, `strict_provider_independence: false` | `independence` |

### Local Persistent Project Memory

Idempotent JSONL store at `.zzzops/memory/lessons.jsonl` (`src/memory/store.rs`) supporting five kinds (`lesson`, `failure`, `decision`, `pattern`, `security`), pure-Rust BM25 lexical and file-path relevance ranking, JSONL export/import, and bounded task-card injection (`<= 4,096` bytes, default `inject_top_k: 3`).

```sh
zzzzops memory add \
  --kind lesson \
  --title "Guard CAS updates" \
  --body "Always renew leases before pushing review artifacts" \
  --tag git --path src/git/store.rs
zzzzops memory search "CAS lease" --path src/git/store.rs --limit 5
zzzzops memory list --kind lesson --limit 20
zzzzops memory export lessons-backup.jsonl
zzzzops memory import lessons-backup.jsonl
```

---

## MCP Server & Client Integration

### One-Command Client Setup

`zzzzops integrate` registers the `zzzzops mcp` stdio server and installs the embedded `~/.agents/skills/zzzzops/SKILL.md` across supported AI clients (`antigravity`, `claude`, `codex`, `cursor`, `opencode`):

```sh
zzzzops integrate                        # configure all detected clients
zzzzops integrate --client claude --dry-run
zzzzops integrate --client cursor --skip-skill
zzzzops integrate --uninstall
```

### Exposed MCP Tools (`zzzzops mcp`)

Protocol version `2024-11-05` over line-delimited JSON-RPC 2.0 stdio (`src/mcp.rs`):

| Tool | Required Inputs | Description |
| :--- | :--- | :--- |
| `zzzzops_bootstrap` | *(none)* | Initialize `.zzzops/` policy, workflow, and prompts |
| `zzzzops_next` | *(none)* | List eligible actions, human items, waiting nodes, and running leases |
| `zzzzops_show` | `goal` | Inspect one goal document and node frontier states |
| `zzzzops_validate` | *(none)* | Validate repository policy, workflow DAG, and goal documents |
| `zzzzops_new` | `title`, `spec` | Create a durable Git-native goal |
| `zzzzops_start` | `goal`, `node`, `holder` | Claim a workflow node lease or execute a deterministic op node |
| `zzzzops_submit` | `goal`, `node`, `attempt`, `holder` | Submit node output JSON (or `blocked` payload) and optional markdown artifact |
| `zzzzops_renew` | `goal`, `node`, `attempt` | Renew an active lease and detect input drift |
| `zzzzops_abandon` | `goal`, `node`, `attempt` | Release an active lease so another worker can reclaim it |
| `zzzzops_answer` | `goal`, `node`, `fp`, `answer` | Record a fenced human decision or approval |
| `zzzzops_quality_scan` | *(none)* | Run changed-file QualityLayer scanners (`goal`, `base` optional) |
| `zzzzops_attest` | `goal`, `point`, `text` | Record a human attestation on a `user`-classified Done-means point |
| `zzzzops_memory` | `action` (`add` \| `search` \| `list`) | Add, BM25-search, or list persistent project memories |
| `zzzzops_doctor` | *(none)* | Inspect Git, policy, worktrees, leases, scanners, and stability state |
| `zzzzops_factory_tick` | *(none)* | Run one bounded parallel factory dispatch tick |

---

## CLI Reference

### Global Flags

Global flags are accepted before or after any subcommand (`src/cli/mod.rs`):

| Flag | Default | Description |
| :--- | :--- | :--- |
| `--remote <NAME>` | `origin` | Git remote name |
| `--integration <BRANCH>` | from policy (`main`) | Integration branch override |
| `--repo <PATH>` | current working directory | Repository or worktree directory |
| `--policy-ref <REF>` | *(none)* | Read-only policy ref preview (blocked on mutating commands) |
| `--namespace <PREFIX>` | `zzzops` | Git ref namespace prefix |
| `--json` | `false` | Emit machine-readable JSON output |
| `--offline` | `false` | Skip remote Git network fetches |

### Subcommands

| Command | Purpose |
| :--- | :--- |
| `bootstrap` | Write and validate `.zzzops/` from embedded templates (`--dir`, `--dry-run`, `--force`, `--commit`) |
| `next` | Show prioritized eligible actions, human decisions, waiting nodes, and active leases |
| `show` | Inspect one goal document, node states, and commit tip |
| `new` | Create a durable Git-native goal from `--file <goal.json>` |
| `start` | Claim a node lease (`--as <provider:label>`, `--reclaim`, `--force`) or run an op |
| `submit` | Submit agent node outputs (`--attempt`, `--as`, `--output`, `--blocked`, `--artifact`) |
| `renew` | Renew an active lease and check for input drift (`--attempt`) |
| `abandon` | Release an active lease (`--attempt`, `--force`, `--note`) |
| `answer` | Record a fenced human decision or approval |
| `reopen` | Reopen a finished node for re-execution |
| `edit` | Preview or apply atomic edits across one or more goals |
| `validate` | Validate repository policy, workflow DAG, environment, or goals |
| `release` | Manage numbered release lines and insertable maintenance releases |
| `hotfix` | Start a production hotfix line |
| `quality` | Run `scan`, `receipts`, or `done-means` subcommands |
| `done-means` | Parse Done-means contract points for a goal |
| `attest` | Record a human attestation (`--by`, `--evidence`) |
| `memory` | Run `add`, `search`, `list`, `export`, or `import` on `.zzzops/memory/lessons.jsonl` |
| `factory` | Run `tick`, `run`, `status`, or `adapters` |
| `doctor` | Run repository, worktree, lease, scanner, and stability diagnostics |
| `integrate` | Install or remove MCP configs and `SKILL.md` for AI clients |
| `mcp` | Start the stdio JSON-RPC 2.0 MCP server |
| `version` | Print engine build ID (`0.2.0 rust-native`) and all 17 declared capabilities |

---

## Environment Variables

| Variable | Scope | Description |
| :--- | :--- | :--- |
| `ZZZOPS_OFFLINE` | Store | Set to `1` to skip remote Git network fetches |
| `ZZZOPS_NOW` | Engine | Override current timestamp (ISO-8601) for deterministic testing |
| `ZZZOPS_TRACE` | Git / `gh` | Enable subprocess command tracing |
| `ZZZOPS_GH_BIN` | Ops | Override `gh` CLI binary path |
| `ZZZOPS_CHECK_TIMEOUT_MS` | Checks | Override verification command timeout in milliseconds |
| `ZZZOPS_BUILTIN_SCANNERS_ONLY` | QualityLayer | Skip external SARIF scanner binaries and run built-in Rust scanners only |
| `ZZZOPS_TOOL_HOME` | QualityLayer | Custom directory for pinned external scanner binaries |
| `ZZZOPS_ADAPTER_CMD` | Factory (`script`) | Command executed by the `script` adapter |
| `ZZZOPS_NVIDIA_PARALLEL_SCRIPT` | Factory | Custom script path for the `nvidia-parallel` adapter |
| `NVIDIA_PARALLEL_MODEL` / `NVIDIA_PARALLEL_FALLBACK_MODEL` / `NVIDIA_PARALLEL_MAX_TOKENS` | Factory | Model and token overrides for `nvidia-parallel` |
| `OPENREVIEW_PR` / `OPENREVIEW_REPO` / `OPENREVIEW_BRANCH` / `OPENREVIEW_APPLY` | Quality / Factory | Target PR/repo context for `openreview` |
| `ZZZOPS_GOAL`, `ZZZOPS_NODE`, `ZZZOPS_ATTEMPT`, `ZZZOPS_HOLDER`, `ZZZOPS_WORKTREE`, `ZZZOPS_CARD_FILE`, `ZZZOPS_OUT_FILE`, `ZZZOPS_BLOCKED_FILE`, `ZZZOPS_ARTIFACT_FILE` | Worker env | Injected automatically by the supervisor into spawned adapter processes |

---

## Exit Codes & Structured Refusals

Defined in `src/error.rs`:

| Exit Code | Category | Refusal Codes |
| :---: | :--- | :--- |
| `0` | Success | — |
| `1` | Structured refusal | `usage`, `validation`, `not_found`, `not_ready`, `independence`, `workspace_busy`, `capacity`, `budget_exceeded`, `crash_loop`, `mass_expiry`, `goal_held`, `goal_closed`, `lease_held`, `dirty_worktree`, `sync_refused`, `test_freeze`, `checkpoint_required`, `goal_changed`, `fp_mismatch`, `goal_rewritten`, `goal_deleted`, `too_large`, `wrong_integration_branch`, `engine_too_old`, `engine_bug`, `op_error`, `environment`, `conflict`, `commit_subject`, `test_commit_type`, `preview_stale` |
| `2` | Remote / Push error | `remote`, `push_refused` |
| `3` | CAS race lost | `claim_lost`, `superseded`, `contention` |
| `4` | Policy block | `policy_branch`, `policy_invalid`, `not_bootstrapped`, `legacy_policy` |

---

## Development & Testing

```sh
# Run unit tests and all 8 end-to-end integration suites
cargo test

# Build optimized release binary (thin LTO, single codegen unit, stripped)
cargo build --release
```

| Directory | Contents |
| :--- | :--- |
| `src/cli/` | 23 CLI commands, global flags, and AI client integrator |
| `src/engine/` | Frontier DAG evaluator, task cards, records, renderer, stability guards |
| `src/factory/` | Parallel supervisor, heartbeat telemetry, 7 declarative agent adapters |
| `src/git/` | Batched Git runner, CAS ref store, leases, isolated worktrees, `gh` wrapper |
| `src/ops/` | 9 deterministic built-in workflow operations |
| `src/quality/` | 6 changed-file scanners, SARIF parser, `CheckReceipt`, `Done means` & `attest` |
| `src/memory/` | JSONL memory store with BM25 lexical/path retrieval |
| `src/schema/` | Policy, workflow, and goal validators |
| `src/mcp.rs` | 15-tool stdio JSON-RPC 2.0 MCP server |
| `tests/` | 8 integration suites (`e2e_bootstrap_validate`, `e2e_edit_and_releases`, `e2e_factory_supervisor`, `e2e_goal_lifecycle`, `e2e_leases_and_concurrency`, `e2e_memory_and_stability`, `e2e_quality_layer`, `integrate_test`) |

---

## License & Provenance

Licensed under the [Apache License 2.0](LICENSE).

Clean-room Rust implementation grounded against `david-rzepa/zzzops` (`v3.1.0`, commit `9972a52`) with integrated native QualityLayer capabilities inspired by `maxritter/qualitylayer`.
