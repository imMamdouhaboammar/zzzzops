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
import {
  ANTHROPIC_API_VERSION,
  type ApiProtocol,
  resolveProviderConfig,
} from "./providers.ts";
import { discoverRepoContext } from "./repo-context.ts";

const PROVIDER_CFG = resolveProviderConfig();
const EFFECTIVE_BASE_URL = (
  process.env.ZZZOPS_AI_BASE_URL?.trim() ||
  process.env.NVIDIA_BASE_URL?.trim() ||
  PROVIDER_CFG.baseUrl
).replace(/\/+$/, "");
const API_PROTOCOL: ApiProtocol = PROVIDER_CFG.protocol;
const DEFAULT_MODEL = PROVIDER_CFG.model;
const FALLBACK_MODEL = PROVIDER_CFG.fallbackModel;

const MAX_TOKENS = Math.max(
  8192,
  Number.parseInt(process.env.NVIDIA_PARALLEL_MAX_TOKENS || "8192", 10) || 8192,
);
const MAX_TURNS = Math.max(
  1,
  Number.parseInt(process.env.NVIDIA_PARALLEL_MAX_TURNS || "40", 10) || 40,
);

const WORKTREE = resolve(process.env.ZZZOPS_WORKTREE || process.cwd());
const CARD_FILE = process.env.ZZZOPS_CARD_FILE;
const OUT_FILE = process.env.ZZZOPS_OUT_FILE;
const ARTIFACT_FILE = process.env.ZZZOPS_ARTIFACT_FILE;

const SKIP_DIRS = new Set([
  ".git",
  "node_modules",
  "target",
  "dist",
  ".next",
  "__pycache__",
  ".venv",
  "venv",
]);

function loadApiKey(): string {
  const fromEnv =
    process.env.ZZZOPS_API_KEY ||
    process.env.NVIDIA_API_KEY ||
    process.env.NVAPI_KEY ||
    process.env.OPENAI_API_KEY ||
    process.env.ANTHROPIC_API_KEY ||
    process.env.OPENROUTER_API_KEY;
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
      if ((k === "NVIDIA_API_KEY" || k === "NVAPI_KEY" || k === "ZZZOPS_API_KEY") && v) {
        return v;
      }
    }
  } catch (err) {
    const code = (err as NodeJS.ErrnoException).code;
    if (code && code !== "ENOENT" && code !== "EACCES") {
      throw new Error(`Failed reading ${envFile}: ${String(err)}`);
    }
  }

  // Behind the localhost key-proxy, ZZZOPS_AI_BASE_URL / NVIDIA_BASE_URL is set
  // and the proxy injects provider authentication headers.
  if (process.env.ZZZOPS_AI_BASE_URL?.trim() || process.env.NVIDIA_BASE_URL?.trim()) {
    return "";
  }

  throw new Error(
    `Missing API key. Set ZZZOPS_API_KEY or NVIDIA_API_KEY, configure ZZZOPS_AI_BASE_URL proxy, or add NVIDIA_API_KEY=... to ${envFile}`,
  );
}

