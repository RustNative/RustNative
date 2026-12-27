-- The actors' tables in format 1, frozen: actor `a` has counted to 41, and
-- its alarm, set for 1000 ms, was not handled once and waits until 3000 ms.
CREATE TABLE _actor_storage (
    actor TEXT NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL, PRIMARY KEY (actor, key)
);
CREATE TABLE _actor_alarms (
    actor TEXT PRIMARY KEY, at INTEGER NOT NULL, lease_until INTEGER NOT NULL DEFAULT 0,
    lease TEXT, failures INTEGER NOT NULL DEFAULT 0
);
INSERT INTO _actor_storage (actor, key, value) VALUES ('a', 'count', '41');
INSERT INTO _actor_alarms (actor, at, lease_until, lease, failures) VALUES ('a', 1000, 3000, NULL, 1);
CREATE TABLE _formats (name TEXT PRIMARY KEY NOT NULL, format INTEGER NOT NULL);
INSERT INTO _formats (name, format) VALUES ('actors', 1);
