import { mkdirSync, renameSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import {
  type ApiProtocol,
  PROVIDER_PRESETS,
  resolveProviderConfig,
} from "./providers.ts";

export const DEFAULT_UPSTREAM_BASE_URL = PROVIDER_PRESETS.nvidia.baseUrl;
const DEFAULT_MAX_RETRIES = 5;
const DEFAULT_BASE_DELAY_MS = 1000;
const DEFAULT_MAX_DELAY_MS = 30_000;

export interface KeyProxyOptions {
  apiKey?: string;
  provider?: string;
  protocol?: ApiProtocol;
  upstreamBaseUrl?: string;
  port?: number;
  portFile?: string;
  maxRetries?: number;
  baseDelayMs?: number;
  maxDelayMs?: number;
  sleep?: (ms: number) => Promise<void>;
  random?: () => number;
}

export interface KeyProxyHandle {
  port: number;
  baseUrl: string;
  protocol: ApiProtocol;
  stop: () => void;
}

function isRetryableStatus(status: number): boolean {
  return status === 429 || (status >= 500 && status < 600);
}

function writePortFileAtomic(portFile: string, port: number): void {
  mkdirSync(dirname(portFile), { recursive: true });
  const tmpPath = `${portFile}.${process.pid}.tmp`;
  writeFileSync(tmpPath, `${port}\n`, { mode: 0o644 });
  renameSync(tmpPath, portFile);
}

/**
 * Starts a localhost-only proxy that injects the configured provider's API key
 * into `POST /v1/chat/completions` (OpenAI-compatible) or `POST /v1/messages`
 * (Anthropic-compatible) requests, and immediately deletes API key env vars
 * from `process.env`.
 */
export function createKeyProxy(options: KeyProxyOptions = {}): KeyProxyHandle {
  const apiKey = (
    options.apiKey ??
    process.env.ZZZOPS_API_KEY ??
    process.env.NVIDIA_API_KEY ??
    ""
  ).trim();
  delete process.env.ZZZOPS_API_KEY;
  delete process.env.NVIDIA_API_KEY;

  if (!apiKey) {
    throw new Error("ZZZOPS_API_KEY or NVIDIA_API_KEY is required to start key-proxy");
  }

  const cfg = resolveProviderConfig({
    provider: options.provider,
    baseUrl: options.upstreamBaseUrl,
    protocol: options.protocol,
  });

  const allowedPath =
    cfg.protocol === "anthropic" ? "/v1/messages" : "/v1/chat/completions";
  const upstreamEndpoint =
    cfg.protocol === "anthropic"
      ? `${cfg.baseUrl}/messages`
      : `${cfg.baseUrl}/chat/completions`;

  const maxRetries = options.maxRetries ?? DEFAULT_MAX_RETRIES;
  const baseDelayMs = options.baseDelayMs ?? DEFAULT_BASE_DELAY_MS;
  const maxDelayMs = options.maxDelayMs ?? DEFAULT_MAX_DELAY_MS;
  const sleep = options.sleep ?? ((ms: number) => Bun.sleep(ms));
  const random = options.random ?? Math.random;

  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: options.port ?? 0,
    async fetch(req) {
      const url = new URL(req.url);
      if (req.method !== "POST" || url.pathname !== allowedPath) {
        return new Response("Forbidden", { status: 403 });
      }

      const bodyBytes = new Uint8Array(await req.arrayBuffer());
      const contentType = req.headers.get("content-type") || "application/json";

      const headers: Record<string, string> = {
        "Content-Type": contentType,
        ...cfg.extraHeaders,
      };
      if (cfg.authHeader === "x-api-key") {
        headers["x-api-key"] = apiKey;
      } else {
        headers.Authorization = `Bearer ${apiKey}`;
      }

      for (let attempt = 0; attempt <= maxRetries; attempt++) {
        try {
          const upstreamRes = await fetch(upstreamEndpoint, {
            method: "POST",
            headers,
            body: bodyBytes,
            signal: req.signal,
          });

          if (isRetryableStatus(upstreamRes.status) && attempt < maxRetries) {
            await upstreamRes.body?.cancel().catch((cancelErr) => {
              console.error("key-proxy: failed to cancel retryable response body:", cancelErr);
            });
            const cap = Math.min(maxDelayMs, baseDelayMs * 2 ** attempt);
            const delayMs = Math.floor(random() * cap);
            await sleep(delayMs);
            continue;
          }

          const responseHeaders = new Headers(upstreamRes.headers);
          for (const h of [
            "content-encoding",
            "content-length",
            "transfer-encoding",
            "connection",
          ]) {
            responseHeaders.delete(h);
          }

          return new Response(upstreamRes.body, {
            status: upstreamRes.status,
            statusText: upstreamRes.statusText,
            headers: responseHeaders,
          });
        } catch (err) {
          if (req.signal.aborted || attempt >= maxRetries) {
            const message = err instanceof Error ? err.message : String(err);
            return new Response(`Upstream request failed: ${message}`, { status: 502 });
          }
          const cap = Math.min(maxDelayMs, baseDelayMs * 2 ** attempt);
          const delayMs = Math.floor(random() * cap);
          await sleep(delayMs);
        }
      }

      return new Response("Upstream retries exhausted", { status: 502 });
    },
  });

  const port = server.port;
  if (port === undefined) {
    server.stop(true);
    throw new Error("Failed to bind key-proxy port");
  }

  if (options.portFile) {
    writePortFileAtomic(options.portFile, port);
  }

  return {
    port,
    baseUrl: `http://127.0.0.1:${port}`,
    protocol: cfg.protocol,
    stop: () => server.stop(true),
  };
}

if (import.meta.main) {
  const portFile =
    process.env.ZZZOPS_PROXY_PORT_FILE?.trim() ||
    join(process.env.RUNNER_TEMP?.trim() || tmpdir(), "zzzzops-proxy.port");

  const handle = createKeyProxy({ portFile });
  const shutdown = () => {
    handle.stop();
    process.exit(0);
  };
  process.on("SIGINT", shutdown);
  process.on("SIGTERM", shutdown);
}
