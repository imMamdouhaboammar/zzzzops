import { afterEach, describe, expect, test } from "bun:test";
import { mkdtempSync, readFileSync, rmSync, statSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { refreshOnce } from "./gh-token-refresher.ts";

const servers: Array<{ stop: (closeActive?: boolean) => void }> = [];
const dirs: string[] = [];

afterEach(() => {
  for (const s of servers.splice(0)) s.stop(true);
  for (const d of dirs.splice(0)) rmSync(d, { recursive: true, force: true });
});

describe("gh-token-refresher", () => {
  test("mints_and_writes_0600_token_file_atomically", async () => {
    let mintedCount = 0;
    const oidcSrv = Bun.serve({
      hostname: "127.0.0.1",
      port: 0,
      fetch(req) {
        expect(req.headers.get("authorization")).toBe("bearer oidc-req-secret");
        expect(new URL(req.url).searchParams.get("audience")).toBe("zzzzops-app");
        return Response.json({ value: `jwt-${++mintedCount}` });
      },
    });
    const appSrv = Bun.serve({
      hostname: "127.0.0.1",
      port: 0,
      fetch(req) {
        expect(new URL(req.url).pathname).toBe("/token");
        const auth = req.headers.get("authorization");
        return Response.json({ token: `ghs_token_for_${auth}` });
      },
    });
    servers.push(oidcSrv, appSrv);

    const dir = mkdtempSync(join(tmpdir(), "zzzzops-gh-tok-"));
    dirs.push(dir);
    const tokenFile = join(dir, "token");

    const tok1 = await refreshOnce({
      oidcRequestUrl: `http://127.0.0.1:${oidcSrv.port}/oidc`,
      oidcRequestToken: "oidc-req-secret",
      appUrl: `http://127.0.0.1:${appSrv.port}`,
      tokenFile,
    });
    expect(tok1).toBe("ghs_token_for_Bearer jwt-1");
    expect(readFileSync(tokenFile, "utf8")).toBe(tok1);
    expect(statSync(tokenFile).mode & 0o777).toBe(0o600);

    const tok2 = await refreshOnce({
      oidcRequestUrl: `http://127.0.0.1:${oidcSrv.port}/oidc`,
      oidcRequestToken: "oidc-req-secret",
      appUrl: `http://127.0.0.1:${appSrv.port}`,
      tokenFile,
    });
    expect(tok2).toBe("ghs_token_for_Bearer jwt-2");
    expect(readFileSync(tokenFile, "utf8")).toBe(tok2);
  });
});
