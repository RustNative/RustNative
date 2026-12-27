-- The live seals that instances had used up, format 1 (2026-12).
CREATE TABLE _live_seals (
    session TEXT PRIMARY KEY, floor INTEGER NOT NULL, expires INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX _live_seals_expires ON _live_seals (expires);
CREATE TABLE _formats (name TEXT PRIMARY KEY NOT NULL, format INTEGER NOT NULL);
INSERT INTO _formats VALUES ('live-seals', 1);
INSERT INTO _live_seals VALUES ('one', 8, 4102444800);
