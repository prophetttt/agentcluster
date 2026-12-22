CREATE TABLE codex_turns (
    run_id TEXT PRIMARY KEY REFERENCES task_runs(run_id),
    status TEXT NOT NULL CHECK(status IN ('running','succeeded','failed','cancelled','expired','interrupted')),
    output TEXT,
    error TEXT,
    started_at INTEGER NOT NULL DEFAULT (unixepoch()),
    finished_at INTEGER
);
