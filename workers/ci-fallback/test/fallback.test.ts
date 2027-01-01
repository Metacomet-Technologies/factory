import assert from "node:assert/strict";
import { createVerify, generateKeyPairSync } from "node:crypto";
import { test } from "node:test";
import { initialState, status, tick, type GitHub, type Runner, type State } from "../src/fallback.ts";
import { appJwt } from "../src/github.ts";

const REPOS = ["alpha", "beta", "gamma"];

// GitHub with an editable runner list and variables, recording every write.
function fake(vars: Record<string, string | null>) {
  const gh = {
    runners: [] as Runner[],
    runnersError: null as Error | null,
    failWrites: new Set<string>(),
    writes: [] as string[],
    vars,
    client: {
      async runners() {
        if (gh.runnersError) throw gh.runnersError;
        return gh.runners;
      },
      async getVariable(repo: string) {
        return gh.vars[repo] ?? null;
      },
      async setVariable(repo: string, value: string) {
        if (gh.failWrites.has(repo)) throw new Error("GitHub 403: Resource not accessible by integration");
        gh.writes.push(`${repo}=${value}`);
        gh.vars[repo] = value;
      },
    } satisfies GitHub,
  };
  return gh;
}

const slot = (n: number, status: string): Runner =>
  ({ name: `factory-linux-s${n}-1767300000`, status, labels: ["self-hosted", "Linux", "X64", "factory-linux"] });
const down = [slot(1, "offline"), slot(2, "offline"), slot(3, "offline"), slot(4, "offline")];
// Three ephemeral slots re-registering between jobs, one picking up work.
const oneUp = [slot(1, "offline"), slot(2, "online"), slot(3, "offline"), slot(4, "offline")];

let minute = 0;
async function step(state: State | null, gh: ReturnType<typeof fake>, runners: Runner[], dryRun = false) {
  gh.runners = runners;
  minute += 5;
  return tick(state, gh.client, { repos: REPOS, dryRun, log: () => {} }, new Date(Date.UTC(2027, 0, 1, 0, minute)));
}

test("flips to hosted only after two offline checks, and counts any online slot", async () => {
  const gh = fake({ alpha: "factory-linux", beta: "factory-linux", gamma: "factory-linux" });
  let s = await step(null, gh, down);
  assert.equal(s.mode, "self-hosted");
  s = await step(s, gh, oneUp); // a blip resets the count
  s = await step(s, gh, down);
  assert.equal(s.mode, "self-hosted");
  assert.deepEqual(gh.writes, []);
  // Runners of other labels never count as factory-linux.
  s = await step(s, gh, [...down, { name: "factory-mac-1", status: "online", labels: ["self-hosted", "macOS"] }]);
  assert.equal(s.mode, "hosted");
  assert.deepEqual(gh.writes, ["alpha=ubuntu-latest", "beta=ubuntu-latest", "gamma=ubuntu-latest"]);
  assert.equal(s.last_flip_to, "hosted");
});

test("returns to factory-linux only after two online checks, restoring only what it changed", async () => {
  // beta was already hosted by choice and gamma carries a human value: neither is the Worker's to change.
  const gh = fake({ alpha: "factory-linux", beta: "ubuntu-latest", gamma: "ubuntu-22.04" });
  let s = await step(null, gh, down);
  s = await step(s, gh, down);
  assert.equal(s.mode, "hosted");
  assert.deepEqual(gh.writes, ["alpha=ubuntu-latest"]);
  assert.equal(s.repos.gamma.note, 'left alone: LINUX_RUNNER is "ubuntu-22.04"');
  assert.equal(status(s, false).repos.left_alone, 1);

  s = await step(s, gh, oneUp);
  assert.equal(s.mode, "hosted");
  s = await step(s, gh, oneUp);
  assert.equal(s.mode, "self-hosted");
  assert.deepEqual(gh.writes, ["alpha=ubuntu-latest", "alpha=factory-linux"]);
  assert.deepEqual(gh.vars, { alpha: "factory-linux", beta: "ubuntu-latest", gamma: "ubuntu-22.04" });
});

