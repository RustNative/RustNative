//! Names in SQL. A name (a table, a column) cannot be a bound parameter, so
//! every statement this crate builds with one writes it through [`quoted`],
//! which can only ever be read back as that one name (`L9-F13`, `L9-F17`).

/// SQLite's keywords (`sqlite3_keyword_name`): names written bare that would
/// not be read as names. A keyword missing here is a syntax error, never
/// another meaning, since only letters, digits, and `_` are written bare.
const KEYWORDS: &str = "ABORT ACTION ADD AFTER ALL ALTER ALWAYS ANALYZE AND AS ASC ATTACH AUTOINCREMENT BEFORE \
    BEGIN BETWEEN BY CASCADE CASE CAST CHECK COLLATE COLUMN COMMIT CONFLICT CONSTRAINT \
    CREATE CROSS CURRENT CURRENT_DATE CURRENT_TIME CURRENT_TIMESTAMP DATABASE DEFAULT \
    DEFERRABLE DEFERRED DELETE DESC DETACH DISTINCT DO DROP EACH ELSE END ESCAPE EXCEPT \
    EXCLUDE EXCLUSIVE EXISTS EXPLAIN FAIL FILTER FIRST FOLLOWING FOR FOREIGN FROM FULL \
    GENERATED GLOB GROUP GROUPS HAVING IF IGNORE IMMEDIATE IN INDEX INDEXED INITIALLY INNER \
    INSERT INSTEAD INTERSECT INTO IS ISNULL JOIN KEY LAST LEFT LIKE LIMIT MATCH MATERIALIZED \
    NATURAL NO NOT NOTHING NOTNULL NULL NULLS OF OFFSET ON OR ORDER OTHERS OUTER OVER \
    PARTITION PLAN PRAGMA PRECEDING PRIMARY QUERY RAISE RANGE RECURSIVE REFERENCES REGEXP \
    REINDEX RELEASE RENAME REPLACE RESTRICT RETURNING RIGHT ROLLBACK ROW ROWS SAVEPOINT \
    SELECT SET TABLE TEMP TEMPORARY THEN TIES TO TRANSACTION TRIGGER UNBOUNDED UNION UNIQUE \
    UPDATE USING VACUUM VALUES VIEW VIRTUAL WHEN WHERE WINDOW WITH WITHOUT";

/// `name` as one SQL identifier: bare when it is a plain word, else in
/// double quotes with the quotes in it doubled.
pub(crate) fn quoted(name: &str) -> String {
    let plain = name.starts_with(|first: char| first.is_ascii_alphabetic() || first == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !KEYWORDS.split(' ').any(|keyword| keyword.eq_ignore_ascii_case(name));
    if plain { name.to_owned() } else { format!("\"{}\"", name.replace('"', "\"\"")) }
}

/// `table.column`, each quoted. Qualified, so SQLite never falls back to
/// reading an unknown quoted column as a string.
pub(crate) fn column(table: &str, column: &str) -> String {
    format!("{}.{}", quoted(table), quoted(column))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_stays_one_name() {
        assert_eq!(quoted("notes"), "notes");
        assert_eq!(quoted("order"), "\"order\"");
        assert_eq!(quoted("a\" b; DROP TABLE x --"), "\"a\"\" b; DROP TABLE x --\"");
        assert_eq!(quoted(""), "\"\"");
        assert_eq!(quoted("1st"), "\"1st\"");
        // Every name, however odd, names the table it made.
        let connection = rusqlite::Connection::open_in_memory().unwrap();
        for name in KEYWORDS.split(' ').chain(["notes", "a\"b", "été", "x y", "t(", "'"]) {
            let table = quoted(name);
            let made = format!(
                "CREATE TABLE {table} ({table} TEXT); SELECT {} FROM {table};",
                column(name, name)
            );
            connection.execute_batch(&made).unwrap_or_else(|error| panic!("{name}: {error}"));
            let count: i64 = connection
                .query_row("SELECT COUNT(*) FROM sqlite_master WHERE name = ?1", [name], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(count, 1, "{name}");
        }
    }
}
