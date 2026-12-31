-- GitHub Actions CI history for /v1/ci (ci.db, owned by factory-api; not requests.db).
-- Jobs as the CI collector last saw them; 400 days, deleted in bounded batches by
-- completed_ms (jobs never completed age out by created_ms).
CREATE TABLE ci_jobs (
    id INTEGER PRIMARY KEY CHECK(id > 0),
    run_id INTEGER NOT NULL CHECK(run_id > 0),
    repo TEXT NOT NULL CHECK(repo <> ''),
    workflow TEXT,
    name TEXT,
    status TEXT NOT NULL CHECK(status <> ''),
    conclusion TEXT,
    labels TEXT NOT NULL CHECK(json_valid(labels) AND json_type(labels) = 'array'),
    runner_name TEXT,
    runner_group TEXT,
    runner_kind TEXT NOT NULL CHECK(runner_kind IN ('self_hosted','github_hosted','blacksmith','unknown')),
    local_runner TEXT,
    created_ms INTEGER CHECK(created_ms >= 0),
    started_ms INTEGER CHECK(started_ms >= 0),
    completed_ms INTEGER CHECK(completed_ms >= 0),
    url TEXT,
    seen_ms INTEGER NOT NULL CHECK(seen_ms >= 0)
) STRICT;
CREATE INDEX ci_jobs_completed ON ci_jobs(completed_ms);
CREATE INDEX ci_jobs_started ON ci_jobs(started_ms);
CREATE INDEX ci_jobs_created ON ci_jobs(created_ms);
-- One row per published snapshot (about every 60 s); 30 days.
CREATE TABLE ci_samples (
    ts_ms INTEGER PRIMARY KEY CHECK(ts_ms >= 0),
    runners_online INTEGER NOT NULL CHECK(runners_online >= 0),
    runners_busy INTEGER NOT NULL CHECK(runners_busy BETWEEN 0 AND runners_online),
    queued INTEGER NOT NULL CHECK(queued >= 0),
    in_progress INTEGER NOT NULL CHECK(in_progress >= 0),
    stuck INTEGER NOT NULL CHECK(stuck BETWEEN 0 AND queued),
    no_runner INTEGER NOT NULL CHECK(no_runner BETWEEN 0 AND queued)
) STRICT;
