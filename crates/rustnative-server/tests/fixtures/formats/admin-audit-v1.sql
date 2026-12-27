-- The admin surface's audit table as this version writes it, frozen
-- (`docs/formats.md`), with one record.
CREATE TABLE _formats (name TEXT PRIMARY KEY NOT NULL, format INTEGER NOT NULL);
INSERT INTO _formats (name, format) VALUES ('admin-audit', 1);
CREATE TABLE _admin_audit (id INTEGER PRIMARY KEY, at INTEGER NOT NULL, principal TEXT NOT NULL, action TEXT NOT NULL, table_name TEXT NOT NULL, row_id TEXT NOT NULL, columns TEXT NOT NULL);
INSERT INTO _admin_audit (id, at, principal, action, table_name, row_id, columns) VALUES
    (1, 1700000000, '{"admin":true}', 'update', 'notes', '7', 'title, stars');
CREATE TABLE notes (id INTEGER PRIMARY KEY, title TEXT NOT NULL, stars INTEGER);
