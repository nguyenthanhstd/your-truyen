use rusqlite::{Connection, OptionalExtension};
use thiserror::Error;

use crate::domain::ids::{RequestId, Revision, SaveId};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdempotencyStatus {
    NewRequest,
    /// Request đã commit trước đó **trong cùng save** — trả đúng revision đã commit.
    Committed(Revision),
    InFlight,
    /// Request trước đó đã thất bại/hủy (không có revision) — được phép chạy lại.
    Retryable,
    Conflict(&'static str),
}

#[derive(Debug, Error)]
pub enum IdempotencyError {
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("Save metadata missing")]
    SaveMetaMissing,

    #[error("request_id '{0}' đã thuộc về một save khác")]
    SaveMismatch(String),
}

/// Đánh giá idempotency theo Bất biến 3:
/// `policy/input -> idempotency -> expected_base_revision`.
///
/// 1. Tra `requests` theo **`(save_id, request_id)`** (không chỉ `request_id`).
/// 2. Vân tay khác → `IDEMPOTENCY_CONFLICT`.
/// 3. Trạng thái `committed` **và có** `committed_revision` → `Committed(rev)`.
///    Trạng thái khác (`failed`, `cancelled`, `committed` nhưng revision NULL dữ liệu cũ)
///    → `Retryable`/`InFlight`, **không** bịa ra revision commit.
/// 4. Request mới: kiểm tra revision nền.
pub fn evaluate_idempotency(
    conn: &Connection,
    save_id: &SaveId,
    request_id: &RequestId,
    fingerprint: &[u8; 32],
    expected_base_revision: Revision,
) -> Result<IdempotencyStatus, IdempotencyError> {
    let existing: Option<(String, Vec<u8>, String, Option<i64>)> = conn
        .query_row(
            "SELECT save_id, input_fingerprint, status, committed_revision
             FROM requests WHERE request_id = ?1;",
            [request_id.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;

    if let Some((existing_save, recorded_fp, status, committed_rev)) = existing {
        if existing_save != save_id.as_str() {
            return Err(IdempotencyError::SaveMismatch(request_id.to_string()));
        }
        if recorded_fp.as_slice() != fingerprint {
            return Ok(IdempotencyStatus::Conflict("IDEMPOTENCY_CONFLICT"));
        }
        return Ok(match status.as_str() {
            "committed" => match committed_rev {
                Some(rev) => IdempotencyStatus::Committed(Revision::new(rev.max(0) as u64)),
                // Đang ghi dở transaction từ tiến trình khác.
                None => IdempotencyStatus::InFlight,
            },
            "in_flight" => IdempotencyStatus::InFlight,
            _ => IdempotencyStatus::Retryable,
        });
    }

    let current_rev_num: i64 = conn
        .query_row("SELECT revision FROM save_meta LIMIT 1;", [], |r| r.get(0))
        .map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => IdempotencyError::SaveMetaMissing,
            other => IdempotencyError::Sqlite(other),
        })?;

    if expected_base_revision.as_u64() != current_rev_num as u64 {
        return Ok(IdempotencyStatus::Conflict("REVISION_CONFLICT"));
    }

    Ok(IdempotencyStatus::NewRequest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::migrations::run_migrations;

    fn db() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        run_migrations(&mut conn).unwrap();
        conn.execute(
            "INSERT INTO save_meta VALUES ('save_a', 3, 5, 0, 't', 't', 'r', NULL, NULL, NULL, 'root', NULL);",
            [],
        )
        .unwrap();
        conn
    }

    fn insert_request(
        conn: &Connection,
        rid: &str,
        save: &str,
        fp: [u8; 32],
        status: &str,
        committed: Option<i64>,
    ) {
        conn.execute(
            "INSERT INTO requests VALUES (?1, ?2, ?3, 'gameplay', 5, ?4, ?5, 't');",
            rusqlite::params![rid, save, fp.to_vec(), status, committed],
        )
        .unwrap();
    }

    fn ids() -> (SaveId, RequestId) {
        (
            SaveId::new("save_a").unwrap(),
            RequestId::new("req_1").unwrap(),
        )
    }

    #[test]
    fn fresh_request_checks_base_revision() {
        let conn = db();
        let (save, req) = ids();
        assert_eq!(
            evaluate_idempotency(&conn, &save, &req, &[1; 32], Revision::new(5)).unwrap(),
            IdempotencyStatus::NewRequest
        );
        assert_eq!(
            evaluate_idempotency(&conn, &save, &req, &[1; 32], Revision::new(4)).unwrap(),
            IdempotencyStatus::Conflict("REVISION_CONFLICT")
        );
    }

    #[test]
    fn committed_returns_real_revision() {
        let conn = db();
        let (save, req) = ids();
        insert_request(&conn, "req_1", "save_a", [7; 32], "committed", Some(6));
        assert_eq!(
            evaluate_idempotency(&conn, &save, &req, &[7; 32], Revision::new(5)).unwrap(),
            IdempotencyStatus::Committed(Revision::new(6))
        );
    }

    #[test]
    fn committed_without_revision_is_never_fabricated() {
        let conn = db();
        let (save, req) = ids();
        insert_request(&conn, "req_1", "save_a", [7; 32], "committed", None);
        assert_eq!(
            evaluate_idempotency(&conn, &save, &req, &[7; 32], Revision::new(5)).unwrap(),
            IdempotencyStatus::InFlight
        );
    }

    #[test]
    fn failed_requests_are_retryable() {
        let conn = db();
        let (save, req) = ids();
        insert_request(&conn, "req_1", "save_a", [7; 32], "failed", None);
        assert_eq!(
            evaluate_idempotency(&conn, &save, &req, &[7; 32], Revision::new(5)).unwrap(),
            IdempotencyStatus::Retryable
        );
    }

    #[test]
    fn fingerprint_mismatch_conflicts_and_cross_save_is_error() {
        let conn = db();
        let (save, req) = ids();
        insert_request(&conn, "req_1", "save_a", [7; 32], "committed", Some(6));
        assert_eq!(
            evaluate_idempotency(&conn, &save, &req, &[8; 32], Revision::new(5)).unwrap(),
            IdempotencyStatus::Conflict("IDEMPOTENCY_CONFLICT")
        );
        let other = SaveId::new("save_b").unwrap();
        assert!(matches!(
            evaluate_idempotency(&conn, &other, &req, &[7; 32], Revision::new(5)),
            Err(IdempotencyError::SaveMismatch(_))
        ));
    }
}
