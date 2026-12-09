use rusqlite::Connection;
use std::path::Path;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ConnectionError {
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("PRAGMA verification failed for '{pragma}': expected '{expected}', got '{actual}'")]
    PragmaVerificationFailed {
        pragma: &'static str,
        expected: String,
        actual: String,
    },
}

pub fn open_save_connection(path: impl AsRef<Path>) -> Result<Connection, ConnectionError> {
    let conn = Connection::open(path)?;
    configure_and_verify_connection(&conn)?;
    crate::storage::fts_search::register_search_functions(&conn)?;
    Ok(conn)
}

pub fn open_in_memory_connection() -> Result<Connection, ConnectionError> {
    let conn = Connection::open_in_memory()?;
    configure_and_verify_in_memory(&conn)?;
    crate::storage::fts_search::register_search_functions(&conn)?;
    Ok(conn)
}

fn configure_and_verify_connection(conn: &Connection) -> Result<(), ConnectionError> {
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         PRAGMA journal_mode = WAL;
         PRAGMA synchronous = FULL;
         PRAGMA busy_timeout = 5000;",
    )?;

    // Verify foreign_keys
    let fk: i64 = conn.query_row("PRAGMA foreign_keys;", [], |r| r.get(0))?;
    if fk != 1 {
        return Err(ConnectionError::PragmaVerificationFailed {
            pragma: "foreign_keys",
            expected: "1".to_string(),
            actual: fk.to_string(),
        });
    }

    // Verify journal_mode
    let jm: String = conn.query_row("PRAGMA journal_mode;", [], |r| r.get(0))?;
    if !jm.eq_ignore_ascii_case("wal") {
        return Err(ConnectionError::PragmaVerificationFailed {
            pragma: "journal_mode",
            expected: "wal".to_string(),
            actual: jm,
        });
    }

    // Verify synchronous
    let sync: i64 = conn.query_row("PRAGMA synchronous;", [], |r| r.get(0))?;
    // FULL is 2
    if sync != 2 {
        return Err(ConnectionError::PragmaVerificationFailed {
            pragma: "synchronous",
            expected: "2 (FULL)".to_string(),
            actual: sync.to_string(),
        });
    }

    // Verify busy_timeout
    let timeout: i64 = conn.query_row("PRAGMA busy_timeout;", [], |r| r.get(0))?;
    if timeout != 5000 {
        return Err(ConnectionError::PragmaVerificationFailed {
            pragma: "busy_timeout",
            expected: "5000".to_string(),
            actual: timeout.to_string(),
        });
    }

    Ok(())
}

fn configure_and_verify_in_memory(conn: &Connection) -> Result<(), ConnectionError> {
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         PRAGMA synchronous = FULL;
         PRAGMA busy_timeout = 5000;",
    )?;

    let fk: i64 = conn.query_row("PRAGMA foreign_keys;", [], |r| r.get(0))?;
    if fk != 1 {
        return Err(ConnectionError::PragmaVerificationFailed {
            pragma: "foreign_keys",
            expected: "1".to_string(),
            actual: fk.to_string(),
        });
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_in_memory_connection_pragmas() {
        let conn = open_in_memory_connection().unwrap();
        let fk: i64 = conn
            .query_row("PRAGMA foreign_keys;", [], |r| r.get(0))
            .unwrap();
        assert_eq!(fk, 1);
    }

    #[test]
    fn connection_registers_unicode_lower_for_vietnamese_search() {
        let conn = open_in_memory_connection().unwrap();
        let lowered: String = conn
            .query_row("SELECT nt_lower('SƯƠNG MÙ Ắ ằ ễ ộ ư ỳ');", [], |r| r.get(0))
            .expect("scalar function must exist on every connection");
        assert_eq!(lowered, "sương mù ắ ằ ễ ộ ư ỳ");
    }
}
