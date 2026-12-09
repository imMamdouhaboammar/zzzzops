import { afterEach, describe, expect, test } from "bun:test";
import { existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { buildUserPrompt, normalizeOutput, sanitizeCanonicalJson } from "./nvp-agent.ts";

const activeServers: Array<{ stop: (closeActive?: boolean) => void }> = [];
const tempDirs: string[] = [];

afterEach(() => {
  for (const srv of activeServers.splice(0)) {
    srv.stop(true);
  }
  for (const dir of tempDirs.splice(0)) {
    rmSync(dir, { recursive: true, force: true });
  }
});

describe("nvp-agent", () => {
  test("design_card_includes_full_context_and_writes_artifact_file", async () => {
    let seenUserMessage = "";
    const upstream = Bun.serve({
      hostname: "127.0.0.1",
      port: 0,
      async fetch(req) {
        const body = (await req.json()) as {
          messages: Array<{ role: string; content: string }>;
        };
        seenUserMessage = body.messages.find((m) => m.role === "user")?.content ?? "";
        return Response.json({
          choices: [
            {
              message: {
                role: "assistant",
                content: null,
                tool_calls: [
                  {
                    id: "call_design_1",
                    type: "function",
                    function: {
                      name: "finish",
                      arguments: JSON.stringify({
                        summary: "Authored design doc",
                        doc: "# Architecture\n\nDetailed design specification.",
                      }),
                    },
                  },
                ],
              },
            },
          ],
          usage: { prompt_tokens: 42, completion_tokens: 18 },
        });
      },
    });
    activeServers.push(upstream);

    const worktree = mkdtempSync(join(tmpdir(), "zzzzops-nvp-design-"));
    tempDirs.push(worktree);
    const outFile = join(worktree, "out.json");
    const artifactFile = join(worktree, "artifact.md");

    const card = {
      goal: 7,
      node: "design",
      capability: "reasoning",
      prompt: "Write the design doc.",
      inputs: { spec: "Build a zero-downtime rate limiter" },
      corrections: [],
      notes: ["Keep latency under 5ms"],
      instructions: { workflow: "Follow SPEC" },
      lenses: { security: "Check bypasses" },
      output_schema: { summary: "text", doc: "artifact" },
      artifact_path: artifactFile,
    };

    const proc = Bun.spawn(["bun", "run", join(import.meta.dir, "nvp-agent.ts")], {
      cwd: worktree,
      env: {
        PATH: process.env.PATH || "/usr/local/bin:/usr/bin:/bin",
        HOME: worktree,
        NVIDIA_API_KEY: "nvapi-test-key",
        NVIDIA_BASE_URL: `http://127.0.0.1:${upstream.port}/v1`,
        ZZZOPS_WORKTREE: worktree,
        ZZZOPS_OUT_FILE: outFile,
        ZZZOPS_ARTIFACT_FILE: artifactFile,
      },
      stdin: new Response(JSON.stringify(card)).body!,
      stdout: "pipe",
      stderr: "pipe",
    });

    const [stdout, stderr, exitCode] = await Promise.all([
      new Response(proc.stdout).text(),
      new Response(proc.stderr).text(),
      proc.exited,
    ]);

    expect(exitCode).toBe(0);
    expect(stderr).toBe("");

    // Verify full card context was sent to the LLM
    expect(seenUserMessage).toContain("Build a zero-downtime rate limiter");
    expect(seenUserMessage).toContain('"node": "design"');
    expect(seenUserMessage).toContain('"capability": "reasoning"');
    expect(seenUserMessage).toContain('"goal": 7');
    expect(seenUserMessage).toContain("Keep latency under 5ms");
    expect(seenUserMessage).toContain("Follow SPEC");
    expect(seenUserMessage).toContain("Check bypasses");
    expect(seenUserMessage).toContain('"doc": "artifact"');
    expect(seenUserMessage).toContain(artifactFile);

    // Verify ARTIFACT_FILE and OUT_FILE
    expect(existsSync(artifactFile)).toBe(true);
    expect(readFileSync(artifactFile, "utf8")).toBe(
      "# Architecture\n\nDetailed design specification.",
    );
    expect(existsSync(outFile)).toBe(true);
    const outJson = JSON.parse(readFileSync(outFile, "utf8"));
    const stdoutJson = JSON.parse(stdout);
    expect(outJson.summary).toBe("Authored design doc");
    expect(outJson.doc).toBe("# Architecture\n\nDetailed design specification.");
    expect(stdoutJson.summary).toBe("Authored design doc");
  });

  test("implement_card_with_corrections_emits_responses", async () => {
    let seenUserMessage = "";
    const upstream = Bun.serve({
      hostname: "127.0.0.1",
      port: 0,
      async fetch(req) {
        const body = (await req.json()) as {
          messages: Array<{ role: string; content: string }>;
        };
        seenUserMessage = body.messages.find((m) => m.role === "user")?.content ?? "";
        return Response.json({
          choices: [
            {
              message: {
                role: "assistant",
                content: null,
                tool_calls: [
                  {
                    id: "call_impl_1",
                    type: "function",
                    function: {
                      name: "finish",
                      arguments: JSON.stringify({
                        summary: "Addressed review corrections",
                        files_changed: ["src/lib.rs"],
                        responses: {
                          "review_impl:1:1": "fixed: added bounds check",
                          "review_impl:1:2": "disputed: intentional invariant",
                        },
                      }),
                    },
                  },
                ],
              },
            },
          ],
          usage: { prompt_tokens: 30, completion_tokens: 20 },
        });
      },
    });
    activeServers.push(upstream);

    const worktree = mkdtempSync(join(tmpdir(), "zzzzops-nvp-impl-"));
    tempDirs.push(worktree);
    const outFile = join(worktree, "out.json");

    const card = {
      goal: 12,
      node: "implement",
      capability: "coding",
      prompt: "Fix the review findings.",
      inputs: { code: { commit: "abc123" } },
      corrections: [
        { id: "review_impl:1:1", message: "Missing bounds check" },
        { id: "review_impl:1:2", message: "Check invariant" },
        { id: "review_impl:1:3", message: "Update error message" },
      ],
      output_schema: {
        code: "checkpoint",
        summary: "text",
        responses: "object (fixed:/disputed: per correction id)",
      },
    };

    const proc = Bun.spawn(["bun", "run", join(import.meta.dir, "nvp-agent.ts")], {
      cwd: worktree,
      env: {
        PATH: process.env.PATH || "/usr/local/bin:/usr/bin:/bin",
        HOME: worktree,
        NVIDIA_API_KEY: "nvapi-test-key",
        NVIDIA_BASE_URL: `http://127.0.0.1:${upstream.port}/v1`,
        ZZZOPS_WORKTREE: worktree,
        ZZZOPS_OUT_FILE: outFile,
      },
      stdin: new Response(JSON.stringify(card)).body!,
      stdout: "pipe",
      stderr: "pipe",
    });

    const [stdout, stderr, exitCode] = await Promise.all([
      new Response(proc.stdout).text(),
      new Response(proc.stderr).text(),
      proc.exited,
    ]);

    expect(exitCode).toBe(0);
    expect(stderr).toBe("");
    expect(seenUserMessage).toContain("review_impl:1:1");
    expect(seenUserMessage).toContain("Missing bounds check");

    const parsed = JSON.parse(stdout);
    expect(parsed.responses).toEqual({
      "review_impl:1:1": "fixed: added bounds check",
      "review_impl:1:2": "disputed: intentional invariant",
      "review_impl:1:3": "fixed: addressed in this pass",
    });
  });

  test("normalizeOutput_covers_review_filter_and_test_design_schemas", () => {
    const reviewOut = normalizeOutput(
      { summary: "Looks good" },
      {
        node: "review_design",
        output_schema: { scaffold_needed: "bool" },
      },
    );
    expect(reviewOut.output.decision).toBe("approved");
    expect(reviewOut.output.findings).toEqual([]);
    expect(reviewOut.output.scaffold_needed).toBe(false);

    const filterOut = normalizeOutput(
      {
        summary: "Filtered",
        verdicts: { "r:1:1": { verdict: "keep", reason: "valid" } },
      },
      {
        node: "filter_impl",
        output_schema: { summary: "text", verdicts: "object" },
      },
    );
    expect(filterOut.output.verdicts).toEqual({
      "r:1:1": { verdict: "keep", reason: "valid" },
    });

    const testDesignOut = normalizeOutput(
      { summary: "Tests ready", commands: ["cargo test"] },
      {
        node: "test_design",
        output_schema: { tests: "checkpoint", commands: "strings", cost: "object" },
      },
      { prompt_tokens: 10, completion_tokens: 5, total_ms: 100 },
    );
    expect(testDesignOut.output.commands).toEqual(["cargo test"]);
    expect(testDesignOut.output.cost).toEqual({
      prompt_tokens: 10,
      completion_tokens: 5,
      total_ms: 100,
    });

    const promptText = buildUserPrompt(
      { goal: 1, node: "design", prompt: "Do it", artifact_path: "/tmp/a.md" },
      "/tmp/fallback.md",
    );
    expect(promptText).toContain("/tmp/a.md");
  });

  test("sanitizeCanonicalJson_eliminates_floats_recursively", () => {
    const cleaned = sanitizeCanonicalJson({
      summary: "ok",
      metrics: { tokens_per_sec: 84.37, total_ms: 1200.4, bad: Number.NaN },
      nested: [1.6, { usd: 0.02 }],
    });
    expect(cleaned).toEqual({
      summary: "ok",
      metrics: { tokens_per_sec: 84, total_ms: 1200, bad: 0 },
      nested: [2, { usd: 0 }],
    });
    expect(JSON.stringify(cleaned)).not.toMatch(/\d+\.\d+/);
  });

  test("normalizeOutput_strips_synthetic_finding_ids_and_preserves_prior_finding_updates", () => {
    const out = normalizeOutput(
      {
        summary: "Found one new issue and resolved prior one",
        decision: "changes_requested",
        findings: [
          { id: "adv-1", target: "design", severity: "major", text: "Missing edge case" },
          { id: "adversary_design:1:1" },
        ],
      },
      {
        node: "adversary_design",
        prior_findings: [{ id: "adversary_design:1:1", status: "open" }],
        output_schema: { summary: "text", decision: "text", findings: "array" },
      },
    );
    expect(out.output.findings).toEqual([
      { target: "design", severity: "major", text: "Missing edge case" },
      { id: "adversary_design:1:1", status: "open" },
    ]);
  });
});
