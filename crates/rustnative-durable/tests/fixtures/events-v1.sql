-- The event tables in format 1, frozen: `waits` was tried once by a runner
-- that died and is due again, `seen` is done, and `lost` is a dead letter.
CREATE TABLE _events (
    id TEXT PRIMARY KEY, envelope TEXT NOT NULL, attempts INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL DEFAULT 'ready', next_at INTEGER NOT NULL DEFAULT 0, last_error TEXT,
    lease TEXT, finished_at INTEGER
);
CREATE TABLE _dead_letters (id TEXT PRIMARY KEY, envelope TEXT NOT NULL, error TEXT NOT NULL);
CREATE INDEX _events_due ON _events (next_at) WHERE status = 'ready';
CREATE INDEX _events_finished ON _events (finished_at) WHERE status IN ('done', 'dead');
INSERT INTO _events (id, envelope, attempts, status, next_at, last_error, lease, finished_at) VALUES
    ('waits', '{"id":"waits","source":"shop","kind":"order.placed","time":1000,"data":{"order":7},"attempt":1}', 1, 'ready', 1500, NULL, 'runner-gone', NULL),
    ('seen', '{"id":"seen","source":"shop","kind":"order.placed","time":1000,"data":{"order":6},"attempt":1}', 1, 'done', 0, NULL, NULL, 1200),
    ('lost', '{"id":"lost","source":"shop","kind":"order.placed","time":1000,"data":{"order":5},"attempt":1}', 3, 'dead', 0, 'refused', NULL, 1300);
INSERT INTO _dead_letters (id, envelope, error) VALUES
    ('lost', '{"id":"lost","source":"shop","kind":"order.placed","time":1000,"data":{"order":5},"attempt":3}', 'refused');
CREATE TABLE _formats (name TEXT PRIMARY KEY NOT NULL, format INTEGER NOT NULL);
INSERT INTO _formats (name, format) VALUES ('events', 1);
