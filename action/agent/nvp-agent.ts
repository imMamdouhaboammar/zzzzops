#!/usr/bin/env bun
import {
  existsSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { homedir } from "node:os";
import { dirname, join, relative, resolve } from "node:path";

const DEFAULT_NVIDIA_BASE_URL = "https://integrate.api.nvidia.com/v1";
const NVIDIA_BASE_URL = (
  process.env.NVIDIA_BASE_URL?.trim() || DEFAULT_NVIDIA_BASE_URL
).replace(/\/+$/, "");

const DEFAULT_MODEL =
  process.env.NVIDIA_PARALLEL_MODEL?.trim() ||
  "nvidia/nemotron-3.5-super-vl-120b-a12b";
const FALLBACK_MODEL =
  process.env.NVIDIA_PARALLEL_FALLBACK_MODEL?.trim() ||
  "nvidia/nemotron-3.5-lightning-30b-a3b";
const MAX_TOKENS = Math.max(
  8192,
  Number.parseInt(process.env.NVIDIA_PARALLEL_MAX_TOKENS || "8192", 10) || 8192,
);
const MAX_TURNS = Math.max(
  1,
  Number.parseInt(process.env.NVIDIA_PARALLEL_MAX_TURNS || "15", 10) || 15,
);

const WORKTREE = resolve(process.env.ZZZOPS_WORKTREE || process.cwd());
const CARD_FILE = process.env.ZZZOPS_CARD_FILE;
const OUT_FILE = process.env.ZZZOPS_OUT_FILE;
const ARTIFACT_FILE = process.env.ZZZOPS_ARTIFACT_FILE;

function loadApiKey(): string {
  const fromEnv = process.env.NVIDIA_API_KEY || process.env.NVAPI_KEY;
  if (fromEnv?.trim()) return fromEnv.trim();

  const envFile = join(homedir(), ".config", "nvidia-parallel", "env");
  try {
    const raw = readFileSync(envFile, "utf8");
    for (const line of raw.split("\n")) {
      const trimmed = line.trim();
      if (!trimmed || trimmed.startsWith("#")) continue;
      const eq = trimmed.indexOf("=");
      if (eq === -1) continue;
      const k = trimmed.slice(0, eq).trim();
      const v = trimmed.slice(eq + 1).trim().replace(/^['"]|['"]$/g, "");
      if ((k === "NVIDIA_API_KEY" || k === "NVAPI_KEY") && v) {
        return v;
      }
    }
  } catch (err) {
    const code = (err as NodeJS.ErrnoException).code;
    if (code && code !== "ENOENT" && code !== "EACCES") {
      throw new Error(`Failed reading ${envFile}: ${String(err)}`);
    }
  }

  // When running behind the localhost key-proxy, NVIDIA_BASE_URL is explicitly set
  // and the proxy injects Authorization: Bearer <key>.
  if (process.env.NVIDIA_BASE_URL?.trim()) {
    return "";
  }

  throw new Error(
    `Missing NVIDIA_API_KEY. Set NVIDIA_API_KEY env var, configure NVIDIA_BASE_URL proxy, or add NVIDIA_API_KEY=... to ${envFile}`,
  );
}

function resolveInsideWorktree(relPath: string): string {
  const target = resolve(WORKTREE, relPath || ".");
  const rel = relative(WORKTREE, target);
  if (rel.startsWith("..") || rel.includes("/../") || target === "/") {
    throw new Error(`Path escapes worktree: ${relPath}`);
  }
  return target;
}

const TOOLS = [
  {
    type: "function",
    function: {
      name: "list_files",
      description: "List files and directories inside the worktree.",
      parameters: {
        type: "object",
        properties: {
          path: {
            type: "string",
            description: "Relative directory path (default '.')",
          },
        },
      },
    },
  },
  {
    type: "function",
    function: {
      name: "read_file",
      description: "Read UTF-8 text content of a file inside the worktree.",
      parameters: {
        type: "object",
        properties: {
          path: { type: "string", description: "Relative file path" },
        },
        required: ["path"],
      },
    },
  },
  {
    type: "function",
    function: {
      name: "write_file",
      description:
        "Create or overwrite a file inside the worktree (creates parent directories automatically).",
      parameters: {
        type: "object",
        properties: {
          path: { type: "string", description: "Relative file path" },
          content: { type: "string", description: "Full file contents" },
        },
        required: ["path", "content"],
      },
    },
  },
  {
    type: "function",
    function: {
      name: "run_command",
      description:
        "Run a shell command inside the worktree (for tests, builds, linters, git status/diff).",
      parameters: {
        type: "object",
        properties: {
          command: { type: "string", description: "Shell command to run" },
        },
        required: ["command"],
      },
    },
  },
  {
    type: "function",
    function: {
      name: "finish",
      description:
        "Complete the task after all edits and verification commands have succeeded.",
      parameters: {
        type: "object",
        properties: {
          summary: {
            type: "string",
            description: "Concise summary of changes and verification results",
          },
          files_changed: {
            type: "array",
            items: { type: "string" },
            description: "List of modified or created files",
          },
        },
        required: ["summary"],
      },
    },
  },
];

async function executeTool(
  name: string,
  args: Record<string, unknown>,
): Promise<{ output: string; finished?: Record<string, unknown> }> {
  try {
    if (name === "list_files") {
      const target = resolveInsideWorktree(String(args.path || "."));
      const entries = readdirSync(target, { withFileTypes: true })
        .filter((e) => e.name !== ".git" && e.name !== "node_modules" && e.name !== "target")
        .slice(0, 200)
        .map((e) => (e.isDirectory() ? `${e.name}/` : e.name));
      return { output: JSON.stringify(entries) };
    }

    if (name === "read_file") {
      const target = resolveInsideWorktree(String(args.path || ""));
      if (!existsSync(target) || !statSync(target).isFile()) {
        return { output: `Error: file not found: ${args.path}` };
      }
      const text = readFileSync(target, "utf8");
      return {
        output:
          text.length > 32_768
            ? `${text.slice(0, 32_768)}\n...[truncated]`
            : text,
      };
    }

    if (name === "write_file") {
      const target = resolveInsideWorktree(String(args.path || ""));
      mkdirSync(dirname(target), { recursive: true });
      writeFileSync(target, String(args.content ?? ""), "utf8");
      return { output: `Wrote ${args.path}` };
    }

    if (name === "run_command") {
      const cmd = String(args.command || "").trim();
      if (!cmd) return { output: "Error: empty command" };
      const proc = Bun.spawn(["sh", "-lc", cmd], {
        cwd: WORKTREE,
        stdout: "pipe",
        stderr: "pipe",
      });
      const timer = setTimeout(() => proc.kill(), 30_000);
      const [stdout, stderr, exitCode] = await Promise.all([
        new Response(proc.stdout).text(),
        new Response(proc.stderr).text(),
        proc.exited,
      ]);
      clearTimeout(timer);
      const combined = `exit_code=${exitCode}\nstdout:\n${stdout.slice(0, 12_000)}\nstderr:\n${stderr.slice(0, 4_000)}`;
      return { output: combined };
    }

    if (name === "finish") {
      return {
        output: "Task marked finished.",
        finished: {
          summary: String(args.summary || "Completed"),
          files_changed: Array.isArray(args.files_changed)
            ? args.files_changed
            : [],
          model: DEFAULT_MODEL,
        },
      };
    }

    return { output: `Error: unknown tool ${name}` };
  } catch (err) {
    return {
      output: `Error: ${err instanceof Error ? err.message : String(err)}`,
    };
  }
}

async function callModel(
  apiKey: string,
  messages: Array<Record<string, unknown>>,
): Promise<any> {
  const candidates = [DEFAULT_MODEL, FALLBACK_MODEL].filter(
    (m, i, arr) => Boolean(m) && arr.indexOf(m) === i,
  );
  const headers: Record<string, string> = {
    "Content-Type": "application/json",
  };
  if (apiKey) {
    headers.Authorization = `Bearer ${apiKey}`;
  }

  let lastErr: unknown;
  for (const model of candidates) {
    for (let attempt = 0; attempt < 3; attempt++) {
      try {
        const res = await fetch(`${NVIDIA_BASE_URL}/chat/completions`, {
          method: "POST",
          headers,
          signal: AbortSignal.timeout(60_000),
          body: JSON.stringify({
            model,
            messages,
            tools: TOOLS,
            tool_choice: "auto",
            max_tokens: MAX_TOKENS,
            temperature: 0.2,
          }),
        });
        if (res.ok) return res.json();
        if (res.status === 429 || res.status === 503) {
          lastErr = new Error(`${model} HTTP ${res.status}: ${await res.text()}`);
          await Bun.sleep(Math.floor((1000 * 2 ** attempt) * (0.5 + Math.random())));
          continue;
        }
        lastErr = new Error(`${model} API error ${res.status}: ${await res.text()}`);
        break;
      } catch (err) {
        lastErr = err;
        await Bun.sleep(Math.floor((1000 * 2 ** attempt) * (0.5 + Math.random())));
      }
    }
  }
  throw lastErr ?? new Error("NVIDIA API retries exhausted");
}

async function readCardRaw(): Promise<string> {
  if (CARD_FILE) {
    try {
      return readFileSync(CARD_FILE, "utf8");
    } catch {
      // Under cross-user sandboxing (ZZZOPS_SANDBOX_USER), the staging tempdir may
      // not be readable; fall back to stdin which carries the serialized card.
    }
  }
  return await new Response(Bun.stdin.stream()).text();
}

function tryWriteFile(path: string | undefined, content: string): void {
  if (!path) return;
  try {
    writeFileSync(path, content, "utf8");
  } catch {
    // Under cross-user sandboxing, stdout JSON carries the final payload.
  }
}

async function main() {
  const apiKey = loadApiKey();
  const cardRaw = await readCardRaw();
  const card = JSON.parse(cardRaw || "{}");
  const prompt =
    typeof card.prompt === "string" && card.prompt.trim()
      ? card.prompt
      : JSON.stringify(card, null, 2);

  const messages: Array<Record<string, unknown>> = [
    {
      role: "system",
      content:
        "You are an autonomous zzzzops coding worker operating inside an isolated Git worktree. Use list_files, read_file, write_file, and run_command to implement and verify the task end-to-end. When done, call finish with a concise summary.",
    },
    { role: "user", content: prompt },
  ];

  const startedAt = Date.now();
  let finalResult: Record<string, unknown> | null = null;
  let totalPromptTokens = 0;
  let totalCompletionTokens = 0;
  let toolCallsCount = 0;

  for (let turn = 0; turn < MAX_TURNS; turn++) {
    const data = await callModel(apiKey, messages);
    if (data?.usage) {
      totalPromptTokens += Number(data.usage.prompt_tokens || 0);
      totalCompletionTokens += Number(data.usage.completion_tokens || 0);
    }
    const msg = data?.choices?.[0]?.message;
    if (!msg) throw new Error("Empty model response");
    messages.push(msg);

    const toolCalls = Array.isArray(msg.tool_calls) ? msg.tool_calls : [];
    if (toolCalls.length === 0) {
      finalResult = {
        summary: String(msg.content || "Completed"),
        model: DEFAULT_MODEL,
        turns: turn + 1,
      };
      break;
    }

    for (const tc of toolCalls) {
      toolCallsCount += 1;
      const fnName = tc?.function?.name || "";
      let parsedArgs: Record<string, unknown> = {};
      try {
        parsedArgs = JSON.parse(tc?.function?.arguments || "{}");
      } catch {
        parsedArgs = {};
      }
      const { output, finished } = await executeTool(fnName, parsedArgs);
      messages.push({
        role: "tool",
        tool_call_id: tc.id,
        content: output,
      });
      if (finished) {
        finalResult = { ...finished, turns: turn + 1 };
      }
    }

    if (finalResult) break;
  }

  if (!finalResult) {
    finalResult = {
      summary: `Reached max turns (${MAX_TURNS})`,
      model: DEFAULT_MODEL,
      turns: MAX_TURNS,
    };
  }

  const totalMs = Math.max(1, Date.now() - startedAt);
  const tokensPerSec =
    totalCompletionTokens > 0
      ? Number(((totalCompletionTokens / totalMs) * 1000).toFixed(2))
      : 0;
  finalResult = {
    ...finalResult,
    metrics: {
      model: DEFAULT_MODEL,
      total_ms: totalMs,
      prompt_tokens: totalPromptTokens,
      completion_tokens: totalCompletionTokens,
      tokens_per_sec: tokensPerSec,
      tool_calls: toolCallsCount,
    },
  };

  const serialized = JSON.stringify(finalResult, null, 2);
  tryWriteFile(OUT_FILE, serialized);
  tryWriteFile(ARTIFACT_FILE, String(finalResult.summary || serialized));
  console.log(serialized);
}

main().catch((err) => {
  console.error(err instanceof Error ? err.message : String(err));
  process.exit(1);
});
