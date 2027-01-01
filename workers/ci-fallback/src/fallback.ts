// Decides from org runner checks whether the managed repositories send Linux jobs
// to factory-linux or to GitHub-hosted runners, and applies that to their
// LINUX_RUNNER variables. Kept free of Worker and fetch APIs so tests drive it directly.

export const LABEL = "factory-linux";
export const SELF_HOSTED = "factory-linux";
export const HOSTED = "ubuntu-latest";
// Consecutive checks (5 min apart) before flipping either way. Ephemeral runners
// drop offline between jobs, so one check with nothing online is not an outage.
export const CHECKS_TO_FLIP = 2;

export type Mode = "self-hosted" | "hosted";

export interface Runner {
  name: string;
  status: string;
  labels: string[];
}

export interface RepoState {
  // The value this Worker replaced with ubuntu-latest; put back when runners return.
  previous: string | null;
  // The current mode still has to settle this repository.
  pending: boolean;
  note: string;
  at: string;
}

export interface State {
  mode: Mode;
  online_streak: number;
  offline_streak: number;
  last_check_at: string | null;
  last_check: { online: number; total: number; error: string | null } | null;
  last_flip_at: string | null;
  last_flip_to: Mode | null;
  repos: Record<string, RepoState>;
  app_permissions: Record<string, string> | null;
}

export interface GitHub {
  runners(): Promise<Runner[]>;
  // The repository's LINUX_RUNNER value, or null when it is not set.
  getVariable(repo: string): Promise<string | null>;
  setVariable(repo: string, value: string): Promise<void>;
}

export interface Config {
  repos: string[];
  dryRun: boolean;
  log: (line: string) => void;
}

export function initialState(): State {
  return {
    mode: "self-hosted",
    online_streak: 0,
    offline_streak: 0,
    last_check_at: null,
    last_check: null,
    last_flip_at: null,
    last_flip_to: null,
    repos: {},
    app_permissions: null,
  };
}

export async function tick(prev: State | null, gh: GitHub, config: Config, now: Date): Promise<State> {
  const state: State = structuredClone(prev ?? initialState());
  const at = now.toISOString();
  const log = (line: string) => config.log(config.dryRun ? `[dry-run] ${line}` : line);
  state.last_check_at = at;

  // A failed read counts neither way: it says nothing about the runners.
  let runners: Runner[] | null = null;
  try {
    runners = await gh.runners();
  } catch (error) {
    state.last_check = { online: 0, total: 0, error: message(error) };
    log(`runner check failed, not counted: ${message(error)}`);
  }
  if (runners) {
    const ours = runners.filter((r) => r.labels.includes(LABEL));
    const online = ours.filter((r) => r.status === "online").length;
    state.last_check = { online, total: ours.length, error: null };
    if (online > 0) {
      state.online_streak += 1;
      state.offline_streak = 0;
    } else {
      state.offline_streak += 1;
      state.online_streak = 0;
    }
    log(`${online}/${ours.length} ${LABEL} runners online; online streak ${state.online_streak}, offline streak ${state.offline_streak}`);
    const flipTo: Mode | null =
      state.mode === "self-hosted" && state.offline_streak >= CHECKS_TO_FLIP ? "hosted"
      : state.mode === "hosted" && state.online_streak >= CHECKS_TO_FLIP ? "self-hosted"
      : null;
    if (flipTo) {
      state.mode = flipTo;
      state.last_flip_at = at;
      state.last_flip_to = flipTo;
      log(`mode -> ${flipTo}`);
      // Going hosted, every managed repo is a candidate; coming back, only the ones this Worker changed.
      for (const entry of Object.values(state.repos)) entry.pending = flipTo === "hosted" || entry.previous !== null;
    }
  }

  const repos: Record<string, RepoState> = {};
  for (const repo of config.repos) {
    repos[repo] = state.repos[repo] ?? { previous: null, pending: state.mode === "hosted", note: "", at };
  }
  state.repos = repos;
  for (const [repo, entry] of Object.entries(repos)) {
    if (entry.pending) await settle(repo, entry, state.mode, gh, config.dryRun, log, at);
  }
  return state;
}

// Moves one repository toward the mode. A read or write failure leaves it pending for the next tick.
async function settle(repo: string, entry: RepoState, mode: Mode, gh: GitHub, dryRun: boolean,
                      log: (line: string) => void, at: string): Promise<void> {
  const from = mode === "hosted" ? SELF_HOSTED : HOSTED;
  const to = mode === "hosted" ? HOSTED : (entry.previous ?? SELF_HOSTED);
  const finish = (note: string, previous: string | null) => {
    Object.assign(entry, { note, previous, pending: false, at });
    log(`${repo}: ${note}`);
  };
  let current: string | null;
  try {
    current = await gh.getVariable(repo);
  } catch (error) {
    Object.assign(entry, { note: `read failed, retrying next tick: ${message(error)}`, at });
    log(`${repo}: ${entry.note}`);
    return;
  }
  if (current === to) return finish(`already ${to}`, null);
  if (current !== from) {
    // A person chose something else (or removed the variable); theirs to keep.
    return finish(`left alone: LINUX_RUNNER is ${current === null ? "unset" : JSON.stringify(current)}`, null);
  }
  if (!dryRun) {
    try {
      await gh.setVariable(repo, to);
    } catch (error) {
      Object.assign(entry, { note: `write failed, retrying next tick: ${message(error)}`, at });
      log(`${repo}: ${entry.note}`);
      return;
    }
  }
  finish(`${dryRun ? "would set" : "set"} ${from} -> ${to}`, mode === "hosted" ? from : null);
}

// What /status serves: no credentials and no repository names.
export function status(state: State | null, dryRun: boolean) {
  const s = state ?? initialState();
  const repos = Object.values(s.repos);
  return {
    worker: "factory-ci-fallback",
    dry_run: dryRun,
    mode: s.mode,
    fallback_active: !dryRun && s.mode === "hosted",
    last_check_at: s.last_check_at,
    last_check: s.last_check,
    online_streak: s.online_streak,
    offline_streak: s.offline_streak,
    last_flip_at: s.last_flip_at,
    last_flip_to: s.last_flip_to,
    repos: {
      managed: repos.length,
      pending: repos.filter((r) => r.pending).length,
      switched_to_hosted: repos.filter((r) => r.previous !== null).length,
      left_alone: repos.filter((r) => r.note.startsWith("left alone")).length,
    },
    app_permissions: s.app_permissions,
  };
}

function message(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}
