import { mkdirSync, renameSync, writeFileSync } from "node:fs";
import { dirname } from "node:path";

const DEFAULT_REFRESH_INTERVAL_MS = 40 * 60 * 1000; // 40 minutes (GitHub App tokens expire at 60m)

export interface RefreshTokenOptions {
  oidcRequestUrl: string;
  oidcRequestToken: string;
  appUrl: string;
  tokenFile: string;
  audience?: string;
}

export function writeTokenAtomic(tokenFile: string, token: string): void {
  mkdirSync(dirname(tokenFile), { recursive: true });
  const tmp = `${tokenFile}.${process.pid}.tmp`;
  writeFileSync(tmp, token, { mode: 0o600 });
  renameSync(tmp, tokenFile);
}

export async function mintInstallationToken(opts: RefreshTokenOptions): Promise<string> {
  const audience = opts.audience || "zzzzops-app";
  const sep = opts.oidcRequestUrl.includes("?") ? "&" : "?";
  const oidcRes = await fetch(`${opts.oidcRequestUrl}${sep}audience=${encodeURIComponent(audience)}`, {
    headers: { Authorization: `bearer ${opts.oidcRequestToken}` },
    signal: AbortSignal.timeout(30_000),
  });
  if (!oidcRes.ok) {
    throw new Error(`OIDC token request failed (${oidcRes.status}): ${await oidcRes.text()}`);
  }
  const oidcJson = (await oidcRes.json()) as { value?: string };
  if (!oidcJson.value) {
    throw new Error("OIDC response missing value");
  }

  const appBase = opts.appUrl.replace(/\/+$/, "");
  const tokenRes = await fetch(`${appBase}/token`, {
    method: "POST",
    headers: { Authorization: `Bearer ${oidcJson.value}` },
    signal: AbortSignal.timeout(30_000),
  });
  if (!tokenRes.ok) {
    throw new Error(`zzzzops-app /token failed (${tokenRes.status}): ${await tokenRes.text()}`);
  }
  const tokenJson = (await tokenRes.json()) as { token?: string };
  if (!tokenJson.token) {
    throw new Error("zzzzops-app /token response missing token");
  }
  return tokenJson.token;
}

export async function refreshOnce(opts: RefreshTokenOptions): Promise<string> {
  let lastErr: unknown;
  for (let attempt = 0; attempt < 3; attempt++) {
    try {
      const token = await mintInstallationToken(opts);
      writeTokenAtomic(opts.tokenFile, token);
      return token;
    } catch (err) {
      lastErr = err;
      await Bun.sleep(1000 * 2 ** attempt);
    }
  }
  throw lastErr ?? new Error("Failed to refresh GitHub installation token");
}

async function main() {
  const oidcRequestUrl = (process.env.ACTIONS_ID_TOKEN_REQUEST_URL || "").trim();
  const oidcRequestToken = (process.env.ACTIONS_ID_TOKEN_REQUEST_TOKEN || "").trim();
  const appUrl = (process.env.INPUT_APP_URL || "https://zzzzops-app.fly.dev").trim();
  const tokenFile = (process.env.ZZZOPS_GH_TOKEN_FILE || "").trim();
  const intervalMs = Math.max(
    60_000,
    Number.parseInt(process.env.ZZZOPS_GH_TOKEN_REFRESH_MS || String(DEFAULT_REFRESH_INTERVAL_MS), 10) ||
      DEFAULT_REFRESH_INTERVAL_MS,
  );

  if (!oidcRequestUrl || !oidcRequestToken || !tokenFile) {
    throw new Error("ACTIONS_ID_TOKEN_REQUEST_URL, ACTIONS_ID_TOKEN_REQUEST_TOKEN, and ZZZOPS_GH_TOKEN_FILE are required");
  }

  const opts: RefreshTokenOptions = {
    oidcRequestUrl,
    oidcRequestToken,
    appUrl,
    tokenFile,
  };

  // Mint initial token immediately.
  await refreshOnce(opts);

  // Keep refreshing before the 60-minute GitHub App token expiry.
  const timer = setInterval(() => {
    refreshOnce(opts).catch((err) => {
      console.error("gh-token-refresher: refresh failed:", err instanceof Error ? err.message : String(err));
    });
  }, intervalMs);

  const shutdown = () => {
    clearInterval(timer);
    process.exit(0);
  };
  process.on("SIGINT", shutdown);
  process.on("SIGTERM", shutdown);
}

if (import.meta.main) {
  main().catch((err) => {
    console.error(err instanceof Error ? err.message : String(err));
    process.exit(1);
  });
}
