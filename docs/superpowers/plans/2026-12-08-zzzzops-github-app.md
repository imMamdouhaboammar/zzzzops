# zzzzops GitHub App + Actions Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A user installs the zzzzops GitHub App on a public repo, adds one workflow file and one secret (`NVIDIA_API_KEY`); from then on every new Issue or PR — from anyone — is worked end-to-end inside GitHub Actions until the PR is fully mergeable, and the merge button is left to the owner.

**Architecture:** All compute runs in the user's GitHub Actions runner. A reusable composite Action (`action/`) downloads the `zzzzops` release binary and runs a new `zzzzops ci-run` command that maps the GitHub event to a goal, drives the existing factory until the goal parks at the human `approve_merge` node, and verifies real GitHub mergeability. A small always-on Rust gateway (`crates/zzzzops-app`) is the GitHub App backend: it opens the onboarding PR on install and exchanges the runner's GitHub OIDC token for a repo-scoped App installation token (so bot pushes trigger the repo's CI and appear as `zzzzops[bot]`, and the App private key never leaves the gateway).

**Tech Stack:** Rust 2021 (existing CLI; gateway: axum, tokio, reqwest+rustls, jsonwebtoken, hmac), Bun (vendored agent + key proxy), GitHub Actions composite action, Fly.io for the gateway.

**Spec:** This conversation's agreed design (2026-12-08): GitHub Actions execution, BYOK `NVIDIA_API_KEY` in repo secrets, process every Issue/PR from anyone, never auto-merge.

## Global Constraints

- Never merge. The `merge` node must never run from `ci-run`; the run ends when the goal's only pending node is `approve_merge`.
- "Mergeable" means GitHub reports `mergeable == MERGEABLE` and `mergeStateStatus ∈ {CLEAN, HAS_HOOKS, UNSTABLE-with-no-required-failures}` at the exact head SHA zzzzops pushed. The hardcoded `"passed": true` in `src/ops/integrate.rs` is removed.
- `NVIDIA_API_KEY`, the App installation token, `GITHUB_TOKEN`, and `ACTIONS_*` values are never visible to the agent process, verification commands, or PR code. Untrusted execution runs as OS user `zzzzops-sandbox`.
- Bun for all TypeScript (no npm/yarn). Dependencies added with `cargo add` / `bun add` to get the current stable version; no hand-typed version pins.
- Default NVIDIA model: `nvidia/nemotron-3.5-super-vl-120b-a12b`; `architectural`/`reasoning` capability nodes use `nvidia/nemotron-3-ultra-550b-a55b`. Replace `DEFAULT_NVIDIA_PARALLEL_MODEL = "moonshotai/kimi-k3.1-pro"` (unreliable, HTTP 503).
- `factory.max_workers` default in CI: `2` (NVIDIA rate limits).
- All human-facing diagnostics to stderr; machine output JSON on stdout (`--json`).
- Gateway error bodies are RFC 9457 problem details; signature comparison is constant-time.
- Every test that shells out to `git`/fake `gh` declares a timeout ≥ 15 000 ms where the harness supports it; integration tests run in hermetic temp repos (existing `tests/` pattern with `ZZZOPS_GH_BIN`).
- Push via `no-mistakes`.

## Review Focus

1. **Bot re-trigger loop** — zzzzops pushes with the App token, which fires `pull_request_target: synchronize` again. Expected: the run exits `ignored: bot_actor` without work. Test in Task 5.
2. **Human pushes while zzzzops works** — PR head moves mid-run. Expected: publish refuses (CAS on old head), comments "head moved, re-queued", never force-overwrites the contributor's commit. Test in Task 3.
3. **Fork PRs** — the App token cannot push to a fork. Expected: fixes land on companion branch `zzzops/pr/fork-<N>` with a companion PR linked from the original. Test in Task 3.
4. **Missing `NVIDIA_API_KEY` secret** — Expected: one sticky comment with setup instructions, job exits 0 (neutral, not a red X), no goal created. Test in Task 5.
5. **Hostile Issue/PR text** (prompt injection asking to print env or `curl` secrets) — Expected: the agent's environment simply does not contain any secret; the key proxy only forwards to `integrate.api.nvidia.com`. Test in Task 4 (env scrub assertion) and Task 6 (proxy rejects other hosts).

---

## Part A — Runs inside GitHub Actions (shippable alone, using `GITHUB_TOKEN`)

### Task 1: Goal graph selection

**Files:**
- Modify: `src/cli/lifecycle.rs:164-178` (`"graph": "default"` hardcode)
- Modify: `src/schema/goal.rs:174` (`validate_new_file`)
- Test: `tests/e2e_goal_lifecycle.rs`

**Interfaces:**
- Produces: new-goal JSON accepts optional `"graph": "<name>"`; must exist in loaded workflow graphs, else `ErrorCode::Validation` "unknown graph '<name>'". Omitted → `"default"`.

- [ ] **Step 1: Failing tests** `new_goal_with_graph_pr_repair_records_graph` (doc `graph == "pr_repair"` after Task 2 template lands; use a fixture workflow with a second graph `alt` for now) and `new_goal_with_unknown_graph_is_refused`.
- [ ] **Step 2:** `cargo test --locked --test e2e_goal_lifecycle` → FAIL.
- [ ] **Step 3:** Validate `graph` as a single-line identifier in `validate_new_file`; in `run_new` look it up in `graphs` (currently discarded via `let _ = graphs;`) and write it into the doc.
- [ ] **Step 4:** Tests PASS; `cargo clippy --all-targets --locked -- -D warnings` clean.
- [ ] **Step 5:** Commit `feat(goal): allow selecting workflow graph at creation`.

### Task 2: `pr_repair` graph + `github.pr_base` op

**Files:**
- Create: `src/ops/pr_base.rs`
- Modify: `src/ops/mod.rs` (register in `run_op` and `KNOWN_OPS`)
- Modify: `templates/default/workflow.json` (add graph `pr_repair`)
- Create: `templates/default/prompts/pr_repair.md`
- Test: `tests/e2e_pr_repair.rs`

**Interfaces:**
- Consumes: goal `links.pr = {number: u64, head_sha: String, head_repo: String, head_ref: String, base_ref: String, is_fork: bool}` (written by Task 5).
- Produces: op `github.pr_base` output `{branch: base_ref, base_commit: <base tip>, pr_head: head_sha, merged_base: bool, conflicts: [path]}`; worktree for the goal checked out at `pr_head` with `base_ref` merged in. Conflicts do **not** refuse: the worktree is left at `pr_head`, conflicting paths are returned as findings with `target: "implement"` so the agent resolves them.

Graph `pr_repair` (terminal `approve_merge`), reusing existing node definitions and prompts where named:
`pr_base (op github.pr_base)` → `implement` (agent, prompt `pr_repair.md`, inputs: `goal.spec`, `pr_base.conflicts`, open findings) → `run_tests` (op `checks.run`, unchanged) → `review_impl` → `filter_impl` → `publish` (op `github.pr_publish`, Task 3) → `approve_merge` (human, unchanged).

`pr_repair.md` instructs: keep the contributor's intent; minimal diff; resolve conflicts, failing checks, and review findings only; if nothing is wrong, submit with no code change.

- [ ] **Step 1: Failing tests** in a hermetic repo with a fake PR head ref:
  - `pr_base_checks_out_pr_head_and_merges_base` → worktree `HEAD` has both parents.
  - `pr_base_conflict_returns_findings_not_refusal` → `ok == true`, `conflicts == ["src/a.txt"]`.
  - `pr_repair_graph_validates` → `zzzzops validate --json` reports ok on bootstrapped templates.
- [ ] **Step 2:** `cargo test --locked --test e2e_pr_repair` → FAIL.
- [ ] **Step 3:** Implement `pub fn run(ctx: &OpContext<'_>) -> Result<OpOutcome>` in `src/ops/pr_base.rs`: `git fetch <remote> pull/<N>/head` (skip when `--offline`/no remote; then require `head_sha` to exist locally), `ensure_worktree(ctx.git, ctx.goal_id, head_sha)`, `git merge --no-edit <base tip>`; on non-zero, `git diff --name-only --diff-filter=U`, `merge --abort`.
- [ ] **Step 4:** Tests PASS.
- [ ] **Step 5:** Commit `feat(ops): pr_repair graph and github.pr_base op`.

### Task 3: Real mergeability gate + `github.pr_publish` op

**Files:**
- Create: `src/git/ci_gate.rs`
- Create: `src/ops/pr_publish.rs`
- Modify: `src/ops/integrate.rs:68` (replace hardcoded `ci_info`)
- Modify: `src/ops/mod.rs`, `src/git/mod.rs`
- Test: `tests/e2e_ci_gate.rs` (fake `gh` via `ZZZOPS_GH_BIN` scripted JSON)

**Interfaces:**
- Produces:
  ```rust
  pub enum MergeReadiness { Ready, ChecksFailed(Vec<String>), Conflicting, HeadMoved { now: String }, TimedOut }
  pub fn wait_mergeable(repo_root: &Path, pr: u64, expected_head: &str, timeout: Duration, poll: Duration) -> Result<MergeReadiness>
  ```
  Polls `gh pr view <pr> --json mergeable,mergeStateStatus,headRefOid,statusCheckRollup`. `UNKNOWN` mergeable and pending checks keep polling. Failed check names (conclusion `FAILURE|TIMED_OUT|CANCELLED|ACTION_REQUIRED`) → `ChecksFailed`. Timeout from policy `settings.verification.ci_timeout_ms`, default `1_800_000`; poll `15_000`.
- Integrate and publish map: `Ready` → `ok`; `ChecksFailed`/`Conflicting` → findings `target: "implement"` (text includes check names); `HeadMoved` → `Refused(ErrorCode::Conflict, "pr head moved")`; `TimedOut` → `Refused(ErrorCode::NotReady, ...)`.
- `github.pr_publish` output `{pr: {number, head_branch, head_sha, url}, companion: bool, ci: {ready: true}}`:
  - same-repo PR: `push_cas(remote, [(refs/heads/<head_ref>, new_head, links.pr.head_sha)])` — CAS against the head zzzzops started from.
  - fork PR: push `refs/heads/zzzops/pr/fork-<N>`, open/update companion PR via `gh pr create --base <base_ref> --head zzzops/pr/fork-<N>` with body linking `#<N>`, and comment on `#<N>`.
  - no code change: skip push, still run `wait_mergeable` on the original PR.

- [ ] **Step 1: Failing tests:** `gate_ready_when_clean`, `gate_reports_failed_check_names`, `gate_detects_head_moved`, `gate_times_out_on_pending`, `publish_same_repo_refuses_when_head_moved` (remote branch advanced by a "human" commit → refusal, remote tip unchanged), `publish_fork_opens_companion_pr` (fake gh records `pr create --head zzzops/pr/fork-7`).
- [ ] **Step 2:** `cargo test --locked --test e2e_ci_gate` → FAIL.
- [ ] **Step 3:** Implement `ci_gate.rs`, `pr_publish.rs`; wire integrate.
- [ ] **Step 4:** Full `cargo test --locked` PASS (existing integrate tests updated to script a `MERGEABLE/CLEAN` fake gh response).
- [ ] **Step 5:** Commit `feat(ops): verify real GitHub mergeability; add github.pr_publish`.

### Task 4: Sandbox user + secret scrub for untrusted execution

**Files:**
- Modify: `src/exec.rs` (`run_bounded_shell`, `run_bounded_command`)
- Modify: `src/factory/agents.rs` (`execute_adapter`, `DEFAULT_NVIDIA_PARALLEL_MODEL`)
- Test: `tests/e2e_factory_supervisor.rs`

**Interfaces:**
- Produces: `pub const SCRUBBED_ENV: &[&str]` = `NVIDIA_API_KEY, GH_TOKEN, GITHUB_TOKEN, ZZZOPS_APP_TOKEN, ACTIONS_RUNTIME_TOKEN, ACTIONS_ID_TOKEN_REQUEST_TOKEN, ACTIONS_ID_TOKEN_REQUEST_URL, ACTIONS_CACHE_URL, ACTIONS_RESULTS_URL` plus any name with prefix `INPUT_`. Removed from every child of `run_bounded_*`.
- When env `ZZZOPS_SANDBOX_USER` is set, children are spawned as `sudo -n -u <user> env -i PATH=<PATH> HOME=/home/<user> LANG=C.UTF-8 <allowlisted ZZZOPS_*/NVIDIA_BASE_URL/NVIDIA_PARALLEL_* vars> <program> <args>`. (User separation is what stops PR code from reading the orchestrator's `/proc/<pid>/environ`.)
- Model selection: adapter env `NVIDIA_PARALLEL_MODEL` = ultra for card capability `architectural|reasoning`, else super (see Global Constraints).

- [ ] **Step 1: Failing tests:** `verification_command_does_not_see_secrets` (set `NVIDIA_API_KEY=sk-test` in parent; check command `env > out.txt`; assert file lacks `sk-test`, `GITHUB_TOKEN`, `INPUT_`), `sandbox_user_wraps_with_sudo` (set `ZZZOPS_SANDBOX_USER=sbx` and `PATH` with a fake `sudo` script that records argv; assert argv starts `-n -u sbx env -i`), `default_model_is_nemotron_super`.
- [ ] **Step 2:** Run → FAIL.
- [ ] **Step 3:** Implement in `exec.rs` (single place both checks and adapters already go through).
- [ ] **Step 4:** PASS.
- [ ] **Step 5:** Commit `feat(exec): scrub secrets and run untrusted work as sandbox user`.

### Task 5: `zzzzops ci-run`

**Files:**
- Create: `src/cli/ci.rs`, `src/ci/event.rs`, `src/ci/mod.rs`
- Modify: `src/cli/mod.rs` (`Command::CiRun(ci::CiRunArgs)`), `src/lib.rs`
- Test: `tests/e2e_ci_run.rs` with event JSON fixtures in `tests/fixtures/events/`

**Interfaces:**
- Consumes: Task 1 (`graph`), Task 2/3 ops, existing `bootstrap::run`, `lifecycle::run_new`, `factory::supervisor` (`FactoryOpts { stop_when_idle: true, max_workers: Some(2), adapter: Some("nvidia-parallel"), .. }`), `decisions::run_reopen`.
- Produces:
  ```rust
  pub struct CiRunArgs { #[arg(long, env="GITHUB_EVENT_NAME")] event_name: String,
                         #[arg(long, env="GITHUB_EVENT_PATH")] event_path: PathBuf,
                         #[arg(long, default_value_t = 3)] max_repair_rounds: u32,
                         #[arg(long, default_value = "zzzzops[bot]")] bot_login: String }
  pub enum CiEvent { IssueOpened{number,title,body,author}, PrUpdated{pr: PrLink, author}, Command{number, is_pr, text}, Ignore{reason: &'static str} }
  pub fn classify(event_name: &str, payload: &Value, bot_login: &str) -> CiEvent
  ```
  JSON result on stdout: `{outcome: "ready_for_merge"|"needs_human"|"ignored"|"failed"|"missing_secret", goal, pr_url, reason}`.

Behavior:
- `classify`: `issues` + `opened|reopened` → `IssueOpened`; `pull_request_target` + `opened|synchronize|reopened|ready_for_review` → `PrUpdated`; `issue_comment` whose body starts with `/zzzzops ` → `Command`; sender login == `bot_login` or sender type `Bot` → `Ignore{"bot_actor"}`; PR head ref starting `zzzops/` → `Ignore{"own_branch"}`; label `zzzzops:skip` → `Ignore{"skip_label"}`; everything else `Ignore{"unsupported_event"}`.
- `NVIDIA_API_KEY` unset (checked via env var `ZZZOPS_KEY_PRESENT=1` set by the Action, since the real key never reaches this process) → post/update one comment containing marker `<!-- zzzzops:setup -->`, outcome `missing_secret`, exit 0.
- Bootstrap: if `.zzzops/POLICY.json` is absent in the checkout, call `bootstrap::run` with `commit: false` (onboarding PR normally commits it).
- Goal creation is idempotent via `request_key`: issue → `gh-issue-<N>`, graph `default`, `links.issue = N`, spec = title + body truncated to `SPEC_LIMIT` with a trailing `[truncated by zzzzops]` line; PR → `gh-pr-<N>-<head_sha[..12]>`, graph `pr_repair`, `links.pr` per Task 2; an older open goal for the same PR is closed as superseded.
- Drive `factory run` until idle; on findings from `ci_gate` reopen `implement` up to `max_repair_rounds`, then outcome `needs_human` with a comment listing the remaining failures.
- Success: goal frontier == `{approve_merge}` → mark PR ready-for-review (`gh pr ready`), post/update one comment marked `<!-- zzzzops:status -->` with: summary, checks table, QualityLayer result (show `not_checked` scanners explicitly, never as clean), and "Ready — merge is yours." Outcome `ready_for_merge`.
- Push zzzzops git refs (`refs/zzzops/*`) to the remote before exit on every path, so the next run resumes.

- [ ] **Step 1: Failing tests:** `classify_issue_opened`, `classify_bot_sender_ignored`, `classify_own_branch_ignored`, `classify_fork_pr_sets_is_fork`, `missing_secret_comments_once_and_exits_zero` (run twice; fake gh shows one `comment create` then one `comment edit`), `issue_run_parks_at_approve_merge_never_merges` (script adapter that submits canned outputs; fake gh never receives `pr merge`), `pr_run_is_idempotent_per_head_sha`, `oversized_issue_body_is_truncated`.
- [ ] **Step 2:** `cargo test --locked --test e2e_ci_run` → FAIL.
- [ ] **Step 3:** Implement `src/ci/event.rs` (pure classify), `src/cli/ci.rs` (orchestration, ≤ 300 lines; split comment rendering into `src/ci/comment.rs` if larger).
- [ ] **Step 4:** PASS; `cargo clippy` clean.
- [ ] **Step 5:** Commit `feat(cli): ci-run drives a GitHub event to a mergeable PR`.

### Task 6: Composite Action, vendored agent, key proxy, user workflow template

**Files:**
- Create: `action/action.yml`
- Create: `action/agent/nvp-agent.ts` (vendored from the `nvidia-parallel` plugin `bin/nvp-agent.ts` + the `src/engine.ts` pieces it imports; `NVIDIA_BASE_URL` read from env, default `https://integrate.api.nvidia.com/v1`)
- Create: `action/agent/key-proxy.ts`, `action/agent/key-proxy.test.ts`, `action/agent/package.json`
- Create: `templates/github/zzzzops.yml` (copied verbatim by onboarding PR and setup page)
- Modify: `.github/workflows/release.yml` (add `x86_64-unknown-linux-musl` target so the binary runs on any runner image)
- Modify: `README.md` (Install section)

**Interfaces:**
- Consumes: `zzzzops ci-run` (Task 5), env contract of Task 4.
- Produces: `uses: imMamdouhaboammar/zzzzops/action@v0.3.0` with inputs `nvidia-api-key` (required), `github-token` (optional; if empty, OIDC exchange with `app-url`), `app-url` (default `https://zzzzops-app.fly.dev`), `max-workers` (default `2`), `version` (default: the action's own tag).
- `key-proxy.ts`: `Bun.serve` on `127.0.0.1:<random>`; holds the key from its own env (then deletes it from `process.env`); forwards only `POST /v1/chat/completions` to `https://integrate.api.nvidia.com/v1/chat/completions` adding `Authorization: Bearer`; any other path/method → 403; 429/5xx retried up to 5 times with exponential backoff + full jitter (base 1 s, cap 30 s); writes its port to `$RUNNER_TEMP/zzzzops-proxy.port`.

`action.yml` steps, in order: `oven-sh/setup-bun@v2` → download + sha256-verify release tarball → `sudo useradd -m zzzzops-sandbox` and `sudo chown -R zzzzops-sandbox` the worktree root (`.git/zzzops-worktrees`) → token step (input or OIDC `POST {app-url}/token`, `::add-mask::`) → start proxy in background → `zzzzops ci-run --json` with env `ZZZOPS_SANDBOX_USER=zzzzops-sandbox`, `NVIDIA_BASE_URL=http://127.0.0.1:<port>/v1`, `ZZZOPS_NVIDIA_PARALLEL_SCRIPT=${{ github.action_path }}/agent/nvp-agent.ts`, `ZZZOPS_KEY_PRESENT`, `GH_TOKEN=<token>` (orchestrator only; scrubbed from children by Task 4).

`templates/github/zzzzops.yml` (exact copy):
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
(`pull_request_target` runs this workflow from the base branch, so a fork cannot rewrite it; the fork's code is only executed later, as `zzzzops-sandbox`.)

- [ ] **Step 1: Failing Bun tests** (`bun test action/agent`): `forwards_chat_completions_with_auth_header` (upstream mocked by injecting base URL into the proxy factory), `rejects_other_paths_403`, `retries_429_then_succeeds`, `key_not_in_process_env_after_start`.
- [ ] **Step 2:** Run → FAIL. **Step 3:** Implement proxy; vendor agent. **Step 4:** PASS.
- [ ] **Step 5: Live dry run** on a throwaway public repo using input `github-token: ${{ secrets.GITHUB_TOKEN }}` (Part B not needed): open an Issue → expect a PR with status comment `Ready — merge is yours.`; open a fork PR with a failing test → expect companion PR with green checks. Record both run URLs in the PR description.
- [ ] **Step 6:** Commit `feat(action): composite action, key proxy, workflow template`.

> Known limit of Part A alone: pushes made with `GITHUB_TOKEN` do not trigger the repo's other workflows, so required CI never runs on bot commits and `wait_mergeable` times out on repos with required checks. Part B removes this.

---

## Part B — The GitHub App backend (gateway)

### Task 7: Gateway crate — webhook verification, OIDC token exchange

**Files:**
- Modify: `Cargo.toml` (add `[workspace] members = [".", "crates/zzzzops-app"]`)
- Create: `crates/zzzzops-app/Cargo.toml`, `src/main.rs`, `src/config.rs`, `src/webhook.rs`, `src/oidc.rs`, `src/github.rs`, `src/problem.rs`
- Test: `crates/zzzzops-app/tests/http.rs`

**Interfaces:**
- Config (env, all required except noted): `ZZZZOPS_APP_ID`, `ZZZZOPS_APP_PRIVATE_KEY` (PEM), `ZZZZOPS_WEBHOOK_SECRET`, `ZZZZOPS_OIDC_AUDIENCE` (default `zzzzops-app`), `PORT` (default `8080`). Missing → process exits non-zero with the variable name on stderr.
- Routes:
  - `GET /health` → `200 {"ok":true}`.
  - `POST /webhook` → verify `X-Hub-Signature-256` (HMAC-SHA256, `hmac::Mac::verify_slice`); bad/missing → `401` problem. Duplicate `X-GitHub-Delivery` (bounded in-memory set, 10 000 entries, 24 h TTL) → `200 {"duplicate":true}`. Dispatches `installation.created` and `installation_repositories.added` to Task 8; others → `204`.
  - `POST /token` with `Authorization: Bearer <GitHub Actions OIDC JWT>` → verify RS256 against `https://token.actions.githubusercontent.com/.well-known/jwks` (cached 1 h, refetch once on unknown `kid`), `iss == https://token.actions.githubusercontent.com`, `aud == ZZZZOPS_OIDC_AUDIENCE`, `exp`; take `repository` + `repository_id`; `GET /repos/{repository}/installation` with an App JWT (RS256, `iat = now-60`, `exp = now+540`); mint `POST /app/installations/{id}/access_tokens` with `repository_ids: [repository_id]`, `permissions: {contents: write, pull_requests: write, issues: write, checks: read}` (no `workflows` → the agent can never edit `.github/workflows`). Response `{token, expires_at}`. App not installed on that repo → `403` problem `type: .../not-installed`.
- `github.rs`: `trait GitHubApi { async fn installation_for_repo(&self, repo: &str) -> Result<u64>; async fn mint_token(&self, inst: u64, repo_id: u64) -> Result<Token>; ... }` with a reqwest impl and a test double (dependency injection, no module mocking).

- [ ] **Step 1: Failing tests** (axum `Router` + `tower::ServiceExt::oneshot`, RSA test keys generated in the test): `webhook_rejects_bad_signature_401`, `webhook_duplicate_delivery_is_noop`, `token_rejects_wrong_audience`, `token_rejects_expired`, `token_mints_scoped_to_repository_id` (double records `repo_id`, permissions lack `workflows`), `token_403_when_not_installed`, `problem_details_shape` (`type,title,status,detail`).
- [ ] **Step 2:** `cargo test -p zzzzops-app` → FAIL.
- [ ] **Step 3:** `cargo add` deps in the crate; implement.
- [ ] **Step 4:** PASS; root `cargo test --locked` still PASS (CLI binary gains no new deps).
- [ ] **Step 5:** Commit `feat(app): gateway with webhook verification and OIDC token exchange`.

### Task 8: Onboarding PR + setup page

**Files:**
- Create: `crates/zzzzops-app/src/onboarding.rs`, `crates/zzzzops-app/src/setup.rs`
- Test: `crates/zzzzops-app/tests/onboarding.rs`

**Interfaces:**
- Consumes: `GitHubApi` (add `default_branch`, `file_exists`, `create_branch`, `put_file`, `open_pr`), `templates/github/zzzzops.yml` and `templates/default/**` via `include_str!`/`include_dir`-free `include_str!` list.
- `onboard(repo) -> Result<OnboardOutcome { Opened(url) | AlreadyConfigured | AlreadyPending }>`: skip if `.github/workflows/zzzzops.yml` exists on default branch or branch `zzzzops/onboarding` exists; else create the branch, commit the workflow file + `.zzzops/` defaults, open PR "Set up zzzzops" whose body says: merge this PR, then add repository secret `NVIDIA_API_KEY` (link `https://github.com/<repo>/settings/secrets/actions/new`). Installation token for onboarding includes `workflows: write` (onboarding only, never handed to `/token`).
- `GET /setup?installation_id=…` (GitHub "Setup URL") → static HTML: the same two steps, the YAML in a `<pre>`, link to the onboarding PR(s). No forms, no secrets collected.

- [ ] **Step 1: Failing tests:** `onboarding_opens_pr_with_workflow_and_policy`, `onboarding_skips_when_workflow_present`, `onboarding_skips_when_branch_pending`, `setup_page_contains_workflow_yaml`.
- [ ] **Step 2–4:** FAIL → implement → PASS.
- [ ] **Step 5:** Commit `feat(app): onboarding PR and setup page`.

### Task 9: Deploy gateway, register the App, switch Action default to OIDC

**Files:**
- Create: `crates/zzzzops-app/Dockerfile` (multi-stage, `rust:slim` → `gcr.io/distroless/cc`), `fly.toml`
- Create: `docs/github-app.md` (App manifest values below; operator runbook)
- Modify: `README.md`

- [ ] **Step 1:** Ask the user which account email owns Fly.io and the GitHub App, record with `agent-kernel env set-account fly <email>` / `github-app <email>`.
- [ ] **Step 2:** Register the GitHub App: permissions Contents R/W, Pull requests R/W, Issues R/W, Checks R, Workflows R/W, Metadata R; events Installation, Installation repositories; Webhook URL `https://<host>/webhook`; Setup URL `https://<host>/setup`; public. Store private key + webhook secret only as `fly secrets set` (never in repo or logs).
- [ ] **Step 3:** `fly deploy`; verify `curl -sf https://<host>/health` returns `{"ok":true}` and that the deployed image digest matches the pushed commit.
- [ ] **Step 4: End-to-end acceptance** on a fresh public repo: install App → onboarding PR appears → merge it, add `NVIDIA_API_KEY` → open an Issue from a second account → PR authored by `zzzzops[bot]`, repo CI runs on it, status comment says ready, PR is not merged. Push to that PR as a human → zzzzops re-runs once, does not loop.
- [ ] **Step 5:** Tag `v0.3.0`, confirm release assets exist via the GitHub API, then list the App on GitHub Marketplace (free plan).
- [ ] **Step 6:** Commit and push via `no-mistakes`.
