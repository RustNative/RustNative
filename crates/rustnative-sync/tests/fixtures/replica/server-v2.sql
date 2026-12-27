-- What a `SyncServer` with a database had stored, format 2 (2026-12).
CREATE TABLE _sync_server (
    one INTEGER PRIMARY KEY CHECK (one = 1), epoch TEXT NOT NULL
);
CREATE TABLE _sync_collections (
    name TEXT PRIMARY KEY, shared INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE _sync_records (
    collection TEXT NOT NULL, shelf TEXT NOT NULL, id TEXT NOT NULL,
    sequence INTEGER NOT NULL, owner TEXT NOT NULL, change TEXT NOT NULL,
    PRIMARY KEY (collection, shelf, id)
);
CREATE UNIQUE INDEX _sync_records_by ON _sync_records (collection, shelf, sequence);
CREATE TABLE _formats (name TEXT PRIMARY KEY NOT NULL, format INTEGER NOT NULL);
INSERT INTO _formats VALUES ('sync', 2);
INSERT INTO _sync_server VALUES (1, '18446744073709551615');
INSERT INTO _sync_collections VALUES ('notes', 1);
INSERT INTO _sync_records VALUES
    ('notes', '', 'n0', 1, 'ada', '{"collection":"notes","id":"n0","value":null,"stamp":{"wall":1700000000000,"counter":0,"replica":1},"version":1,"base":0,"sequence":1}'),
    ('notes', '', 'n1', 3, 'ada', '{"collection":"notes","id":"n1","value":{"id":"n1","owner":"ada","text":"Buy milk"},"stamp":{"wall":1700000000500,"counter":1,"replica":1},"version":1,"base":2,"sequence":3}');
