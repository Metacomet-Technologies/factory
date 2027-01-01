// GitHub as the factory-runners App installation: a short-lived RS256 JWT buys
// an installation token per tick, used for the org runner list and LINUX_RUNNER.

import type { GitHub, Runner } from "./fallback.ts";

const API = "https://api.github.com";
const VARIABLE = "LINUX_RUNNER";

export interface AppClient extends GitHub {
  // The installation token's permissions, once a call has minted it.
  permissions: Record<string, string> | null;
}

export function appClient(org: string, appId: string, installationId: string, pem: string): AppClient {
  let token: Promise<string> | null = null;
  const client: AppClient = {
    permissions: null,
    async runners() {
      const runners: Runner[] = [];
      for (let page = 1; ; page++) {
        const body = await json(await call("GET", `/orgs/${org}/actions/runners?per_page=100&page=${page}`));
        const batch = body.runners as { name: string; status: string; labels: { name: string }[] }[];
        runners.push(...batch.map((r) => ({ name: r.name, status: r.status, labels: r.labels.map((l) => l.name) })));
        if (batch.length < 100) return runners;
      }
    },
    async getVariable(repo) {
      const res = await call("GET", `/repos/${org}/${repo}/actions/variables/${VARIABLE}`);
      if (res.status === 404) return null;
      return (await json(res)).value as string;
    },
    async setVariable(repo, value) {
      await json(await call("PATCH", `/repos/${org}/${repo}/actions/variables/${VARIABLE}`, { name: VARIABLE, value }));
    },
  };

  async function call(method: string, path: string, body?: unknown): Promise<Response> {
    token ??= installationToken();
    return request(method, path, await token, body);
  }

  async function installationToken(): Promise<string> {
    const jwt = await appJwt(appId, pem, Date.now());
    const res = await request("POST", `/app/installations/${installationId}/access_tokens`, jwt);
    const body = await json(res);
    client.permissions = body.permissions ?? null;
    return body.token as string;
  }

  return client;
}

async function request(method: string, path: string, bearer: string, body?: unknown): Promise<Response> {
  return fetch(API + path, {
    method,
    headers: {
      authorization: `Bearer ${bearer}`,
      accept: "application/vnd.github+json",
      "x-github-api-version": "2022-11-28",
      "user-agent": "factory-ci-fallback",
      ...(body === undefined ? {} : { "content-type": "application/json" }),
    },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
}

// Parses a successful answer; anything else throws with GitHub's status and message.
async function json(res: Response): Promise<any> {
  const text = await res.text();
  if (!res.ok) {
    let detail = text.slice(0, 200);
    try {
      detail = JSON.parse(text).message ?? detail;
    } catch {}
    throw new Error(`GitHub ${res.status}: ${detail}`);
  }
  return text ? JSON.parse(text) : null;
}

export async function appJwt(appId: string, pem: string, nowMs: number): Promise<string> {
  const now = Math.floor(nowMs / 1000);
  const encode = (value: object) => base64url(new TextEncoder().encode(JSON.stringify(value)));
  // Backdated a minute for clock drift; GitHub rejects lifetimes over 10 minutes.
  const unsigned = `${encode({ alg: "RS256", typ: "JWT" })}.${encode({ iat: now - 60, exp: now + 540, iss: appId })}`;
  const key = await crypto.subtle.importKey("pkcs8", pkcs8(pem), { name: "RSASSA-PKCS1-v1_5", hash: "SHA-256" },
                                            false, ["sign"]);
  const signature = await crypto.subtle.sign("RSASSA-PKCS1-v1_5", key, new TextEncoder().encode(unsigned));
  return `${unsigned}.${base64url(new Uint8Array(signature))}`;
}

// WebCrypto imports only PKCS#8. GitHub hands out PKCS#1 ("BEGIN RSA PRIVATE KEY"),
// so wrap it: SEQUENCE { INTEGER 0, SEQUENCE { rsaEncryption OID, NULL }, OCTET STRING key }.
function pkcs8(pem: string): Uint8Array {
  const der = Uint8Array.from(atob(pem.replace(/-----[^-]+-----|\s/g, "")), (c) => c.charCodeAt(0));
  if (!pem.includes("BEGIN RSA PRIVATE KEY")) return der;
  const rsaAlgorithm = [0x30, 0x0d, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01, 0x05, 0x00];
  const body = [0x02, 0x01, 0x00, ...rsaAlgorithm, 0x04, ...derLength(der.length), ...der];
  return Uint8Array.from([0x30, ...derLength(body.length), ...body]);
}

function derLength(n: number): number[] {
  if (n < 0x80) return [n];
  const bytes: number[] = [];
  for (; n > 0; n >>= 8) bytes.unshift(n & 0xff);
  return [0x80 | bytes.length, ...bytes];
}

function base64url(bytes: Uint8Array): string {
  return btoa(String.fromCharCode(...bytes)).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}
