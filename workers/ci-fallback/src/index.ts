// factory-ci-fallback: every 5 minutes, move the managed repositories' Linux jobs to
// GitHub-hosted runners while factory-gpu's factory-linux runners are offline, and
// back when they return. See docs/ci-fallback.md.

import { status, tick, type State } from "./fallback.ts";
import { appClient } from "./github.ts";

interface KV {
  get(key: string, type: "json"): Promise<unknown>;
  put(key: string, value: string): Promise<void>;
}

interface Env {
  STATE: KV;
  DRY_RUN: string;
  MANAGED_REPOS: string[];
  GITHUB_ORG: string;
  GITHUB_APP_ID: string;
  GITHUB_INSTALLATION_ID: string;
  GITHUB_APP_PRIVATE_KEY?: string;
}

// Anything but the exact string "false" keeps the Worker from writing to GitHub.
const dryRun = (env: Env) => env.DRY_RUN !== "false";
// Dry-run keeps its own simulated state, so going live starts clean.
const stateKey = (env: Env) => (dryRun(env) ? "state:dry-run" : "state:live");

async function run(env: Env): Promise<void> {
  const prev = (await env.STATE.get(stateKey(env), "json")) as State | null;
  const repos = env.MANAGED_REPOS;
  if (!Array.isArray(repos) || !repos.every((r) => typeof r === "string" && /^[A-Za-z0-9._-]+$/.test(r))) {
    throw new Error("MANAGED_REPOS must be a list of repository names");
  }
  const pem = env.GITHUB_APP_PRIVATE_KEY;
  const gh = pem
    ? appClient(env.GITHUB_ORG, env.GITHUB_APP_ID, env.GITHUB_INSTALLATION_ID, pem)
    : missingKey();
  const state = await tick(prev, gh, { repos, dryRun: dryRun(env), log: (line) => console.log(line) }, new Date());
  if ("permissions" in gh && gh.permissions) state.app_permissions = gh.permissions;
  await env.STATE.put(stateKey(env), JSON.stringify(state));
}

// Without the App key every GitHub call fails, so checks count neither way.
function missingKey() {
  const fail = async (): Promise<never> => {
    throw new Error("GITHUB_APP_PRIVATE_KEY secret is not set");
  };
  return { runners: fail, getVariable: fail, setVariable: fail };
}

export default {
  async scheduled(_event: unknown, env: Env, ctx: { waitUntil(p: Promise<unknown>): void }) {
    ctx.waitUntil(run(env));
  },

  async fetch(request: Request, env: Env): Promise<Response> {
    const url = new URL(request.url);
    if (request.method !== "GET" || url.pathname !== "/status") return new Response("Not found\n", { status: 404 });
    const state = (await env.STATE.get(stateKey(env), "json")) as State | null;
    return Response.json(status(state, dryRun(env)), { headers: { "cache-control": "no-store" } });
  },
};
