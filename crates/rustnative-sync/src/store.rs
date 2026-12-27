//! Where a [`SyncServer`](crate::replica::SyncServer) keeps its records: in
//! memory, or in the server's database (the `server` feature).

use std::collections::BTreeMap;

use crate::replica::{Change, SyncError};

/// A record as the server holds it: its latest change and its owner.
#[derive(Clone)]
pub struct Stored {
    pub change: Change,
    pub owner: String,
}

/// Records that share ids and are numbered together: a collection, and the
/// owner's namespace in it under `Access::Owner` (empty otherwise). A
/// replica hears of no number outside the shelf it reads.
pub type Shelf = (String, String);

/// The records of every shelf.
pub trait Records {
    /// The record `id` on that shelf.
    fn get(&self, on: &Shelf, id: &str) -> Result<Option<Stored>, SyncError>;
    /// The highest sequence on that shelf, or 0. A deletion is a record too, so
    /// it never goes down.
    fn last(&self, on: &Shelf) -> Result<u64, SyncError>;
    /// The sequence of the newest record on that shelf, from `since` on, whose
    /// owner is `wanted`.
    fn newest(
        &self,
        on: &Shelf,
        since: u64,
        wanted: &dyn Fn(&str) -> bool,
    ) -> Result<Option<u64>, SyncError>;
    /// Shows `each` the records on that shelf past `since` whose owner is
    /// `wanted`, by sequence, until it answers `false`. The others are not
    /// decoded.
    fn after(
        &self,
        on: &Shelf,
        since: u64,
        wanted: &dyn Fn(&str) -> bool,
        each: &mut dyn FnMut(Stored) -> bool,
    ) -> Result<(), SyncError>;
    /// Keeps `stored`, in place of the record that has its id.
    fn put(&mut self, on: &Shelf, stored: Stored) -> Result<(), SyncError>;
}

/// The records in memory.
pub type Memory = BTreeMap<Shelf, Shelved>;

/// One shelf of [`Memory`].
#[derive(Default)]
pub struct Shelved {
    records: BTreeMap<String, Stored>,
    /// Ids by their record's sequence, so a pull reads only what is newer
    /// than its cursor.
    by_sequence: BTreeMap<u64, String>,
}

impl Records for Memory {
    fn get(&self, on: &Shelf, id: &str) -> Result<Option<Stored>, SyncError> {
        Ok(Self::get(self, on).and_then(|shelved| shelved.records.get(id)).cloned())
    }

    fn last(&self, on: &Shelf) -> Result<u64, SyncError> {
        let last = Self::get(self, on).and_then(|shelved| shelved.by_sequence.last_key_value());
        Ok(last.map_or(0, |(sequence, _)| *sequence))
    }

    fn newest(
        &self,
        on: &Shelf,
        since: u64,
        wanted: &dyn Fn(&str) -> bool,
    ) -> Result<Option<u64>, SyncError> {
        let Some(shelved) = Self::get(self, on) else { return Ok(None) };
        let is_wanted =
            |id: &String| shelved.records.get(id).is_some_and(|stored| wanted(&stored.owner));
        let mut newest_first = shelved.by_sequence.range(since..).rev();
        Ok(newest_first.find(|(_, id)| is_wanted(id)).map(|(sequence, _)| *sequence))
    }

    fn after(
        &self,
        on: &Shelf,
        since: u64,
        wanted: &dyn Fn(&str) -> bool,
        each: &mut dyn FnMut(Stored) -> bool,
    ) -> Result<(), SyncError> {
        if let Some(shelved) = Self::get(self, on) {
            let after = shelved.by_sequence.range(since.saturating_add(1)..);
            for stored in after.filter_map(|(_, id)| shelved.records.get(id)) {
                if wanted(&stored.owner) && !each(stored.clone()) {
                    break;
                }
            }
        }
        Ok(())
    }

    fn put(&mut self, on: &Shelf, stored: Stored) -> Result<(), SyncError> {
        let shelved = self.entry(on.clone()).or_default();
        let (id, sequence) = (stored.change.id.clone(), stored.change.sequence);
        if let Some(before) = shelved.records.insert(id.clone(), stored) {
            shelved.by_sequence.remove(&before.change.sequence);
        }
        shelved.by_sequence.insert(sequence, id);
        Ok(())
    }
}

/// The records in a database.
#[cfg(feature = "server")]
pub mod database {
    use rustnative_server::db::rusqlite::{
        Connection, OptionalExtension as _, TransactionBehavior, params,
    };
    use rustnative_server::db::{Db, DbError};

    use super::{Records, Shelf, Stored};
    use crate::replica::SyncError;

    /// The form of the tables, kept in `_sync_server`. Another one is
    /// refused.
    const FORMAT: i64 = 1;

