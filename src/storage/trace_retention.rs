//! Chính sách retention cho trace (`.plan/24 §4`, T29 / `TR01`).
//!
//! Trách nhiệm **duy nhất**: quyết định và thực thi việc dọn raw body quá ngưỡng.
//! Không đọc/ghi world state, không quyết định commit.
//!
//! Bất biến `TR01`:
//! - Giữ **50 lượt gameplay** gần nhất với đầy đủ raw body.
//! - Với Query/Failed/Cancelled/Interrupted: cap **100 exchanges** và **32 MiB** raw.
//! - Khi dọn: chỉ `UPDATE ... SET raw_body = NULL` (và `normalized_body = NULL`), **giữ**
//!   `raw_body_sha256`, `token_count`, `round_number`, `status`, `created_at`.
//! - Không bao giờ xoá `turn_commits`, `messages`, `narrative_blocks`, `requests`,
//!   `attempt_journal` — truyện/receipt/idempotency/token metadata phải còn nguyên.

use rusqlite::{Connection, OptionalExtension, params};
use thiserror::Error;

/// Số lượt gameplay gần nhất được giữ raw body đầy đủ.
pub const GAMEPLAY_RAW_KEEP_TURNS: u32 = 50;

/// Trần số exchange giữ raw cho nhóm Query/Failed/Cancelled/Interrupted.
pub const NON_GAMEPLAY_RAW_MAX_EXCHANGES: u32 = 100;

/// Trần byte raw cho nhóm Query/Failed/Cancelled/Interrupted (32 MiB).
pub const NON_GAMEPLAY_RAW_MAX_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Debug, Error)]
pub enum RetentionError {
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
}

/// Kết quả một lần chạy retention.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RetentionReport {
    /// Số exchange bị dọn raw vì nằm ngoài cửa sổ 50 lượt gameplay.
    pub gameplay_raw_cleared: usize,
    /// Số exchange bị dọn raw vì vượt trần 100 exchange.
    pub non_gameplay_count_cleared: usize,
    /// Số exchange bị dọn raw vì vượt trần 32 MiB.
    pub non_gameplay_bytes_cleared: usize,
    /// Tổng byte raw đã giải phóng.
    pub bytes_freed: u64,
}

impl RetentionReport {
    pub fn total_cleared(&self) -> usize {
        self.gameplay_raw_cleared
            + self.non_gameplay_count_cleared
            + self.non_gameplay_bytes_cleared
    }
}

