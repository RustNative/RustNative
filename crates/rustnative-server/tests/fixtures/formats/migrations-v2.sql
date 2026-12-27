-- The migrations table as this version writes it (version 2: with
-- `checksum`, the SHA-256 of the `up` that ran), frozen
-- (`docs/formats.md`). One applied migration.
CREATE TABLE _formats (name TEXT PRIMARY KEY NOT NULL, format INTEGER NOT NULL);
INSERT INTO _formats (name, format) VALUES ('migrations', 2);
CREATE TABLE _migrations (name TEXT PRIMARY KEY NOT NULL, applied_at INTEGER NOT NULL, checksum TEXT);
INSERT INTO _migrations (name, applied_at, checksum) VALUES
    ('0001_create_notes', 1700000000, '5cd8a55dfc62369463fe309d3dc89cf767230c2c5a976c5bf8e7a8b851bee2ee');
CREATE TABLE notes (id INTEGER PRIMARY KEY);