    /// Makes the tables if they are missing, and answers the epoch of the
    /// records in them: `fresh`, for none yet. `collections` are those
    /// served, and whether their principals share one shelf.
    pub fn open(db: &Db, fresh: u64, collections: &[(&str, bool)]) -> Result<u64, DbError> {
        let mut connection = db.writer()?;
        // The write lock before the first read, as in a push: another server
        // may start on the file at the same moment.
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        transaction.execute_batch(
            "CREATE TABLE IF NOT EXISTS _sync_server (
                one INTEGER PRIMARY KEY CHECK (one = 1), format INTEGER NOT NULL, epoch TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS _sync_collections (
                name TEXT PRIMARY KEY, shared INTEGER NOT NULL
            ) WITHOUT ROWID;
            CREATE TABLE IF NOT EXISTS _sync_records (
                collection TEXT NOT NULL, shelf TEXT NOT NULL, id TEXT NOT NULL,
                sequence INTEGER NOT NULL, owner TEXT NOT NULL, change TEXT NOT NULL,
                PRIMARY KEY (collection, shelf, id)
            );
            CREATE UNIQUE INDEX IF NOT EXISTS _sync_records_by ON _sync_records (collection, shelf, sequence);",
        )?;
        transaction.execute(
            "INSERT OR IGNORE INTO _sync_server (one, format, epoch) VALUES (1, ?1, ?2)",
            params![FORMAT, fresh.to_string()],
        )?;
        let (format, epoch) =
            transaction.query_row("SELECT format, epoch FROM _sync_server", [], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })?;
        if format != FORMAT {
            return Err(DbError::Refused(format!(
                "the sync records are in format {format}, and this program reads {FORMAT}"
            )));
        }
        let epoch = epoch
            .parse()
            .map_err(|_| DbError::Refused("the sync records' epoch is not a number".to_owned()))?;
        for (name, shared) in collections {
            transaction.execute(
                "INSERT OR IGNORE INTO _sync_collections (name, shared) VALUES (?1, ?2)",
                params![name, shared],
            )?;
            let was: bool = transaction.query_row(
                "SELECT shared FROM _sync_collections WHERE name = ?1",
                [name],
                |row| row.get(0),
            )?;
            // Two people's records may have one id: which to keep is not
            // for this to say.
            if was != *shared {
                return Err(DbError::Refused(format!(
                    "collection {name:?} was stored {} Access::Owner; its records have to be \
                     moved by hand before it is served otherwise",
                    if was { "without" } else { "under" }
                )));
            }
        }
        transaction.commit()?;
        Ok(epoch)
    }

    /// Why a push or a pull was not answered. Nothing of it was stored, so
    /// to a replica it is a server that cannot be reached.
    pub fn failed(error: impl Into<DbError>) -> SyncError {
        SyncError::Unreachable(error.into().to_string())
    }

    /// The records, over a connection or an open transaction.
    pub struct Rows<'a>(pub &'a Connection);

    fn decode(change: &str, owner: String) -> Result<Stored, SyncError> {
        let change = serde_json::from_str(change)
            .map_err(|error| SyncError::Decode(rustnative_core::log::json_error(&error)))?;
        Ok(Stored { change, owner })
    }

    impl Records for Rows<'_> {
        fn get(&self, (collection, on): &Shelf, id: &str) -> Result<Option<Stored>, SyncError> {
            let row = self.0.query_row(
                "SELECT change, owner FROM _sync_records WHERE collection = ?1 AND shelf = ?2 AND id = ?3",
                [collection, on, id],
                |row| Ok((row.get::<_, String>(0)?, row.get(1)?)),
            );
            let row = row.optional().map_err(failed)?;
            row.map(|(change, owner)| decode(&change, owner)).transpose()
        }

        fn last(&self, (collection, on): &Shelf) -> Result<u64, SyncError> {
            let last: Option<i64> = self
                .0
                .query_row(
                    "SELECT max(sequence) FROM _sync_records WHERE collection = ?1 AND shelf = ?2",
                    [collection, on],
                    |row| row.get(0),
                )
                .map_err(failed)?;
            Ok(last.and_then(|last| u64::try_from(last).ok()).unwrap_or(0))
        }

        fn newest(
            &self,
            (collection, on): &Shelf,
            since: u64,
            wanted: &dyn Fn(&str) -> bool,
        ) -> Result<Option<u64>, SyncError> {
            let mut statement = self
                .0
                .prepare(
                    "SELECT owner, sequence FROM _sync_records
                     WHERE collection = ?1 AND shelf = ?2 AND sequence >= ?3 ORDER BY sequence DESC",
                )
                .map_err(failed)?;
            let since = i64::try_from(since).unwrap_or(i64::MAX);
            let mut rows = statement.query(params![collection, on, since]).map_err(failed)?;
            while let Some(row) = rows.next().map_err(failed)? {
                if wanted(&row.get::<_, String>(0).map_err(failed)?) {
                    let sequence: i64 = row.get(1).map_err(failed)?;
                    return Ok(u64::try_from(sequence).ok());
                }
            }
            Ok(None)
        }

        fn after(
            &self,
            (collection, on): &Shelf,
            since: u64,
            wanted: &dyn Fn(&str) -> bool,
            each: &mut dyn FnMut(Stored) -> bool,
        ) -> Result<(), SyncError> {
            let mut statement = self
                .0
                .prepare(
                    "SELECT owner, change FROM _sync_records
                     WHERE collection = ?1 AND shelf = ?2 AND sequence > ?3 ORDER BY sequence",
                )
                .map_err(failed)?;
            let since = i64::try_from(since).unwrap_or(i64::MAX);
            let mut rows = statement.query(params![collection, on, since]).map_err(failed)?;
            while let Some(row) = rows.next().map_err(failed)? {
                let owner: String = row.get(0).map_err(failed)?;
                if !wanted(&owner) {
                    continue;
                }
                let change: String = row.get(1).map_err(failed)?;
                if !each(decode(&change, owner)?) {
                    break;
                }
            }
            Ok(())
        }

        fn put(&mut self, (collection, on): &Shelf, stored: Stored) -> Result<(), SyncError> {
            let Stored { change, owner } = stored;
            let text = serde_json::to_string(&change)
                .map_err(|error| SyncError::Decode(error.to_string()))?;
            let sequence = i64::try_from(change.sequence).unwrap_or(i64::MAX);
            self.0
                .execute(
                    "INSERT INTO _sync_records (collection, shelf, id, sequence, owner, change)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT (collection, shelf, id) DO UPDATE
                     SET sequence = excluded.sequence, owner = excluded.owner, change = excluded.change",
                    params![collection, on, change.id, sequence, owner, text],
                )
                .map_err(failed)?;
            Ok(())
        }
    }
}