test("a value a person sets while hosted survives the return", async () => {
  const gh = fake({ alpha: "factory-linux", beta: "factory-linux", gamma: "factory-linux" });
  let s = await step(null, gh, down);
  s = await step(s, gh, down);
  gh.vars.beta = "ubuntu-24.04-arm";
  delete gh.vars.gamma; // variable removed
  s = await step(s, gh, oneUp);
  s = await step(s, gh, oneUp);
  assert.equal(s.mode, "self-hosted");
  assert.deepEqual(gh.vars, { alpha: "factory-linux", beta: "ubuntu-24.04-arm" });
  assert.equal(s.repos.gamma.note, "left alone: LINUX_RUNNER is unset");
  assert.equal(gh.writes.filter((w) => w.endsWith("factory-linux")).length, 1);
});

test("steady ticks write nothing and a failed write retries only that repository", async () => {
  const gh = fake({ alpha: "factory-linux", beta: "factory-linux", gamma: "factory-linux" });
  gh.failWrites.add("beta");
  let s = await step(null, gh, down);
  s = await step(s, gh, down);
  assert.deepEqual(gh.writes, ["alpha=ubuntu-latest", "gamma=ubuntu-latest"]);
  assert.equal(s.repos.beta.pending, true);
  assert.equal(status(s, false).fallback_active, true);
  gh.failWrites.clear();
  s = await step(s, gh, down);
  s = await step(s, gh, down);
  assert.deepEqual(gh.writes, ["alpha=ubuntu-latest", "gamma=ubuntu-latest", "beta=ubuntu-latest"]);
  assert.equal(status(s, false).repos.pending, 0);
  // Back online for good: one restore each, then quiet.
  for (let i = 0; i < 4; i++) s = await step(s, gh, oneUp);
  assert.equal(gh.writes.length, 6);
});

test("a failed runner check counts neither way", async () => {
  const gh = fake({ alpha: "factory-linux", beta: "factory-linux", gamma: "factory-linux" });
  let s = await step(null, gh, down);
  gh.runnersError = new Error("GitHub 502: Bad Gateway");
  s = await step(s, gh, down);
  assert.equal(s.offline_streak, 1);
  assert.equal(s.last_check?.error, "GitHub 502: Bad Gateway");
  gh.runnersError = null;
  s = await step(s, gh, down);
  assert.equal(s.mode, "hosted");
});

test("dry-run walks the same states without writing", async () => {
  const gh = fake({ alpha: "factory-linux", beta: "ubuntu-22.04", gamma: "factory-linux" });
  let s = await step(null, gh, down, true);
  s = await step(s, gh, down, true);
  assert.equal(s.mode, "hosted");
  assert.equal(s.repos.alpha.note, "would set factory-linux -> ubuntu-latest");
  assert.equal(status(s, true).fallback_active, false);
  s = await step(s, gh, oneUp, true);
  s = await step(s, gh, oneUp, true);
  assert.equal(s.mode, "self-hosted");
  assert.deepEqual(gh.writes, []);
});

test("a repository added to the list while hosted is switched; one dropped is forgotten", async () => {
  const gh = fake({ alpha: "factory-linux", beta: "factory-linux", gamma: "factory-linux", delta: "factory-linux" });
  let s = await step(null, gh, down);
  s = await step(s, gh, down);
  s = await tick(s, gh.client, { repos: ["alpha", "delta"], dryRun: false, log: () => {} }, new Date());
  assert.deepEqual(Object.keys(s.repos), ["alpha", "delta"]);
  assert.equal(gh.vars.delta, "ubuntu-latest");
  assert.deepEqual(initialState().repos, {});
});

test("signs an App JWT GitHub accepts from a PKCS#1 key", async () => {
  const { privateKey, publicKey } = generateKeyPairSync("rsa", { modulusLength: 2048 });
  const pem = privateKey.export({ type: "pkcs1", format: "pem" }).toString();
  assert.match(pem, /BEGIN RSA PRIVATE KEY/);
  const jwt = await appJwt("6461194", pem, Date.UTC(2027, 0, 1) + 999);
  const [header, payload, signature] = jwt.split(".");
  const verify = createVerify("RSA-SHA256");
  verify.update(`${header}.${payload}`);
  assert.ok(verify.verify(publicKey, Buffer.from(signature, "base64url")));
  const claims = JSON.parse(Buffer.from(payload, "base64url").toString());
  assert.deepEqual(claims, { iat: 1798761540, exp: 1798762140, iss: "6461194" });
  assert.deepEqual(JSON.parse(Buffer.from(header, "base64url").toString()), { alg: "RS256", typ: "JWT" });
});
