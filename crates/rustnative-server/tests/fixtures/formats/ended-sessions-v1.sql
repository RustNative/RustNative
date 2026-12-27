-- The sessions that were ended before their cookies expire, format 1 (2026-12).
CREATE TABLE _ended_sessions (key TEXT PRIMARY KEY, until INTEGER NOT NULL) WITHOUT ROWID;
CREATE INDEX _ended_sessions_until ON _ended_sessions (until);
CREATE TABLE _formats (name TEXT PRIMARY KEY NOT NULL, format INTEGER NOT NULL);
INSERT INTO _formats VALUES ('ended-sessions', 1);
INSERT INTO _ended_sessions VALUES ('ada', 4102444800);
