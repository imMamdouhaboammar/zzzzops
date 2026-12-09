export type ApiProtocol = "openai" | "anthropic";
export type AuthHeaderMode = "bearer" | "x-api-key";

export interface ProviderPreset {
  id: string;
  baseUrl: string;
  protocol: ApiProtocol;
  defaultModel: string;
  fallbackModel?: string;
  authHeader: AuthHeaderMode;
  extraHeaders?: Record<string, string>;
}

export interface ResolvedProviderConfig {
  provider: string;
  baseUrl: string;
  protocol: ApiProtocol;
  model: string;
  fallbackModel: string;
  authHeader: AuthHeaderMode;
  extraHeaders: Record<string, string>;
}

export const DEFAULT_PROVIDER_ID = "nvidia";
export const ANTHROPIC_API_VERSION = "2023-06-01";

export const PROVIDER_PRESETS: Record<string, ProviderPreset> = {
  nvidia: {
    id: "nvidia",
    baseUrl: "https://integrate.api.nvidia.com/v1",
    protocol: "openai",
    defaultModel: "nvidia/nemotron-3.5-super-vl-120b-a12b",
    fallbackModel: "nvidia/nemotron-3.5-lightning-30b-a3b",
    authHeader: "bearer",
  },
  openai: {
    id: "openai",
    baseUrl: "https://api.openai.com/v1",
    protocol: "openai",
    defaultModel: "gpt-5.3-codex",
    fallbackModel: "gpt-4.1",
    authHeader: "bearer",
  },
  anthropic: {
    id: "anthropic",
    baseUrl: "https://api.anthropic.com/v1",
    protocol: "anthropic",
    defaultModel: "claude-sonnet-4-5",
    fallbackModel: "claude-3-5-sonnet-latest",
    authHeader: "x-api-key",
    extraHeaders: {
      "anthropic-version": ANTHROPIC_API_VERSION,
    },
  },
  openrouter: {
    id: "openrouter",
    baseUrl: "https://openrouter.ai/api/v1",
    protocol: "openai",
    defaultModel: "anthropic/claude-sonnet-4.5",
    fallbackModel: "openai/gpt-4.1",
    authHeader: "bearer",
    extraHeaders: {
      "HTTP-Referer": "https://github.com/imMamdouhaboammar/zzzzops",
      "X-Title": "zzzzops",
    },
  },
  opencode: {
    id: "opencode",
    baseUrl: "https://opencode.ai/zen/v1",
    protocol: "openai",
    defaultModel: "claude-sonnet-4-5",
    authHeader: "bearer",
  },
  minimax: {
    id: "minimax",
    baseUrl: "https://api.minimax.io/v1",
    protocol: "openai",
    defaultModel: "MiniMax-M2.5",
    authHeader: "bearer",
  },
  kimi: {
    id: "kimi",
    baseUrl: "https://api.moonshot.ai/v1",
    protocol: "openai",
    defaultModel: "kimi-k2.5",
    authHeader: "bearer",
  },
  deepseek: {
    id: "deepseek",
    baseUrl: "https://api.deepseek.com/v1",
    protocol: "openai",
    defaultModel: "deepseek-chat",
    authHeader: "bearer",
  },
  gemini: {
    id: "gemini",
    baseUrl: "https://generativelanguage.googleapis.com/v1beta/openai",
    protocol: "openai",
    defaultModel: "gemini-2.5-pro",
    fallbackModel: "gemini-2.5-flash",
    authHeader: "bearer",
  },
  groq: {
    id: "groq",
    baseUrl: "https://api.groq.com/openai/v1",
    protocol: "openai",
    defaultModel: "llama-3.3-70b-versatile",
    authHeader: "bearer",
  },
  together: {
    id: "together",
    baseUrl: "https://api.together.xyz/v1",
    protocol: "openai",
    defaultModel: "Qwen/Qwen2.5-Coder-32B-Instruct",
    authHeader: "bearer",
  },
  xai: {
    id: "xai",
    baseUrl: "https://api.x.ai/v1",
    protocol: "openai",
    defaultModel: "grok-3",
    authHeader: "bearer",
  },
};

const PROVIDER_ALIASES: Record<string, string> = {
  codex: "openai",
  "openai-codex": "openai",
  claude: "anthropic",
  moonshot: "kimi",
  "kimi-code": "kimi",
  google: "gemini",
  "google-gemini": "gemini",
  grok: "xai",
  "nvidia-nim": "nvidia",
  "nvidia-build": "nvidia",
};

export function normalizeProviderName(raw?: string): string {
  const cleaned = (raw || "").trim().toLowerCase();
  if (!cleaned) return DEFAULT_PROVIDER_ID;
  return PROVIDER_ALIASES[cleaned] || cleaned;
}

export interface ResolveProviderInput {
  provider?: string;
  baseUrl?: string;
  protocol?: string;
  model?: string;
  fallbackModel?: string;
}

function firstNonEmpty(...values: Array<string | undefined>): string {
  for (const v of values) {
    const trimmed = (v || "").trim();
    if (trimmed) return trimmed;
  }
  return "";
}

export function resolveProviderConfig(
  input: ResolveProviderInput = {},
): ResolvedProviderConfig {
  const provider = normalizeProviderName(
    firstNonEmpty(input.provider, process.env.ZZZOPS_AI_PROVIDER),
  );
  const preset = PROVIDER_PRESETS[provider];

  const rawProtocol = firstNonEmpty(
    input.protocol,
    process.env.ZZZOPS_AI_PROTOCOL,
    preset?.protocol,
    "openai",
  ).toLowerCase();
  const protocol: ApiProtocol = rawProtocol === "anthropic" ? "anthropic" : "openai";

  const rawBaseUrl = firstNonEmpty(
    input.baseUrl,
    process.env.ZZZOPS_AI_UPSTREAM_BASE_URL,
    process.env.NVIDIA_UPSTREAM_BASE_URL,
    preset?.baseUrl,
  ).replace(/\/+$/, "");

  if (!rawBaseUrl) {
    throw new Error(
      `Unknown AI provider '${provider}' without api-base-url. Supported presets: ${Object.keys(PROVIDER_PRESETS).join(", ")}, or pass provider=custom with api-base-url.`,
    );
  }

  const model = firstNonEmpty(
    input.model,
    process.env.ZZZOPS_AI_MODEL,
    process.env.NVIDIA_PARALLEL_MODEL,
    preset?.defaultModel,
  );

  const fallbackModel = firstNonEmpty(
    input.fallbackModel,
    process.env.ZZZOPS_AI_FALLBACK_MODEL,
    process.env.NVIDIA_PARALLEL_FALLBACK_MODEL,
    preset?.fallbackModel,
  );

  const authHeader: AuthHeaderMode =
    protocol === "anthropic" ? "x-api-key" : preset?.authHeader ?? "bearer";

  const extraHeaders: Record<string, string> = {
    ...(preset?.extraHeaders ?? {}),
  };
  if (protocol === "anthropic" && !extraHeaders["anthropic-version"]) {
    extraHeaders["anthropic-version"] = ANTHROPIC_API_VERSION;
  }

  return {
    provider,
    baseUrl: rawBaseUrl,
    protocol,
    model,
    fallbackModel,
    authHeader,
    extraHeaders,
  };
}