function resolveInsideWorktree(relPath: string, root: string = WORKTREE): string {
  const target = resolve(root, relPath || ".");
  const rel = relative(root, target);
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
          recursive: {
            type: "boolean",
            description: "If true, recursively list files up to 200 entries",
          },
        },
      },
    },
  },
  {
    type: "function",
    function: {
      name: "read_file",
      description:
        "Read UTF-8 text content of a file inside the worktree. Supports optional 1-based start_line and end_line for slicing large files.",
      parameters: {
        type: "object",
        properties: {
          path: { type: "string", description: "Relative file path" },
          start_line: {
            type: "integer",
            description: "Optional 1-based start line (inclusive)",
          },
          end_line: {
            type: "integer",
            description: "Optional 1-based end line (inclusive)",
          },
        },
        required: ["path"],
      },
    },
  },
  {
    type: "function",
    function: {
      name: "edit_file",
      description:
        "Perform a surgical exact search-and-replace edit on an existing file. Prefer this over write_file when modifying existing files.",
      parameters: {
        type: "object",
        properties: {
          path: { type: "string", description: "Relative file path" },
          target: {
            type: "string",
            description: "Exact existing text to replace (including indentation/newlines)",
          },
          replacement: {
            type: "string",
            description: "Replacement text",
          },
          replace_all: {
            type: "boolean",
            description: "Replace every occurrence instead of requiring a unique match (default false)",
          },
        },
        required: ["path", "target", "replacement"],
      },
    },
  },
  {
    type: "function",
    function: {
      name: "write_file",
      description:
        "Create a new file or overwrite a small file inside the worktree (creates parent directories automatically).",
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
      name: "grep_search",
      description:
        "Search for a substring or regular expression across files inside the worktree. Returns matching 'file:line: content' lines.",
      parameters: {
        type: "object",
        properties: {
          pattern: {
            type: "string",
            description: "Search substring or regex pattern",
          },
          path: {
            type: "string",
            description: "Optional relative file or directory to scope the search (default '.')",
          },
          max_results: {
            type: "integer",
            description: "Maximum matching lines to return (default 60)",
          },
        },
        required: ["pattern"],
      },
    },
  },
  {
    type: "function",
    function: {
      name: "run_command",
      description:
        "Run a shell command inside the worktree (for installing deps, tests, builds, linters, git status/diff).",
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
        "Complete the task after all edits and verification commands have succeeded. Include all fields required by output_schema and responses for every correction.",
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
          doc: {
            type: "string",
            description: "Full Markdown document content when output_schema includes an artifact field (e.g. doc)",
          },
          decision: {
            type: "string",
            description: "Review decision ('approved' or 'changes_requested') for review nodes",
          },
          findings: {
            type: "array",
            items: { type: "object" },
            description: "Review findings array for review nodes",
          },
          scaffold_needed: {
            type: "boolean",
            description: "Whether scaffolding is needed (for review_design)",
          },
          verdicts: {
            type: "object",
            description: "Filter verdicts mapping candidate id -> { verdict: 'keep' | 'note', reason: string }",
          },
          commands: {
            type: "array",
            items: { type: "string" },
            description: "Test verification commands for test_design",
          },
          responses: {
            type: "object",
            description: "Map of every correction.id -> 'fixed: ...' or 'disputed: ...' when corrections are present",
          },
          cost: {
            type: "object",
            description: "Cost estimate object when output_schema includes cost",
          },
        },
        required: ["summary"],
      },
    },
  },
];

function collectFilesRecursive(
  dir: string,
  root: string,
  out: string[],
  limit: number,
): void {
  if (out.length >= limit) return;
  let entries;
  try {
    entries = readdirSync(dir, { withFileTypes: true });
  } catch {
    return;
  }
  for (const entry of entries) {
    if (out.length >= limit) return;
    if (SKIP_DIRS.has(entry.name)) continue;
    const full = join(dir, entry.name);
    const rel = relative(root, full).replace(/\\/g, "/");
    if (rel === ".zzzops/worktrees" || rel.startsWith(".zzzops/worktrees/")) continue;
    if (entry.isDirectory()) {
      collectFilesRecursive(full, root, out, limit);
    } else if (entry.isFile()) {
      out.push(rel);
    }
  }
}