/// Chạy retention trên một save. Idempotent: chạy lại không dọn thêm gì.
pub fn enforce_retention(conn: &Connection) -> Result<RetentionReport, RetentionError> {
    let mut report = RetentionReport::default();

    // --- 1. Gameplay: giữ raw cho 50 lượt gần nhất, dọn phần cũ hơn. ---
    // "Lượt" xác định bằng `turn_id` của attempt gameplay. Chỉ đụng tới attempt
    // `request_kind = 'gameplay'`; nhóm Query/Failed/Cancelled/Interrupted do phase 2–3 lo.
    let cutoff_turn: Option<i64> = conn.query_row(
        "SELECT MAX(turn_id) FROM turn_attempts WHERE request_kind = 'gameplay';",
        [],
        |r| r.get(0),
    )?;

    if let Some(max_turn) = cutoff_turn {
        let keep_from = max_turn - (GAMEPLAY_RAW_KEEP_TURNS as i64) + 1;
        let freed: i64 = conn.query_row(
            "SELECT COALESCE(SUM(raw_body_bytes), 0)
               FROM ai_exchanges e
               JOIN turn_attempts a ON a.attempt_id = e.attempt_id
              WHERE a.request_kind = 'gameplay'
                AND a.turn_id < ?1
                AND (e.response_payload IS NOT NULL AND e.response_payload <> '');",
            params![keep_from],
            |r| r.get(0),
        )?;

        let cleared = conn.execute(
            "UPDATE ai_exchanges
                SET response_payload = '', normalized_body = NULL
              WHERE attempt_id IN (
                        SELECT attempt_id FROM turn_attempts
                         WHERE request_kind = 'gameplay' AND turn_id < ?1)
                AND (response_payload IS NOT NULL AND response_payload <> '');",
            params![keep_from],
        )?;

        report.gameplay_raw_cleared = cleared;
        report.bytes_freed += freed.max(0) as u64;
    }

    // --- 2. Non-gameplay: cap 100 exchange gần nhất. ---
    // Xác định các exchange vượt trần theo thứ tự thời gian tăng dần.
    let overflow_ids: Vec<String> = {
        let mut stmt = conn.prepare(
            "SELECT e.exchange_id
               FROM ai_exchanges e
               JOIN turn_attempts a ON a.attempt_id = e.attempt_id
              WHERE a.status IN ('failed', 'cancelled', 'interrupted')
                 OR a.request_kind IN ('hypothetical', 'out_of_story')
              ORDER BY e.created_at DESC, e.exchange_id DESC
              LIMIT -1 OFFSET ?1;",
        )?;
        let rows = stmt.query_map(params![NON_GAMEPLAY_RAW_MAX_EXCHANGES as i64], |r| {
            r.get::<_, String>(0)
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        out
    };

    for exchange_id in &overflow_ids {
        let freed: Option<i64> = conn
            .query_row(
                "SELECT COALESCE(raw_body_bytes, 0) FROM ai_exchanges
                  WHERE exchange_id = ?1 AND response_payload <> '';",
                params![exchange_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(freed) = freed else { continue };
        let changed = conn.execute(
            "UPDATE ai_exchanges
                SET response_payload = '', normalized_body = NULL
              WHERE exchange_id = ?1 AND response_payload <> '';",
            params![exchange_id],
        )?;
        if changed > 0 {
            report.non_gameplay_count_cleared += 1;
            report.bytes_freed += freed.max(0) as u64;
        }
    }

    // --- 3. Non-gameplay: cap 32 MiB raw, dọn cũ nhất trước. ---
    let total_bytes: i64 = conn.query_row(
        "SELECT COALESCE(SUM(e.raw_body_bytes), 0)
           FROM ai_exchanges e
           JOIN turn_attempts a ON a.attempt_id = e.attempt_id
          WHERE (a.status IN ('failed', 'cancelled', 'interrupted')
                 OR a.request_kind IN ('hypothetical', 'out_of_story'))
            AND e.response_payload <> '';",
        [],
        |r| r.get(0),
    )?;

    if total_bytes as u64 > NON_GAMEPLAY_RAW_MAX_BYTES {
        let mut remaining = total_bytes as u64;
        let mut stmt = conn.prepare(
            "SELECT e.exchange_id, COALESCE(e.raw_body_bytes, 0)
               FROM ai_exchanges e
               JOIN turn_attempts a ON a.attempt_id = e.attempt_id
              WHERE (a.status IN ('failed', 'cancelled', 'interrupted')
                     OR a.request_kind IN ('hypothetical', 'out_of_story'))
                AND e.response_payload <> ''
              ORDER BY e.created_at ASC, e.exchange_id ASC;",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        let mut victims: Vec<(String, i64)> = Vec::new();
        for row in rows {
            let (id, bytes) = row?;
            if remaining <= NON_GAMEPLAY_RAW_MAX_BYTES {
                break;
            }
            remaining = remaining.saturating_sub(bytes.max(0) as u64);
            victims.push((id, bytes));
        }
        drop(stmt);

        for (exchange_id, bytes) in victims {
            let changed = conn.execute(
                "UPDATE ai_exchanges
                    SET response_payload = '', normalized_body = NULL
                  WHERE exchange_id = ?1 AND response_payload <> '';",
                params![exchange_id],
            )?;
            if changed > 0 {
                report.non_gameplay_bytes_cleared += 1;
                report.bytes_freed += bytes.max(0) as u64;
            }
        }
    }

    Ok(report)
}

/// Đếm số exchange còn giữ raw body — dùng cho test và chẩn đoán.
pub fn count_exchanges_with_raw(conn: &Connection) -> Result<u32, RetentionError> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM ai_exchanges WHERE response_payload <> '';",
        [],
        |r| r.get(0),
    )?;
    Ok(n as u32)
}

/// Tổng byte raw còn giữ — dùng cho test và chẩn đoán.
pub fn total_raw_bytes(conn: &Connection) -> Result<u64, RetentionError> {
    let n: i64 = conn.query_row(
        "SELECT COALESCE(SUM(raw_body_bytes), 0) FROM ai_exchanges WHERE response_payload <> '';",
        [],
        |r| r.get(0),
    )?;
    Ok(n.max(0) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::ids::{RequestId, SaveId};
    use crate::storage::migrations::run_migrations;
    use crate::storage::recovery::{AttemptStatus, begin_attempt, finish_attempt, record_exchange};

    fn setup() -> Connection {
        let mut conn = Connection::open_in_memory().expect("open");
        run_migrations(&mut conn).expect("migrate");
        conn.execute(
            "INSERT INTO save_meta (save_id, schema_version, revision, turn_counter, created_at, updated_at, lineage_root_id, branch_kind)
             VALUES ('save_1', 10, 0, 0, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', 'save_1', 'root');",
            [],
        )
        .expect("save_meta");
        conn
    }

    fn save() -> SaveId {
        SaveId::new("save_1").expect("save id")
    }

    fn req(id: &str) -> RequestId {
        RequestId::new(id).expect("request id")
    }

    #[test]
    fn retention_keeps_raw_for_last_50_gameplay_turns() {
        let conn = setup();
        // 60 lượt gameplay, mỗi lượt 1 exchange.
        for turn in 1..=60u64 {
            let rid = format!("req_{turn}");
            let attempt = begin_attempt(
                &conn,
                &save(),
                &req(&rid),
                "gameplay",
                turn,
                &[0u8; 32],
                turn,
                "2026-01-01T00:00:00Z",
            )
            .expect("begin");
            record_exchange(
                &conn,
                &attempt,
                1,
                "req",
                &format!("body-{turn}"),
                None,
                &[],
                Some(10),
                "2026-01-01T00:00:00Z",
            )
            .expect("record");
            finish_attempt(
                &conn,
                &attempt,
                AttemptStatus::Committed,
                None,
                None,
                Some(turn),
                "2026-01-01T00:00:01Z",
            )
            .expect("finish");
        }

        assert_eq!(count_exchanges_with_raw(&conn).expect("count"), 60);

        let report = enforce_retention(&conn).expect("retention");
        assert_eq!(report.gameplay_raw_cleared, 10);
        assert_eq!(count_exchanges_with_raw(&conn).expect("count"), 50);

        // Lượt mới nhất vẫn còn raw.
        let latest: String = conn
            .query_row(
                "SELECT response_payload FROM ai_exchanges WHERE exchange_id = 'ex_att_req_60_60_1';",
                [],
                |r| r.get(0),
            )
            .expect("latest");
        assert_eq!(latest, "body-60");

        // Lượt cũ nhất bị dọn raw nhưng dòng vẫn tồn tại với hash + token.
        let (body, hash, tokens): (String, Option<String>, Option<i64>) = conn
            .query_row(
                "SELECT response_payload, raw_body_sha256, token_count
                   FROM ai_exchanges WHERE exchange_id = 'ex_att_req_1_1_1';",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .expect("oldest");
        assert_eq!(body, "");
        assert!(hash.is_some(), "hash phải còn sau retention");
        assert_eq!(tokens, Some(10), "token metadata phải còn sau retention");
    }

    #[test]
    fn retention_never_deletes_turn_commits_or_journal() {
        let conn = setup();
        for turn in 1..=55u64 {
            let rid = format!("req_{turn}");
            let attempt = begin_attempt(
                &conn,
                &save(),
                &req(&rid),
                "gameplay",
                turn,
                &[0u8; 32],
                turn,
                "2026-01-01T00:00:00Z",
            )
            .expect("begin");
            record_exchange(
                &conn,
                &attempt,
                1,
                "req",
                "body",
                None,
                &[],
                Some(1),
                "2026-01-01T00:00:00Z",
            )
            .expect("record");
            finish_attempt(
                &conn,
                &attempt,
                AttemptStatus::Committed,
                None,
                None,
                Some(turn),
                "2026-01-01T00:00:01Z",
            )
            .expect("finish");
        }

        let journal_before: i64 = conn
            .query_row("SELECT COUNT(*) FROM attempt_journal;", [], |r| r.get(0))
            .expect("count journal");
        let attempts_before: i64 = conn
            .query_row("SELECT COUNT(*) FROM turn_attempts;", [], |r| r.get(0))
            .expect("count attempts");

        enforce_retention(&conn).expect("retention");

        let journal_after: i64 = conn
            .query_row("SELECT COUNT(*) FROM attempt_journal;", [], |r| r.get(0))
            .expect("count journal");
        let attempts_after: i64 = conn
            .query_row("SELECT COUNT(*) FROM turn_attempts;", [], |r| r.get(0))
            .expect("count attempts");

        assert_eq!(journal_before, journal_after, "journal không được xoá");
        assert_eq!(attempts_before, attempts_after, "attempts không được xoá");
    }

    #[test]
    fn retention_caps_non_gameplay_exchanges_at_100() {
        let conn = setup();
        for i in 1..=130u64 {
            let rid = format!("q_{i}");
            let attempt = begin_attempt(
                &conn,
                &save(),
                &req(&rid),
                "hypothetical",
                i,
                &[0u8; 32],
                i,
                "2026-01-01T00:00:00Z",
            )
            .expect("begin");
            record_exchange(
                &conn,
                &attempt,
                1,
                "req",
                "body",
                None,
                &[],
                Some(1),
                &format!("2026-01-01T00:{:02}:{:02}Z", i / 60, i % 60),
            )
            .expect("record");
            finish_attempt(
                &conn,
                &attempt,
                AttemptStatus::Failed,
                Some("E"),
                Some("err"),
                None,
                "2026-01-01T00:00:01Z",
            )
            .expect("finish");
        }

        let report = enforce_retention(&conn).expect("retention");
        assert_eq!(report.non_gameplay_count_cleared, 30);
        assert_eq!(count_exchanges_with_raw(&conn).expect("count"), 100);
    }

    #[test]
    fn retention_is_idempotent() {
        let conn = setup();
        for turn in 1..=55u64 {
            let rid = format!("req_{turn}");
            let attempt = begin_attempt(
                &conn,
                &save(),
                &req(&rid),
                "gameplay",
                turn,
                &[0u8; 32],
                turn,
                "2026-01-01T00:00:00Z",
            )
            .expect("begin");
            record_exchange(
                &conn,
                &attempt,
                1,
                "req",
                "body",
                None,
                &[],
                Some(1),
                "2026-01-01T00:00:00Z",
            )
            .expect("record");
            finish_attempt(
                &conn,
                &attempt,
                AttemptStatus::Committed,
                None,
                None,
                Some(turn),
                "2026-01-01T00:00:01Z",
            )
            .expect("finish");
        }

        let first = enforce_retention(&conn).expect("first");
        assert_eq!(first.gameplay_raw_cleared, 5);

        let second = enforce_retention(&conn).expect("second");
        assert_eq!(second.total_cleared(), 0, "chạy lại không dọn thêm");
    }

    #[test]
    fn retention_caps_non_gameplay_bytes_at_32_mib() {
        let conn = setup();
        // 40 exchange × 1 MiB = 40 MiB > 32 MiB.
        let chunk = "x".repeat(1024 * 1024);
        for i in 1..=40u64 {
            let rid = format!("b_{i}");
            let attempt = begin_attempt(
                &conn,
                &save(),
                &req(&rid),
                "hypothetical",
                i,
                &[0u8; 32],
                i,
                "2026-01-01T00:00:00Z",
            )
            .expect("begin");
            record_exchange(
                &conn,
                &attempt,
                1,
                "req",
                &chunk,
                None,
                &[],
                Some(1),
                &format!("2026-01-01T00:{:02}:{:02}Z", i / 60, i % 60),
            )
            .expect("record");
            finish_attempt(
                &conn,
                &attempt,
                AttemptStatus::Failed,
                Some("E"),
                Some("err"),
                None,
                "2026-01-01T00:00:01Z",
            )
            .expect("finish");
        }

        let report = enforce_retention(&conn).expect("retention");
        assert!(
            report.non_gameplay_bytes_cleared >= 8,
            "phải dọn ít nhất 8 MiB, thực tế {}",
            report.non_gameplay_bytes_cleared
        );
        assert!(
            total_raw_bytes(&conn).expect("bytes") <= NON_GAMEPLAY_RAW_MAX_BYTES,
            "phải còn ≤ 32 MiB"
        );
    }
}
