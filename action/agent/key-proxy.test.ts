import { afterEach, describe, expect, test } from "bun:test";
import { existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createKeyProxy, type KeyProxyHandle } from "./key-proxy.ts";

const activeServers: Array<{ stop: (closeActive?: boolean) => void }> = [];
const activeProxies: KeyProxyHandle[] = [];
const tempDirs: string[] = [];
const originalNvidiaKey = process.env.NVIDIA_API_KEY;

afterEach(() => {
  for (const proxy of activeProxies.splice(0)) {
    proxy.stop();
  }
  for (const srv of activeServers.splice(0)) {
    srv.stop(true);
  }
  for (const dir of tempDirs.splice(0)) {
    rmSync(dir, { recursive: true, force: true });
  }
  if (originalNvidiaKey === undefined) {
    delete process.env.NVIDIA_API_KEY;
  } else {
    process.env.NVIDIA_API_KEY = originalNvidiaKey;
  }
});

describe("key-proxy", () => {
  test("forwards_chat_completions_with_auth_header", async () => {
    let seenAuth: string | null = null;
    let seenPath = "";
    let seenMethod = "";
    let seenBody: unknown = null;

    const upstream = Bun.serve({
      hostname: "127.0.0.1",
      port: 0,
      async fetch(req) {
        const url = new URL(req.url);
        seenPath = url.pathname;
        seenMethod = req.method;
        seenAuth = req.headers.get("authorization");
        seenBody = await req.json();
        return Response.json({
          id: "chatcmpl-1",
          choices: [{ message: { role: "assistant", content: "ok" } }],
        });
      },
    });
    activeServers.push(upstream);

    const proxy = createKeyProxy({
      apiKey: "nvapi-test-secret-key",
      upstreamBaseUrl: `http://127.0.0.1:${upstream.port}/v1`,
    });
    activeProxies.push(proxy);

    const res = await fetch(`${proxy.baseUrl}/v1/chat/completions`, {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        Authorization: "Bearer attacker-spoofed-token",
      },
      body: JSON.stringify({ model: "nvidia/nemotron-3.5-super-vl-120b-a12b", messages: [] }),
    });

    expect(res.status).toBe(200);
    const body = await res.json();
    expect(body.id).toBe("chatcmpl-1");
    expect(seenMethod).toBe("POST");
    expect(seenPath).toBe("/v1/chat/completions");
    expect(seenAuth).toBe("Bearer nvapi-test-secret-key");
    expect(seenBody).toEqual({
      model: "nvidia/nemotron-3.5-super-vl-120b-a12b",
      messages: [],
    });
  });

  test("rejects_other_paths_403", async () => {
    let upstreamHit = false;
    const upstream = Bun.serve({
      hostname: "127.0.0.1",
      port: 0,
      fetch() {
        upstreamHit = true;
        return new Response("should not reach", { status: 200 });
      },
    });
    activeServers.push(upstream);

    const proxy = createKeyProxy({
      apiKey: "nvapi-test-secret-key",
      upstreamBaseUrl: `http://127.0.0.1:${upstream.port}/v1`,
    });
    activeProxies.push(proxy);

    const modelsRes = await fetch(`${proxy.baseUrl}/v1/models`, { method: "GET" });
    expect(modelsRes.status).toBe(403);

    const getChatRes = await fetch(`${proxy.baseUrl}/v1/chat/completions`, { method: "GET" });
    expect(getChatRes.status).toBe(403);

    const embeddingsRes = await fetch(`${proxy.baseUrl}/v1/embeddings`, {
      method: "POST",
      body: "{}",
    });
    expect(embeddingsRes.status).toBe(403);

    expect(upstreamHit).toBe(false);
  });

  test("retries_429_then_succeeds", async () => {
    let attempts = 0;
    const sleepDelays: number[] = [];

    const upstream = Bun.serve({
      hostname: "127.0.0.1",
      port: 0,
      async fetch(req) {
        attempts += 1;
        await req.text();
        if (attempts <= 2) {
          return new Response("rate limited", { status: 429 });
        }
        if (attempts === 3) {
          return new Response("upstream error", { status: 503 });
        }
        return Response.json({ ok: true, attempts });
      },
    });
    activeServers.push(upstream);

    const proxy = createKeyProxy({
      apiKey: "nvapi-retry-key",
      upstreamBaseUrl: `http://127.0.0.1:${upstream.port}/v1`,
      sleep: async (ms) => {
        sleepDelays.push(ms);
      },
      random: () => 0.5,
      baseDelayMs: 1000,
      maxDelayMs: 30_000,
    });
    activeProxies.push(proxy);

    const res = await fetch(`${proxy.baseUrl}/v1/chat/completions`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ messages: [{ role: "user", content: "hi" }] }),
    });

    expect(res.status).toBe(200);
    expect(await res.json()).toEqual({ ok: true, attempts: 4 });
    expect(attempts).toBe(4);
    expect(sleepDelays).toEqual([500, 1000, 2000]);
  });

  test("stops_after_5_retries_on_persistent_429", async () => {
    let attempts = 0;
    const sleepDelays: number[] = [];

    const upstream = Bun.serve({
      hostname: "127.0.0.1",
      port: 0,
      fetch() {
        attempts += 1;
        return new Response("still rate limited", { status: 429 });
      },
    });
    activeServers.push(upstream);

    const proxy = createKeyProxy({
      apiKey: "nvapi-retry-cap",
      upstreamBaseUrl: `http://127.0.0.1:${upstream.port}/v1`,
      sleep: async (ms) => {
        sleepDelays.push(ms);
      },
      random: () => 0.5,
      baseDelayMs: 1000,
      maxDelayMs: 30_000,
    });
    activeProxies.push(proxy);

    const res = await fetch(`${proxy.baseUrl}/v1/chat/completions`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ messages: [] }),
    });

    expect(res.status).toBe(429);
    // 1 initial attempt + 5 retries = 6 total requests
    expect(attempts).toBe(6);
    expect(sleepDelays).toEqual([500, 1000, 2000, 4000, 8000]);
  });

  test("key_not_in_process_env_after_start", async () => {
    process.env.NVIDIA_API_KEY = "nvapi-env-secret";

    let seenAuth: string | null = null;
    const upstream = Bun.serve({
      hostname: "127.0.0.1",
      port: 0,
      fetch(req) {
        seenAuth = req.headers.get("authorization");
        return Response.json({ ok: true });
      },
    });
    activeServers.push(upstream);

    const dir = mkdtempSync(join(tmpdir(), "zzzzops-proxy-test-"));
    tempDirs.push(dir);
    const portFile = join(dir, "zzzzops-proxy.port");

    const proxy = createKeyProxy({
      upstreamBaseUrl: `http://127.0.0.1:${upstream.port}/v1`,
      portFile,
    });
    activeProxies.push(proxy);

    expect(process.env.NVIDIA_API_KEY).toBeUndefined();
    expect("NVIDIA_API_KEY" in process.env).toBe(false);
    expect(existsSync(portFile)).toBe(true);
    expect(readFileSync(portFile, "utf8").trim()).toBe(String(proxy.port));

    const res = await fetch(`${proxy.baseUrl}/v1/chat/completions`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ messages: [] }),
    });
    expect(res.status).toBe(200);
    expect(seenAuth).toBe("Bearer nvapi-env-secret");
  });

  test("nvp_agent_runs_via_key_proxy_without_api_key_in_env", async () => {
    let seenAuth: string | null = null;
    const upstream = Bun.serve({
      hostname: "127.0.0.1",
      port: 0,
      async fetch(req) {
        seenAuth = req.headers.get("authorization");
        await req.json();
        return Response.json({
          choices: [
            {
              message: {
                role: "assistant",
                content: null,
                tool_calls: [
                  {
                    id: "call_1",
                    type: "function",
                    function: {
                      name: "finish",
                      arguments: JSON.stringify({
                        summary: "Implemented via proxy",
                        files_changed: ["hello.txt"],
                      }),
                    },
                  },
                ],
              },
            },
          ],
          usage: { prompt_tokens: 10, completion_tokens: 5 },
        });
      },
    });
    activeServers.push(upstream);

    const proxy = createKeyProxy({
      apiKey: "nvapi-agent-proxy-secret",
      upstreamBaseUrl: `http://127.0.0.1:${upstream.port}/v1`,
    });
    activeProxies.push(proxy);

    const worktree = mkdtempSync(join(tmpdir(), "zzzzops-nvp-wt-"));
    tempDirs.push(worktree);

    const agentPath = join(import.meta.dir, "nvp-agent.ts");
    const proc = Bun.spawn(["bun", "run", agentPath], {
      cwd: worktree,
      env: {
        PATH: process.env.PATH || "/usr/local/bin:/usr/bin:/bin",
        HOME: worktree,
        NVIDIA_BASE_URL: `${proxy.baseUrl}/v1`,
        ZZZOPS_WORKTREE: worktree,
      },
      stdin: new Response(JSON.stringify({ prompt: "Say hello" })).body!,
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
    expect(seenAuth).toBe("Bearer nvapi-agent-proxy-secret");
    const parsed = JSON.parse(stdout);
    expect(parsed.summary).toBe("Implemented via proxy");
    expect(parsed.files_changed).toEqual(["hello.txt"]);
  });

  test("strips_hop_by_hop_and_encoding_headers_on_gzip_upstream", async () => {
    const payload = JSON.stringify({
      id: "chatcmpl-gzip",
      choices: [{ message: { role: "assistant", content: "decompressed ok" } }],
    });
    const compressed = Bun.gzipSync(Buffer.from(payload, "utf8"));

    const upstream = Bun.serve({
      hostname: "127.0.0.1",
      port: 0,
      fetch() {
        return new Response(compressed, {
          status: 200,
          headers: {
            "Content-Type": "application/json",
            "Content-Encoding": "gzip",
            "Content-Length": String(compressed.byteLength),
          },
        });
      },
    });
    activeServers.push(upstream);

    const proxy = createKeyProxy({
      apiKey: "nvapi-gzip-test",
      upstreamBaseUrl: `http://127.0.0.1:${upstream.port}/v1`,
    });
    activeProxies.push(proxy);

    const res = await fetch(`${proxy.baseUrl}/v1/chat/completions`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ messages: [{ role: "user", content: "hi" }] }),
    });

    expect(res.status).toBe(200);
    expect(res.headers.get("content-encoding")).toBeNull();
    const json = await res.json();
    expect(json.id).toBe("chatcmpl-gzip");
    expect(json.choices[0].message.content).toBe("decompressed ok");
  });

  test("anthropic_provider_forwards_messages_with_x_api_key_and_rejects_chat_completions", async () => {
    let seenApiKey: string | null = null;
    let seenVersion: string | null = null;
    let seenPath = "";

    const upstream = Bun.serve({
      hostname: "127.0.0.1",
      port: 0,
      async fetch(req) {
        seenPath = new URL(req.url).pathname;
        seenApiKey = req.headers.get("x-api-key");
        seenVersion = req.headers.get("anthropic-version");
        return Response.json({
          id: "msg_123",
          content: [{ type: "text", text: "hello from claude" }],
          usage: { input_tokens: 10, output_tokens: 5 },
        });
      },
    });
    activeServers.push(upstream);

    const proxy = createKeyProxy({
      apiKey: "sk-ant-test-key",
      provider: "claude",
      upstreamBaseUrl: `http://127.0.0.1:${upstream.port}/v1`,
    });
    activeProxies.push(proxy);
    expect(proxy.protocol).toBe("anthropic");

    const forbidden = await fetch(`${proxy.baseUrl}/v1/chat/completions`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({}),
    });
    expect(forbidden.status).toBe(403);

    const ok = await fetch(`${proxy.baseUrl}/v1/messages`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ model: "claude-sonnet-4-5", messages: [] }),
    });
    expect(ok.status).toBe(200);
    expect(seenPath).toBe("/v1/messages");
    expect(seenApiKey).toBe("sk-ant-test-key");
    expect(seenVersion).toBe("2023-06-01");
  });
});