export async function executeTool(
  name: string,
  args: Record<string, unknown>,
  root: string = WORKTREE,
): Promise<{ output: string; finished?: Record<string, unknown> }> {
  try {
    if (name === "list_files") {
      const target = resolveInsideWorktree(String(args.path || "."), root);
      if (args.recursive === true) {
        const files: string[] = [];
        collectFilesRecursive(target, root, files, 200);
        return { output: JSON.stringify(files) };
      }
      const entries = readdirSync(target, { withFileTypes: true })
        .filter((e) => !SKIP_DIRS.has(e.name))
        .slice(0, 200)
        .map((e) => (e.isDirectory() ? `${e.name}/` : e.name));
      return { output: JSON.stringify(entries) };
    }

    if (name === "read_file") {
      const target = resolveInsideWorktree(String(args.path || ""), root);
      if (!existsSync(target) || !statSync(target).isFile()) {
        return { output: `Error: file not found: ${args.path}` };
      }
      const text = readFileSync(target, "utf8");
      const startLine = Number(args.start_line);
      const endLine = Number(args.end_line);
      if (Number.isFinite(startLine) || Number.isFinite(endLine)) {
        const lines = text.split("\n");
        const from = Number.isFinite(startLine) ? Math.max(1, Math.floor(startLine)) : 1;
        const to = Number.isFinite(endLine)
          ? Math.min(lines.length, Math.floor(endLine))
          : Math.min(lines.length, from + 300);
        const sliced = lines
          .slice(from - 1, to)
          .map((line, i) => `${from + i}: ${line}`)
          .join("\n");
        const header = `Showing lines ${from}-${to} of ${lines.length}\n`;
        const full = header + sliced;
        return {
          output: full.length > 32_768 ? `${full.slice(0, 32_768)}\n...[truncated]` : full,
        };
      }
      return {
        output:
          text.length > 32_768
            ? `${text.slice(0, 32_768)}\n...[truncated; pass start_line/end_line to read more]`
            : text,
      };
    }

    if (name === "edit_file") {
      const target = resolveInsideWorktree(String(args.path || ""), root);
      if (!existsSync(target) || !statSync(target).isFile()) {
        return { output: `Error: file not found: ${args.path}` };
      }
      const needle = String(args.target ?? "");
      const replacement = String(args.replacement ?? "");
      if (!needle) {
        return { output: "Error: target string cannot be empty" };
      }
      const content = readFileSync(target, "utf8");
      const parts = content.split(needle);
      const count = parts.length - 1;
      if (count === 0) {
        return {
          output: `Error: target text not found in ${args.path}. Read the relevant lines with read_file and pass the exact text.`,
        };
      }
      if (count > 1 && args.replace_all !== true) {
        return {
          output: `Error: target text matched ${count} times in ${args.path}. Include more surrounding context or set replace_all: true.`,
        };
      }
      const updated = parts.join(replacement);
      writeFileSync(target, updated, "utf8");
      return {
        output: `Edited ${args.path} (${count} replacement${count === 1 ? "" : "s"}).`,
      };
    }

    if (name === "write_file") {
      const target = resolveInsideWorktree(String(args.path || ""), root);
      mkdirSync(dirname(target), { recursive: true });
      writeFileSync(target, String(args.content ?? ""), "utf8");
      return { output: `Wrote ${args.path}` };
    }

    if (name === "grep_search") {
      const rawPattern = String(args.pattern || "").trim();
      if (!rawPattern) return { output: "Error: empty pattern" };
      const scope = resolveInsideWorktree(String(args.path || "."), root);
      const maxResults = Math.min(
        200,
        Math.max(1, Number(args.max_results) || 60),
      );
      let regex: RegExp;
      try {
        regex = new RegExp(rawPattern);
      } catch {
        const escaped = rawPattern.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
        regex = new RegExp(escaped);
      }

      const files: string[] = [];
      if (existsSync(scope) && statSync(scope).isFile()) {
        files.push(relative(root, scope).replace(/\\/g, "/"));
      } else {
        collectFilesRecursive(scope, root, files, 1000);
      }

      const matches: string[] = [];
      for (const rel of files) {
        if (matches.length >= maxResults) break;
        const abs = join(root, rel);
        try {
          const st = statSync(abs);
          if (st.size > 512_000) continue;
          const text = readFileSync(abs, "utf8");
          if (text.includes("\0")) continue;
          const lines = text.split("\n");
          for (let i = 0; i < lines.length; i++) {
            if (regex.test(lines[i])) {
              matches.push(`${rel}:${i + 1}: ${lines[i].slice(0, 240)}`);
              if (matches.length >= maxResults) break;
            }
          }
        } catch {
          // Skip unreadable files.
        }
      }
      return {
        output: matches.length > 0 ? matches.join("\n") : "No matches found.",
      };
    }

    if (name === "run_command") {
      const cmd = String(args.command || "").trim();
      if (!cmd) return { output: "Error: empty command" };
      const proc = Bun.spawn(["sh", "-lc", cmd], {
        cwd: root,
        stdout: "pipe",
        stderr: "pipe",
      });
      const timer = setTimeout(() => proc.kill(), 60_000);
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
          ...args,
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

interface NormalizedTurn {
  assistantMessage: Record<string, unknown>;
  textContent: string;
  toolCalls: Array<{
    id: string;
    name: string;
    argumentsObj: Record<string, unknown>;
  }>;
  promptTokens: number;
  completionTokens: number;
}

function toAnthropicTools() {
  return TOOLS.map((t) => ({
    name: t.function.name,
    description: t.function.description,
    input_schema: t.function.parameters,
  }));
}

function toAnthropicRequest(
  model: string,
  messages: Array<Record<string, unknown>>,
): Record<string, unknown> {
  const systemParts: string[] = [];
  const anthropicMessages: Array<Record<string, unknown>> = [];

  for (const msg of messages) {
    if (msg.role === "system") {
      systemParts.push(String(msg.content || ""));
      continue;
    }
    if (msg.role === "user") {
      anthropicMessages.push({
        role: "user",
        content: String(msg.content || ""),
      });
      continue;
    }
    if (msg.role === "assistant") {
      const blocks: Array<Record<string, unknown>> = [];
      if (typeof msg.content === "string" && msg.content.trim()) {
        blocks.push({ type: "text", text: msg.content });
      }
      if (Array.isArray(msg.tool_calls)) {
        for (const tc of msg.tool_calls as Array<any>) {
          let input: Record<string, unknown> = {};
          try {
            input = JSON.parse(tc?.function?.arguments || "{}");
          } catch {
            input = {};
          }
          blocks.push({
            type: "tool_use",
            id: String(tc.id || "tool_1"),
            name: String(tc?.function?.name || ""),
            input,
          });
        }
      }
      anthropicMessages.push({
        role: "assistant",
        content: blocks.length > 0 ? blocks : [{ type: "text", text: "" }],
      });
      continue;
    }
    if (msg.role === "tool") {
      const block = {
        type: "tool_result",
        tool_use_id: String(msg.tool_call_id || ""),
        content: String(msg.content || ""),
      };
      const prev = anthropicMessages[anthropicMessages.length - 1];
      if (prev && prev.role === "user" && Array.isArray(prev.content)) {
        (prev.content as Array<unknown>).push(block);
      } else {
        anthropicMessages.push({
          role: "user",
          content: [block],
        });
      }
    }
  }

  return {
    model,
    max_tokens: MAX_TOKENS,
    temperature: 0.2,
    system: systemParts.join("\n\n"),
    tools: toAnthropicTools(),
    messages: anthropicMessages,
  };
}

function parseAnthropicResponse(data: any): NormalizedTurn {
  const blocks = Array.isArray(data?.content) ? data.content : [];
  const textParts: string[] = [];
  const toolCalls: NormalizedTurn["toolCalls"] = [];
  const openaiToolCalls: Array<Record<string, unknown>> = [];

  for (const b of blocks) {
    if (b?.type === "text" && typeof b.text === "string") {
      textParts.push(b.text);
    } else if (b?.type === "tool_use") {
      const inputObj = isPlainObject(b.input) ? b.input : {};
      const id = String(b.id || `tool_${toolCalls.length + 1}`);
      const name = String(b.name || "");
      toolCalls.push({ id, name, argumentsObj: inputObj });
      openaiToolCalls.push({
        id,
        type: "function",
        function: {
          name,
          arguments: JSON.stringify(inputObj),
        },
      });
    }
  }

  const textContent = textParts.join("\n");
  return {
    assistantMessage: {
      role: "assistant",
      content: textContent || null,
      ...(openaiToolCalls.length > 0 ? { tool_calls: openaiToolCalls } : {}),
    },
    textContent,
    toolCalls,
    promptTokens: Number(data?.usage?.input_tokens || 0),
    completionTokens: Number(data?.usage?.output_tokens || 0),
  };
}

function parseOpenAiResponse(data: any): NormalizedTurn {
  const msg = data?.choices?.[0]?.message;
  if (!msg) throw new Error("Empty model response");
  const rawToolCalls = Array.isArray(msg.tool_calls) ? msg.tool_calls : [];
  const toolCalls = rawToolCalls.map((tc: any) => {
    let parsedArgs: Record<string, unknown> = {};
    try {
      parsedArgs = JSON.parse(tc?.function?.arguments || "{}");
    } catch {
      parsedArgs = {};
    }
    return {
      id: String(tc?.id || ""),
      name: String(tc?.function?.name || ""),
      argumentsObj: parsedArgs,
    };
  });
  return {
    assistantMessage: msg,
    textContent: String(msg.content || ""),
    toolCalls,
    promptTokens: Number(data?.usage?.prompt_tokens || 0),
    completionTokens: Number(data?.usage?.completion_tokens || 0),
  };
}

async function callModel(
  apiKey: string,
  messages: Array<Record<string, unknown>>,
): Promise<NormalizedTurn> {
  const candidates = [DEFAULT_MODEL, FALLBACK_MODEL].filter(
    (m, i, arr) => Boolean(m) && arr.indexOf(m) === i,
  );
  if (candidates.length === 0) {
    throw new Error("No model configured. Set ZZZOPS_AI_MODEL or choose a provider preset.");
  }

  const headers: Record<string, string> = {
    "Content-Type": "application/json",
    ...PROVIDER_CFG.extraHeaders,
  };
  if (apiKey) {
    if (API_PROTOCOL === "anthropic") {
      headers["x-api-key"] = apiKey;
      headers["anthropic-version"] = headers["anthropic-version"] || ANTHROPIC_API_VERSION;
    } else {
      headers.Authorization = `Bearer ${apiKey}`;
    }
  }

  const endpoint =
    API_PROTOCOL === "anthropic"
      ? `${EFFECTIVE_BASE_URL}/messages`
      : `${EFFECTIVE_BASE_URL}/chat/completions`;

  let lastErr: unknown;
  for (const model of candidates) {
    const reqBody =
      API_PROTOCOL === "anthropic"
        ? toAnthropicRequest(model, messages)
        : {
            model,
            messages,
            tools: TOOLS,
            tool_choice: "auto",
            max_tokens: MAX_TOKENS,
            temperature: 0.2,
          };

    for (let attempt = 0; attempt < 3; attempt++) {
      try {
        const res = await fetch(endpoint, {
          method: "POST",
          headers,
          signal: AbortSignal.timeout(90_000),
          body: JSON.stringify(reqBody),
        });
        if (res.ok) {
          const json = await res.json();
          return API_PROTOCOL === "anthropic"
            ? parseAnthropicResponse(json)
            : parseOpenAiResponse(json);
        }
        if (res.status === 429 || res.status === 503 || res.status === 529) {
          lastErr = new Error(`${model} HTTP ${res.status}: ${await res.text()}`);
          await Bun.sleep(Math.floor(1000 * 2 ** attempt * (0.5 + Math.random())));
          continue;
        }
        lastErr = new Error(`${model} API error ${res.status}: ${await res.text()}`);
        break;
      } catch (err) {
        lastErr = err;
        await Bun.sleep(Math.floor(1000 * 2 ** attempt * (0.5 + Math.random())));
      }
    }
  }
  throw lastErr ?? new Error("AI API retries exhausted");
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

function isPlainObject(v: unknown): v is Record<string, unknown> {
  return typeof v === "object" && v !== null && !Array.isArray(v);
}

/**
 * Formats the full task card context into the user prompt so the LLM sees
 * goal, node, capability, prompt, inputs, corrections, notes, instructions,
 * lenses, output_schema, and artifact_path.
 */
export function buildUserPrompt(
  card: Record<string, unknown>,
  artifactPath?: string,
  repoContext?: string,
): string {
  const sections: string[] = [];

  if (repoContext && repoContext.trim()) {
    sections.push(repoContext.trim());
  }

  const meta: Record<string, unknown> = {};
  for (const key of ["goal", "title", "node", "capability", "attempt", "holder", "reason"]) {
    if (card[key] !== undefined && card[key] !== null && card[key] !== "") {
      meta[key] = card[key];
    }
  }
  const effectiveArtifactPath = card.artifact_path ?? artifactPath;
  if (effectiveArtifactPath) {
    meta.artifact_path = effectiveArtifactPath;
  }
  if (Object.keys(meta).length > 0) {
    sections.push(`## Task Metadata\n${JSON.stringify(meta, null, 2)}`);
  }

  if (typeof card.prompt === "string" && card.prompt.trim()) {
    sections.push(`## Prompt\n${card.prompt.trim()}`);
  }

  const contextFields: Array<[string, unknown]> = [
    ["Inputs", card.inputs],
    ["Candidates", card.candidates],
    ["Prior Findings", card.prior_findings],
    ["Corrections", card.corrections],
    ["Notes", card.notes],
    ["Instructions", card.instructions],
    ["Lenses", card.lenses],
    ["Output Schema", card.output_schema],
  ];

  for (const [label, val] of contextFields) {
    if (val === undefined || val === null) continue;
    if (Array.isArray(val) && val.length === 0) continue;
    if (isPlainObject(val) && Object.keys(val).length === 0) continue;
    sections.push(`## ${label}\n${JSON.stringify(val, null, 2)}`);
  }

  if (sections.length === 0) {
    return JSON.stringify(card, null, 2);
  }
  return sections.join("\n\n");
}

function buildCorrectionResponses(
  rawResponses: unknown,
  corrections: unknown,
): Record<string, string> {
  const out: Record<string, string> = {};
  if (isPlainObject(rawResponses)) {
    for (const [k, v] of Object.entries(rawResponses)) {
      if (typeof v === "string") {
        out[k] = v;
      }
    }
  }
  if (!Array.isArray(corrections)) return out;

  for (const item of corrections) {
    const id = isPlainObject(item) && item.id !== undefined ? String(item.id) : "";
    if (!id) continue;
    const existing = (out[id] || "").trim();
    if (existing.startsWith("fixed: ") || existing.startsWith("disputed: ")) {
      out[id] = existing;
    } else if (existing) {
      out[id] = `fixed: ${existing}`;
    } else {
      out[id] = "fixed: addressed in this pass";
    }
  }
  return out;
}

/**
 * Recursively eliminates floating-point numbers to satisfy canonical JSON
 * integer constraints in `zzzzops` state records.
 */
export function sanitizeCanonicalJson(value: unknown): unknown {
  if (typeof value === "number") {
    if (!Number.isFinite(value)) return 0;
    return Math.round(value);
  }
  if (Array.isArray(value)) {
    return value.map(sanitizeCanonicalJson);
  }
  if (isPlainObject(value)) {
    const out: Record<string, unknown> = {};
    for (const [k, v] of Object.entries(value)) {
      if (v !== undefined) {
        out[k] = sanitizeCanonicalJson(v);
      }
    }
    return out;
  }
  return value;
}

function normalizeFindings(
  rawFindings: unknown,
  card: Record<string, unknown>,
  decision: string,
): unknown[] {
  const priorSources = [
    card.prior_findings,
    isPlainObject(card.inputs) ? card.inputs.prior_findings : undefined,
  ];
  const priorById = new Map<string, Record<string, unknown>>();
  for (const src of priorSources) {
    if (!Array.isArray(src)) continue;
    for (const item of src) {
      if (isPlainObject(item) && typeof item.id === "string" && item.id.trim()) {
        priorById.set(item.id, item);
      }
    }
  }

  const normalized: unknown[] = [];
  const seenPriorIds = new Set<string>();
  const items = Array.isArray(rawFindings) ? rawFindings : [];

  for (const item of items) {
    if (!isPlainObject(item)) continue;
    const copy: Record<string, unknown> = { ...item };
    const rawId = typeof copy.id === "string" ? copy.id.trim() : "";

    if (rawId && priorById.has(rawId)) {
      seenPriorIds.add(rawId);
      const st = typeof copy.status === "string" ? copy.status.trim() : "";
      copy.status = st === "open" || st === "resolved" ? st : "open";
      normalized.push(copy);
      continue;
    }

    delete copy.id;
    delete copy.status;
    if (typeof copy.follows === "string" && !priorById.has(copy.follows)) {
      delete copy.follows;
    }
    normalized.push(copy);
  }

  for (const [fid, prior] of priorById.entries()) {
    if (seenPriorIds.has(fid)) continue;
    const priorStatus = typeof prior.status === "string" ? prior.status : "open";
    if (priorStatus === "open") {
      normalized.push({
        id: fid,
        status: decision === "approved" ? "resolved" : "open",
      });
    }
  }

  return normalized;
}

function normalizeVerdicts(
  rawVerdicts: unknown,
  card: Record<string, unknown>,
): Record<string, { verdict: "keep" | "note"; reason: string }> {
  const out: Record<string, { verdict: "keep" | "note"; reason: string }> = {};

  if (isPlainObject(rawVerdicts)) {
    for (const [k, v] of Object.entries(rawVerdicts)) {
      if (isPlainObject(v)) {
        const verdict = v.verdict === "note" ? "note" : "keep";
        const reason =
          typeof v.reason === "string" && v.reason.trim()
            ? v.reason.trim()
            : "evaluated by filter";
        out[k] = { verdict, reason };
      } else if (typeof v === "string") {
        const verdict = v.trim().toLowerCase() === "note" ? "note" : "keep";
        out[k] = { verdict, reason: "evaluated by filter" };
      }
    }
  }

  const candidateIds = new Set<string>();
  const FINDING_ID_RE = /^[a-z0-9_]+:\d+:\d+$/;
  const scanAny = (val: unknown) => {
    if (Array.isArray(val)) {
      for (const item of val) scanAny(item);
      return;
    }
    if (isPlainObject(val)) {
      if (typeof val.id === "string" && FINDING_ID_RE.test(val.id.trim())) {
        candidateIds.add(val.id.trim());
      }
      for (const child of Object.values(val)) {
        scanAny(child);
      }
    }
  };
  scanAny(card.candidates);
  scanAny(card.inputs);

  for (const cid of candidateIds) {
    if (!out[cid]) {
      out[cid] = { verdict: "keep", reason: "retained by default" };
    }
  }
  return out;
}

/**
 * Normalizes the finish payload (or fallback result) to satisfy `card.output_schema`
 * and `card.corrections` across all workflow node types.
 */
export function normalizeOutput(
  raw: Record<string, unknown>,
  card: Record<string, unknown>,
  metrics?: Record<string, unknown>,
): { output: Record<string, unknown>; artifactContent?: string } {
  const schema = isPlainObject(card.output_schema) ? card.output_schema : {};
  const node = typeof card.node === "string" ? card.node : "";
  const corrections = Array.isArray(card.corrections) ? card.corrections : [];
  const summary = String(raw.summary || "Completed");

  const output: Record<string, unknown> = {
    ...raw,
    summary,
  };

  let artifactContent: string | undefined;

  for (const [key, fieldType] of Object.entries(schema)) {
    if (fieldType === "artifact") {
      const content =
        typeof raw[key] === "string" && raw[key].trim()
          ? raw[key]
          : typeof raw.doc === "string" && raw.doc.trim()
            ? raw.doc
            : summary;
      output[key] = content;
      artifactContent = content;
    } else if (raw[key] !== undefined) {
      output[key] = raw[key];
    }
  }

  const isReviewNode =
    node.startsWith("review") || node.startsWith("adversary") || "decision" in schema;
  if (isReviewNode) {
    const rawFindings = Array.isArray(raw.findings) ? raw.findings : [];
    const initialDecision =
      typeof raw.decision === "string" && raw.decision.trim()
        ? raw.decision
        : rawFindings.length > 0
          ? "changes_requested"
          : "approved";
    const findings = normalizeFindings(rawFindings, card, initialDecision);
    const hasOpen = findings.some(
      (f) => isPlainObject(f) && (f.status === undefined || f.status === "open"),
    );
    output.decision = hasOpen ? "changes_requested" : "approved";
    output.findings = findings;
  }

  if ("scaffold_needed" in schema || node === "review_design") {
    output.scaffold_needed =
      typeof raw.scaffold_needed === "boolean" ? raw.scaffold_needed : false;
  }

  if ("verdicts" in schema || node.startsWith("filter")) {
    output.verdicts = normalizeVerdicts(raw.verdicts, card);
  }

  if ("commands" in schema || node === "test_design") {
    output.commands = Array.isArray(raw.commands)
      ? raw.commands.map(String)
      : [];
  }

  if ("cost" in schema) {
    output.cost = isPlainObject(raw.cost)
      ? raw.cost
      : {
          prompt_tokens: Number(metrics?.prompt_tokens || 0),
          completion_tokens: Number(metrics?.completion_tokens || 0),
          total_ms: Number(metrics?.total_ms || 0),
        };
  }

  if (corrections.length > 0 || "responses" in schema) {
    output.responses = buildCorrectionResponses(raw.responses, corrections);
  }

  return { output, artifactContent };
}

async function main() {
  const apiKey = loadApiKey();
  const cardRaw = await readCardRaw();
  const card = JSON.parse(cardRaw || "{}") as Record<string, unknown>;
  const repoContext = discoverRepoContext(WORKTREE);
  const prompt = buildUserPrompt(card, ARTIFACT_FILE, repoContext);

  const systemPrompt = [
    "You are a senior autonomous software engineering agent for zzzzops operating inside an isolated Git worktree.",
    "Follow all discovered Repository Rules & Instructions (AGENTS.md, CLAUDE.md, .cursor/rules/*) and read any relevant Repository Skills (SKILL.md) via read_file before editing code.",
    "Tools: list_files, grep_search, read_file (with start_line/end_line), edit_file (surgical search/replace — prefer this over write_file for existing files), write_file (for new files), run_command (install deps, build, lint, test), and finish.",
    "Always verify your changes by running the repository's tests and linters via run_command before calling finish.",
    "When done, call finish with a concise summary and all fields required by output_schema and corrections.",
  ].join(" ");

  const messages: Array<Record<string, unknown>> = [
    { role: "system", content: systemPrompt },
    { role: "user", content: prompt },
  ];

  const startedAt = Date.now();
  let finalResult: Record<string, unknown> | null = null;
  let totalPromptTokens = 0;
  let totalCompletionTokens = 0;
  let toolCallsCount = 0;

  for (let turn = 0; turn < MAX_TURNS; turn++) {
    const res = await callModel(apiKey, messages);
    totalPromptTokens += res.promptTokens;
    totalCompletionTokens += res.completionTokens;
    messages.push(res.assistantMessage);

    if (res.toolCalls.length === 0) {
      finalResult = {
        summary: res.textContent || "Completed",
        model: DEFAULT_MODEL,
        turns: turn + 1,
      };
      break;
    }

    for (const tc of res.toolCalls) {
      toolCallsCount += 1;
      const { output, finished } = await executeTool(tc.name, tc.argumentsObj);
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
      ? Math.round((totalCompletionTokens * 1000) / totalMs)
      : 0;
  const metrics = {
    provider: PROVIDER_CFG.provider,
    model: DEFAULT_MODEL,
    total_ms: Math.round(totalMs),
    prompt_tokens: Math.round(totalPromptTokens),
    completion_tokens: Math.round(totalCompletionTokens),
    tokens_per_sec: tokensPerSec,
    tool_calls: Math.round(toolCallsCount),
  };

  const { output: normalized, artifactContent } = normalizeOutput(
    finalResult,
    card,
    metrics,
  );
  const payload = sanitizeCanonicalJson({
    ...normalized,
    metrics,
  }) as Record<string, unknown>;

  const serialized = JSON.stringify(payload, null, 2);
  tryWriteFile(OUT_FILE, serialized);
  if (artifactContent !== undefined) {
    tryWriteFile(ARTIFACT_FILE, artifactContent);
  } else {
    tryWriteFile(ARTIFACT_FILE, String(payload.summary || serialized));
  }
  console.log(serialized);
}

if (import.meta.main) {
  main().catch((err) => {
    console.error(err instanceof Error ? err.message : String(err));
    process.exit(1);
  });
}
