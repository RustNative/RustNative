-- A version 2 journal (leases, crash and retry counts, retention, and
-- journaled failures), frozen: execution `order-2` of `fixture` reserved 7
-- items and slept until 1000 ms; a runner that died held its lease until
-- 1500 ms; it is due, and its next step has not run.
CREATE TABLE _workflows (
    id TEXT PRIMARY KEY, kind TEXT NOT NULL, input TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'running', output TEXT, wake_at INTEGER NOT NULL DEFAULT 0,
    lease TEXT, lease_until INTEGER NOT NULL DEFAULT 0, crashes INTEGER NOT NULL DEFAULT 0,
    retries INTEGER NOT NULL DEFAULT 0, last_error TEXT, finished_at INTEGER
);
CREATE TABLE _workflow_steps (
    workflow TEXT NOT NULL, position INTEGER NOT NULL, name TEXT NOT NULL, result TEXT NOT NULL,
    ok INTEGER NOT NULL DEFAULT 1,
    PRIMARY KEY (workflow, position)
);
CREATE TABLE _workflow_signals (workflow TEXT NOT NULL, name TEXT NOT NULL, payload TEXT NOT NULL);
CREATE TABLE _workflow_versions (
    workflow TEXT NOT NULL, change TEXT NOT NULL, version INTEGER NOT NULL, PRIMARY KEY (workflow, change)
);
CREATE INDEX _workflows_due ON _workflows (wake_at) WHERE status IN ('running', 'compensating');
CREATE INDEX _workflows_finished ON _workflows (finished_at) WHERE status IN ('completed', 'failed');
CREATE INDEX _workflow_signals_by ON _workflow_signals (workflow, name);
INSERT INTO _workflows (id, kind, input, status, output, wake_at, lease, lease_until, crashes, retries, last_error, finished_at)
    VALUES ('order-2', 'fixture', 'null', 'running', NULL, 1000, 'runner-gone', 1500, 1, 0, NULL, NULL);
INSERT INTO _workflow_steps (workflow, position, name, result, ok) VALUES ('order-2', 1, 'reserve', '7', 1);
INSERT INTO _workflow_steps (workflow, position, name, result, ok) VALUES ('order-2', 2, 'sleep', '1000', 1);
