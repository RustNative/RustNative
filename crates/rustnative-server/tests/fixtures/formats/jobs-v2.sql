-- The job queue and the migrations table as this version writes them
-- (`_jobs` version 2: with `lease` and `finished_at`), frozen
-- (`docs/formats.md`). A queued job, one done, one whose worker died
-- (running, its lease expired at 1500), an old schedule row, and one
-- applied migration.
CREATE TABLE _jobs (
    id INTEGER PRIMARY KEY,
    kind TEXT NOT NULL,
    payload TEXT NOT NULL,
    idempotency_key TEXT UNIQUE,
    attempts INTEGER NOT NULL DEFAULT 0,
    max_attempts INTEGER NOT NULL,
    run_at INTEGER NOT NULL,
    status TEXT NOT NULL DEFAULT 'queued',
    last_error TEXT,
    lease TEXT,
    finished_at INTEGER
);
CREATE TABLE _job_schedules (name TEXT PRIMARY KEY, next INTEGER NOT NULL);
CREATE INDEX _jobs_due ON _jobs (run_at, id) WHERE status IN ('queued', 'running');
CREATE INDEX _jobs_finished ON _jobs (finished_at) WHERE status = 'done';
CREATE TABLE _migrations (name TEXT PRIMARY KEY NOT NULL, applied_at INTEGER NOT NULL);
INSERT INTO _jobs (id, kind, payload, idempotency_key, attempts, max_attempts, run_at, status, last_error, lease, finished_at)
VALUES
    (1, 'mail', '{"to":"ada@example.com"}', 'welcome-ada', 0, 3, 0, 'queued', NULL, NULL, NULL),
    (2, 'mail', '{"to":"grace@example.com"}', NULL, 1, 3, 900, 'done', NULL, NULL, 950),
    (3, 'mail', '{"to":"alan@example.com"}', NULL, 1, 3, 1500, 'running', NULL, 'a-worker-that-died', NULL);
INSERT INTO _job_schedules (name, next) VALUES ('mail */5 * * * * UTC 1c9a', 1800);
INSERT INTO _migrations (name, applied_at) VALUES ('0001_create_notes', 1700000000);
CREATE TABLE notes (id INTEGER PRIMARY KEY, text TEXT NOT NULL);
