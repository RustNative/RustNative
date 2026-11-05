-- A version 1 journal (before leases, journaled failures, and retention),
-- frozen: execution `order-1` of `fixture` reserved 7 items and slept
-- until 1000 ms; it is due, and its next step has not run.
CREATE TABLE _workflows (
    id TEXT PRIMARY KEY, kind TEXT NOT NULL, input TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'running', output TEXT, wake_at INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE _workflow_steps (
    workflow TEXT NOT NULL, position INTEGER NOT NULL, name TEXT NOT NULL, result TEXT NOT NULL,
    PRIMARY KEY (workflow, position)
);
CREATE TABLE _workflow_signals (workflow TEXT NOT NULL, name TEXT NOT NULL, payload TEXT NOT NULL);
CREATE TABLE _workflow_versions (
    workflow TEXT NOT NULL, change TEXT NOT NULL, version INTEGER NOT NULL, PRIMARY KEY (workflow, change)
);
INSERT INTO _workflows (id, kind, input, status, output, wake_at) VALUES ('order-1', 'fixture', 'null', 'running', NULL, 1000);
INSERT INTO _workflow_steps (workflow, position, name, result) VALUES ('order-1', 1, 'reserve', '7');
INSERT INTO _workflow_steps (workflow, position, name, result) VALUES ('order-1', 2, 'sleep', '1000');
