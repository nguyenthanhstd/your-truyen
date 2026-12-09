//! Attempt journal và phục hồi lượt (`.plan/24 §4`, T29).
//!
//! Trách nhiệm **duy nhất**: ghi/đọc dấu vết của một lượt gọi AI để (a) tìm lại commit
//! mà UI không nhận được, (b) chẩn đoán lượt hỏng, (c) đánh dấu `interrupted` khi app
//! tắt giữa lượt. Không quyết định commit, không đọc/ghi world state.
//!
//! Bất biến:
//! - Không bao giờ lưu API key hay header `Authorization` vào journal.
//! - `normalization_steps` chỉ chứa **mã/offset/hash**, không chứa nội dung.
//! - Mở lại app **không** tự replay request nào; chỉ đọc trạng thái.

use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::domain::ids::{RequestId, SaveId};

/// Trạng thái của một attempt trong journal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttemptStatus {
    /// Đang chạy (app có thể đã tắt giữa chừng).
    Running,
    /// Đã commit thành công.
    Committed,
    /// Truy vấn phụ (giả định / ngoài truyện) đã ghi xong `auxiliary_outputs` (T65).
    /// **Không** phải commit: world revision và `turn_counter` không đổi.
    Completed,
    /// Hỏng có lỗi xác định.
    Failed,
    /// Người chơi huỷ.
    Cancelled,
    /// App tắt giữa lượt — phát hiện lúc mở lại.
    Interrupted,
}

impl AttemptStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Committed => "committed",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "running" => Some(Self::Running),
            "committed" => Some(Self::Committed),
            "completed" => Some(Self::Completed),
            "failed" => Some(Self::Failed),
            "cancelled" => Some(Self::Cancelled),
            "interrupted" => Some(Self::Interrupted),
            _ => None,
        }
    }

    /// Trạng thái kết thúc (không còn được coi là đang chạy).
    pub fn is_terminal(self) -> bool {
        !matches!(self, Self::Running)
    }

    /// Trạng thái tương ứng ghi vào `requests.status` (`.plan/24 §4`).
    ///
    /// `Running` không có giá trị tương ứng: lượt còn chạy thì `requests` giữ nguyên
    /// `'in_flight'` do [`begin_attempt`] đặt. Trước đây ba hàm của tệp này chỉ ghi
    /// `turn_attempts`/`attempt_journal`, nên mọi lượt hỏng để lại một dòng
    /// `requests.status = 'in_flight'` vĩnh viễn (NHAT-KY 124).
    pub fn as_requests_status(self) -> Option<&'static str> {
        match self {
            Self::Running => None,
            Self::Committed => Some("committed"),
            Self::Completed => Some("completed"),
            Self::Failed => Some("failed"),
            Self::Cancelled => Some("cancelled"),
            Self::Interrupted => Some("interrupted"),
        }
    }
}

/// Đồng bộ `requests.status` theo trạng thái cuối của **một** attempt.
///
/// `requests` là bảng tra idempotency: `'in_flight'` nghĩa là "đang bay". Nếu lượt đã
/// kết thúc mà dòng này còn `'in_flight'`, `evaluate_idempotency` sẽ trả `InFlight` cho
/// mọi lần gửi lại cùng `request_id` và người chơi bị chặn bằng câu "Lượt chơi đang
/// được xử lý" dù không có gì đang chạy.
///
/// Hai chốt chặn:
/// - `'committed'` **không bao giờ** bị hạ cấp (commit là sự thật đã ghi vào revision).
/// - `Running` không ghi gì (lượt còn sống).
fn reconcile_request_status(
    conn: &Connection,
    attempt_id: &str,
    status: AttemptStatus,
) -> Result<(), RecoveryError> {
    let Some(target) = status.as_requests_status() else {
        return Ok(());
    };
    conn.execute(
        "UPDATE requests SET status = ?2
          WHERE request_id = (SELECT request_id FROM turn_attempts WHERE attempt_id = ?1)
            AND status <> 'committed';",
        params![attempt_id, target],
    )?;
    Ok(())
}

/// Chữa lành mọi `requests` còn `'in_flight'` nhưng không còn attempt nào `running`.
///
/// Chạy lúc mở bản lưu, **sau** khi `mark_interrupted_attempts` đã hạ các attempt
/// `running` xuống `interrupted`. Nhờ vậy dữ liệu cũ (22 dòng `in_flight` do lỗi trước
/// NHAT-KY 124) được sửa tại chỗ mà không cần migration: migration của dự án là
/// append-only và không được sửa file cũ.
///
/// Trạng thái lấy theo attempt **mới nhất** của request; không có attempt nào thì
/// `'interrupted'` (app đã tắt trước khi kịp ghi gì).
fn reconcile_active_requests(conn: &Connection) -> Result<usize, RecoveryError> {
    let changed = conn.execute(
        "UPDATE requests
            SET status = COALESCE(
                    (SELECT a.status FROM turn_attempts a
                      WHERE a.request_id = requests.request_id
                      ORDER BY a.turn_id DESC, a.attempt_id DESC LIMIT 1),
                    'interrupted')
          WHERE requests.status = 'in_flight'
            AND NOT EXISTS (SELECT 1 FROM turn_attempts a
                             WHERE a.request_id = requests.request_id
                               AND a.status = 'running');",
        [],
    )?;
    Ok(changed)
}

/// Một bước chuẩn hoá JSON — chỉ mã/offset/hash, **không** nội dung.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct NormalizationStep {
    /// Mã ổn định, ví dụ `strip_code_fence`, `trim_leading_prose`.
    pub code: String,
    /// Vị trí byte bắt đầu trong body gốc.
    pub offset: usize,
    /// Độ dài byte đã bị cắt/bỏ.
    pub removed_len: usize,
    /// SHA-256 (hex) của đoạn bị bỏ — đủ để đối chiếu, không lộ nội dung.
    pub removed_sha256: String,
}

impl NormalizationStep {
    /// Tạo bước từ đoạn nội dung bị bỏ; hash thay cho nội dung.
    pub fn new(code: impl Into<String>, offset: usize, removed: &str) -> Self {
        Self {
            code: code.into(),
            offset,
            removed_len: removed.len(),
            removed_sha256: sha256_hex(removed),
        }
    }
}

/// Một exchange (một lần gọi model) trong attempt.
#[derive(Debug, Clone)]
pub struct ExchangeRecord {
    pub exchange_id: String,
    pub attempt_id: String,
    pub round_number: u32,
    pub request_payload: String,
    pub response_payload: String,
    pub normalized_body: Option<String>,
    pub normalization_steps: Vec<NormalizationStep>,
    pub token_count: Option<u32>,
    pub status: AttemptStatus,
    pub error_code: Option<String>,
    pub created_at: String,
}

/// Một dòng journal nhẹ (không payload) — luôn còn sau retention.
#[derive(Debug, Clone)]
pub struct JournalEntry {
    pub attempt_id: String,
    pub save_id: String,
    pub request_id: String,
    pub request_kind: String,
    pub status: AttemptStatus,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub exchange_count: u32,
    pub total_tokens: u32,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub committed_revision: Option<u64>,
}

#[derive(Debug, Error)]
pub enum RecoveryError {
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("Không tìm thấy attempt '{0}'")]
    AttemptNotFound(String),
}

pub fn sha256_hex(content: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(content.as_bytes());
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{:02x}", b))
        .collect()
}

/// Bắt đầu một attempt: ghi journal + dòng `turn_attempts` ở trạng thái `running`.
///
/// Gọi **trước** khi dispatch request đầu tiên. Nếu app tắt sau lời gọi này mà chưa
/// `finish_attempt`, lần mở sau `mark_interrupted_attempts` sẽ đánh dấu `interrupted`.
///
/// Cũng upsert dòng `requests` ở trạng thái `in_flight` để `turn_attempts.request_id`
/// thỏa khoá ngoại và để idempotency thấy request đang bay.
#[allow(clippy::too_many_arguments)]
pub fn begin_attempt(
    conn: &Connection,
    save_id: &SaveId,
    request_id: &RequestId,
    request_kind: &str,
    turn_id: u64,
    fingerprint: &[u8; 32],
    expected_base_revision: u64,
    now_iso: &str,
) -> Result<String, RecoveryError> {
    let attempt_id = format!("att_{}_{}", request_id.as_str(), turn_id);

    conn.execute(
        "INSERT INTO requests (request_id, save_id, input_fingerprint, request_kind,
                               expected_base_revision, status, committed_revision, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, 'in_flight', NULL, ?6)
         ON CONFLICT(request_id) DO UPDATE SET
            save_id = excluded.save_id,
            input_fingerprint = excluded.input_fingerprint,
            request_kind = excluded.request_kind,
            expected_base_revision = excluded.expected_base_revision,
            status = CASE WHEN requests.status = 'committed'
                          THEN requests.status ELSE 'in_flight' END;",
        params![
            request_id.as_str(),
            save_id.as_str(),
            fingerprint.as_slice(),
            request_kind,
            expected_base_revision as i64,
            now_iso
        ],
    )?;

    conn.execute(
        "INSERT INTO turn_attempts (attempt_id, request_id, turn_id, status, created_at, request_kind)
         VALUES (?1, ?2, ?3, 'running', ?4, ?5)
         ON CONFLICT(attempt_id) DO UPDATE SET
            status = 'running',
            request_kind = excluded.request_kind;",
        params![
            attempt_id,
            request_id.as_str(),
            turn_id as i64,
            now_iso,
            request_kind
        ],
    )?;

    conn.execute(
        "INSERT INTO attempt_journal
            (attempt_id, save_id, request_id, request_kind, status, started_at)
         VALUES (?1, ?2, ?3, ?4, 'running', ?5)
         ON CONFLICT(attempt_id) DO UPDATE SET
            status = 'running',
            started_at = excluded.started_at;",
        params![
            attempt_id,
            save_id.as_str(),
            request_id.as_str(),
            request_kind,
            now_iso
        ],
    )?;

    Ok(attempt_id)
}

/// Ghi một exchange. `response_payload` là nội dung model trả về (có thể bị retention dọn sau).
#[allow(clippy::too_many_arguments)]
pub fn record_exchange(
    conn: &Connection,
    attempt_id: &str,
    round_number: u32,
    request_payload: &str,
    response_payload: &str,
    normalized_body: Option<&str>,
    steps: &[NormalizationStep],
    token_count: Option<u32>,
    now_iso: &str,
) -> Result<String, RecoveryError> {
    let exchange_id = format!("ex_{}_{}", attempt_id, round_number);
    let steps_json = serde_json::to_string(steps)?;
    let raw_bytes = response_payload.len() as i64;

    conn.execute(
        "INSERT INTO ai_exchanges
            (exchange_id, attempt_id, round_number, request_payload, response_payload,
             token_count, created_at, normalized_body, raw_body_sha256,
             normalized_body_sha256, normalization_steps_json, status, raw_body_bytes)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'ok', ?12)
         ON CONFLICT(exchange_id) DO UPDATE SET
            request_payload = excluded.request_payload,
            response_payload = excluded.response_payload,
            normalized_body = excluded.normalized_body,
            raw_body_sha256 = excluded.raw_body_sha256,
            normalized_body_sha256 = excluded.normalized_body_sha256,
            normalization_steps_json = excluded.normalization_steps_json,
            token_count = excluded.token_count,
            raw_body_bytes = excluded.raw_body_bytes;",
        params![
            exchange_id,
            attempt_id,
            round_number as i64,
            request_payload,
            response_payload,
            token_count.map(|t| t as i64),
            now_iso,
            normalized_body,
            sha256_hex(response_payload),
            normalized_body.map(sha256_hex),
            steps_json,
            raw_bytes,
        ],
    )?;

    conn.execute(
        "UPDATE turn_attempts
            SET exchange_count = exchange_count + 1,
                total_tokens = total_tokens + ?2
          WHERE attempt_id = ?1;",
        params![attempt_id, token_count.unwrap_or(0) as i64],
    )?;

    Ok(exchange_id)
}

/// Kết thúc attempt với trạng thái cuối. Idempotent: gọi lại chỉ cập nhật trạng thái.
pub fn finish_attempt(
    conn: &Connection,
    attempt_id: &str,
    status: AttemptStatus,
    error_code: Option<&str>,
    error_message: Option<&str>,
    committed_revision: Option<u64>,
    now_iso: &str,
) -> Result<(), RecoveryError> {
    // Chốt chặn cuối: nhật ký là tệp trên đĩa nên không bao giờ được chứa khoá API,
    // kể cả khi tầng gọi quên lọc. `redact` chỉ thay cụm dài giống bí mật.
    let error_message: Option<String> = error_message.map(crate::domain::redaction::redact);
    let error_message = error_message.as_deref();

    let (exchange_count, total_tokens): (i64, i64) = conn
        .query_row(
            "SELECT exchange_count, total_tokens FROM turn_attempts WHERE attempt_id = ?1;",
            params![attempt_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .ok_or_else(|| RecoveryError::AttemptNotFound(attempt_id.to_string()))?;

    conn.execute(
        "UPDATE turn_attempts
            SET status = ?2, finished_at = ?3, error_code = ?4, error_message = ?5
          WHERE attempt_id = ?1;",
        params![
            attempt_id,
            status.as_str(),
            now_iso,
            error_code,
            error_message
        ],
    )?;

    conn.execute(
        "UPDATE attempt_journal
            SET status = ?2, finished_at = ?3, error_code = ?4, error_message = ?5,
                exchange_count = ?6, total_tokens = ?7, committed_revision = ?8
          WHERE attempt_id = ?1;",
        params![
            attempt_id,
            status.as_str(),
            now_iso,
            error_code,
            error_message,
            exchange_count,
            total_tokens,
            committed_revision.map(|r| r as i64),
        ],
    )?;

    // `requests` là bảng tra idempotency: phải phản ánh trạng thái cuối, nếu không dòng
    // `'in_flight'` cũ sẽ khiến lần gửi lại cùng `request_id` bị chặn vĩnh viễn.
    reconcile_request_status(conn, attempt_id, status)?;

    Ok(())
}

/// Đánh dấu mọi attempt còn `running` là `interrupted`.
///
/// Gọi lúc mở save. Trả về số attempt bị đánh dấu. **Không** replay gì cả — chỉ ghi nhận.
pub fn mark_interrupted_attempts(conn: &Connection, now_iso: &str) -> Result<usize, RecoveryError> {
    let changed = conn.execute(
        "UPDATE turn_attempts
            SET status = 'interrupted', finished_at = ?1,
                error_code = 'APP_CLOSED_MID_TURN'
          WHERE status = 'running';",
        params![now_iso],
    )?;

    conn.execute(
        "UPDATE attempt_journal
            SET status = 'interrupted', finished_at = ?1,
                error_code = 'APP_CLOSED_MID_TURN'
          WHERE status = 'running';",
        params![now_iso],
    )?;

    // Sau khi hạ hết attempt `running`, mọi `requests` còn `'in_flight'` đều là dòng
    // mồ côi — kể cả dòng do lỗi trước NHAT-KY 124 để lại. Chữa tại chỗ, không migration.
    let _healed = reconcile_active_requests(conn)?;

    Ok(changed)
}

/// Đọc journal của một save, mới nhất trước.
pub fn read_journal(
    conn: &Connection,
    save_id: &SaveId,
    limit: u32,
) -> Result<Vec<JournalEntry>, RecoveryError> {
    let mut stmt = conn.prepare(
        "SELECT attempt_id, save_id, request_id, request_kind, status, started_at,
                finished_at, exchange_count, total_tokens, error_code, error_message,
                committed_revision
           FROM attempt_journal
          WHERE save_id = ?1
          ORDER BY started_at DESC, attempt_id DESC
          LIMIT ?2;",
    )?;

    let rows = stmt.query_map(params![save_id.as_str(), limit as i64], |r| {
        let status_raw: String = r.get(4)?;
        Ok(JournalEntry {
            attempt_id: r.get(0)?,
            save_id: r.get(1)?,
            request_id: r.get(2)?,
            request_kind: r.get(3)?,
            status: AttemptStatus::parse(&status_raw).unwrap_or(AttemptStatus::Failed),
            started_at: r.get(5)?,
            finished_at: r.get(6)?,
            exchange_count: r.get::<_, i64>(7)? as u32,
            total_tokens: r.get::<_, i64>(8)? as u32,
            error_code: r.get(9)?,
            error_message: r.get(10)?,
            committed_revision: r.get::<_, Option<i64>>(11)?.map(|v| v as u64),
        })
    })?;

    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

/// Đọc các exchange của một attempt, theo thứ tự vòng.
pub fn read_exchanges(
    conn: &Connection,
    attempt_id: &str,
) -> Result<Vec<ExchangeRecord>, RecoveryError> {
    let mut stmt = conn.prepare(
        "SELECT exchange_id, attempt_id, round_number, request_payload, response_payload,
                normalized_body, normalization_steps_json, token_count, status, error_code,
                created_at
           FROM ai_exchanges
          WHERE attempt_id = ?1
          ORDER BY round_number ASC;",
    )?;

    let rows = stmt.query_map(params![attempt_id], |r| {
        let steps_raw: Option<String> = r.get(6)?;
        let status_raw: String = r.get(8)?;
        Ok(ExchangeRecord {
            exchange_id: r.get(0)?,
            attempt_id: r.get(1)?,
            round_number: r.get::<_, i64>(2)? as u32,
            request_payload: r.get(3)?,
            response_payload: r.get(4)?,
            normalized_body: r.get(5)?,
            normalization_steps: steps_raw
                .as_deref()
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or_default(),
            token_count: r.get::<_, Option<i64>>(7)?.map(|v| v as u32),
            status: AttemptStatus::parse(&status_raw).unwrap_or(AttemptStatus::Failed),
            error_code: r.get(9)?,
            created_at: r.get(10)?,
        })
    })?;

    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

/// Tìm commit đã xảy ra cho một `request_id` — dùng khi UI mất kết nối giữa lượt.
///
/// Trả `Some(revision)` nếu request đã commit; `None` nếu chưa.
pub fn find_committed_revision(
    conn: &Connection,
    request_id: &RequestId,
) -> Result<Option<u64>, RecoveryError> {
    let rev: Option<Option<i64>> = conn
        .query_row(
            "SELECT committed_revision FROM requests
              WHERE request_id = ?1 AND status = 'committed';",
            params![request_id.as_str()],
            |r| r.get(0),
        )
        .optional()?;

    Ok(rev.flatten().map(|v| v as u64))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::migrations::run_migrations;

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
    fn begin_attempt_writes_journal_and_attempt_row() {
        let conn = setup();
        let attempt_id = begin_attempt(
            &conn,
            &save(),
            &req("req_1"),
            "gameplay",
            1,
            &[0u8; 32],
            0,
            "2026-01-01T00:00:01Z",
        )
        .expect("begin");

        assert_eq!(attempt_id, "att_req_1_1");

        let journal = read_journal(&conn, &save(), 10).expect("journal");
        assert_eq!(journal.len(), 1);
        assert_eq!(journal[0].status, AttemptStatus::Running);
        assert_eq!(journal[0].request_kind, "gameplay");
        assert_eq!(journal[0].exchange_count, 0);
    }

    #[test]
    fn record_exchange_stores_hashes_and_steps_without_content() {
        let conn = setup();
        let attempt_id = begin_attempt(
            &conn,
            &save(),
            &req("req_2"),
            "gameplay",
            1,
            &[0u8; 32],
            0,
            "2026-01-01T00:00:01Z",
        )
        .expect("begin");

        let raw = "```json\n{\"a\":1}\n```";
        let normalized = "{\"a\":1}";
        let steps = vec![NormalizationStep::new("strip_code_fence", 0, "```json\n")];

        record_exchange(
            &conn,
            &attempt_id,
            1,
            "{\"messages\":[]}",
            raw,
            Some(normalized),
            &steps,
            Some(42),
            "2026-01-01T00:00:02Z",
        )
        .expect("record");

        let exchanges = read_exchanges(&conn, &attempt_id).expect("read");
        assert_eq!(exchanges.len(), 1);
        assert_eq!(exchanges[0].round_number, 1);
        assert_eq!(exchanges[0].token_count, Some(42));
        assert_eq!(exchanges[0].normalization_steps.len(), 1);
        assert_eq!(exchanges[0].normalization_steps[0].code, "strip_code_fence");
        // Bước chỉ lưu hash, không lưu nội dung bị bỏ.
        assert_eq!(
            exchanges[0].normalization_steps[0].removed_sha256,
            sha256_hex("```json\n")
        );
        assert_eq!(exchanges[0].normalization_steps[0].removed_len, 8);
    }

    #[test]
    fn finish_attempt_records_terminal_status_and_tokens() {
        let conn = setup();
        let attempt_id = begin_attempt(
            &conn,
            &save(),
            &req("req_3"),
            "gameplay",
            1,
            &[0u8; 32],
            0,
            "2026-01-01T00:00:01Z",
        )
        .expect("begin");
        record_exchange(
            &conn,
            &attempt_id,
            1,
            "req",
            "resp",
            None,
            &[],
            Some(100),
            "2026-01-01T00:00:02Z",
        )
        .expect("record");

        finish_attempt(
            &conn,
            &attempt_id,
            AttemptStatus::Committed,
            None,
            None,
            Some(5),
            "2026-01-01T00:00:03Z",
        )
        .expect("finish");

        let journal = read_journal(&conn, &save(), 10).expect("journal");
        assert_eq!(journal[0].status, AttemptStatus::Committed);
        assert_eq!(journal[0].exchange_count, 1);
        assert_eq!(journal[0].total_tokens, 100);
        assert_eq!(journal[0].committed_revision, Some(5));
        assert!(journal[0].finished_at.is_some());
    }

    #[test]
    fn mark_interrupted_attempts_only_touches_running() {
        let conn = setup();
        let a1 = begin_attempt(
            &conn,
            &save(),
            &req("req_a"),
            "gameplay",
            1,
            &[0u8; 32],
            0,
            "2026-01-01T00:00:01Z",
        )
        .expect("begin a");
        let a2 = begin_attempt(
            &conn,
            &save(),
            &req("req_b"),
            "gameplay",
            2,
            &[0u8; 32],
            0,
            "2026-01-01T00:00:02Z",
        )
        .expect("begin b");
        finish_attempt(
            &conn,
            &a2,
            AttemptStatus::Committed,
            None,
            None,
            Some(2),
            "2026-01-01T00:00:03Z",
        )
        .expect("finish b");

        let marked = mark_interrupted_attempts(&conn, "2026-01-01T00:00:09Z").expect("mark");
        assert_eq!(marked, 1);

        let journal = read_journal(&conn, &save(), 10).expect("journal");
        let by_id: std::collections::BTreeMap<_, _> =
            journal.iter().map(|e| (e.attempt_id.clone(), e)).collect();
        assert_eq!(by_id[&a1].status, AttemptStatus::Interrupted);
        assert_eq!(
            by_id[&a1].error_code.as_deref(),
            Some("APP_CLOSED_MID_TURN")
        );
        assert_eq!(by_id[&a2].status, AttemptStatus::Committed);
    }

    fn requests_status(conn: &Connection, request_id: &str) -> String {
        conn.query_row(
            "SELECT status FROM requests WHERE request_id = ?1;",
            params![request_id],
            |r| r.get(0),
        )
        .expect("requests row")
    }

    #[test]
    fn finish_attempt_publishes_terminal_status_to_requests() {
        // NHAT-KY 124: trước đây `requests` kẹt `in_flight` vĩnh viễn sau mọi lượt hỏng.
        let conn = setup();
        let a = begin_attempt(
            &conn,
            &save(),
            &req("req_fail"),
            "gameplay",
            1,
            &[0u8; 32],
            0,
            "2026-01-01T00:00:01Z",
        )
        .expect("begin");
        assert_eq!(requests_status(&conn, "req_fail"), "in_flight");

        finish_attempt(
            &conn,
            &a,
            AttemptStatus::Failed,
            Some("AI_TIMEOUT"),
            Some("hết thời gian"),
            None,
            "2026-01-01T00:00:05Z",
        )
        .expect("finish failed");

        assert_eq!(requests_status(&conn, "req_fail"), "failed");
    }

    #[test]
    fn finish_attempt_never_downgrades_committed_request() {
        let conn = setup();
        let a = begin_attempt(
            &conn,
            &save(),
            &req("req_ok"),
            "gameplay",
            1,
            &[0u8; 32],
            0,
            "2026-01-01T00:00:01Z",
        )
        .expect("begin");
        finish_attempt(
            &conn,
            &a,
            AttemptStatus::Committed,
            None,
            None,
            Some(1),
            "2026-01-01T00:00:02Z",
        )
        .expect("finish committed");
        assert_eq!(requests_status(&conn, "req_ok"), "committed");

        // Gọi lại lần nữa với trạng thái hỏng (đường dự phòng) không được hạ cấp commit.
        finish_attempt(
            &conn,
            &a,
            AttemptStatus::Failed,
            Some("RETRY"),
            None,
            None,
            "2026-01-01T00:00:03Z",
        )
        .expect("finish failed again");
        assert_eq!(requests_status(&conn, "req_ok"), "committed");
    }

    #[test]
    fn mark_interrupted_attempts_heals_orphaned_in_flight_requests() {
        // Dữ liệu thật có 22 dòng `in_flight` mà attempt tương ứng đã `failed` từ lâu.
        let conn = setup();
        begin_attempt(
            &conn,
            &save(),
            &req("req_dead"),
            "gameplay",
            1,
            &[0u8; 32],
            0,
            "2026-01-01T00:00:01Z",
        )
        .expect("begin");
        // Dựng lại đúng trạng thái cũ: attempt đã kết thúc nhưng requests còn `in_flight`.
        conn.execute("UPDATE turn_attempts SET status = 'failed';", [])
            .expect("attempt failed");
        assert_eq!(requests_status(&conn, "req_dead"), "in_flight");

        mark_interrupted_attempts(&conn, "2026-01-01T00:00:09Z").expect("mark");
        assert_eq!(requests_status(&conn, "req_dead"), "failed");

        // Idempotent: chạy lại không đổi gì.
        assert_eq!(
            mark_interrupted_attempts(&conn, "2026-01-01T00:00:10Z").expect("mark again"),
            0
        );
        assert_eq!(requests_status(&conn, "req_dead"), "failed");
    }

    #[test]
    fn mark_interrupted_attempts_leaves_committed_requests_alone() {
        let conn = setup();
        let a = begin_attempt(
            &conn,
            &save(),
            &req("req_done"),
            "gameplay",
            1,
            &[0u8; 32],
            0,
            "2026-01-01T00:00:01Z",
        )
        .expect("begin");
        finish_attempt(
            &conn,
            &a,
            AttemptStatus::Committed,
            None,
            None,
            Some(1),
            "2026-01-01T00:00:02Z",
        )
        .expect("finish");

        mark_interrupted_attempts(&conn, "2026-01-01T00:00:09Z").expect("mark");
        assert_eq!(requests_status(&conn, "req_done"), "committed");
    }

    #[test]
    fn find_committed_revision_returns_none_for_unknown_request() {
        let conn = setup();
        assert_eq!(
            find_committed_revision(&conn, &req("req_missing")).expect("find"),
            None
        );
    }

    #[test]
    fn find_committed_revision_returns_revision_after_commit() {
        let conn = setup();
        conn.execute(
            "INSERT INTO requests (request_id, save_id, input_fingerprint, request_kind,
                                   expected_base_revision, status, committed_revision, created_at)
             VALUES ('req_done', 'save_1', X'00', 'gameplay', 0, 'committed', 7, '2026-01-01T00:00:00Z');",
            [],
        )
        .expect("insert request");

        assert_eq!(
            find_committed_revision(&conn, &req("req_done")).expect("find"),
            Some(7)
        );
    }

    #[test]
    fn journal_does_not_store_api_key_material() {
        let conn = setup();
        let attempt_id = begin_attempt(
            &conn,
            &save(),
            &req("req_k"),
            "gameplay",
            1,
            &[0u8; 32],
            0,
            "2026-01-01T00:00:01Z",
        )
        .expect("begin");
        // Request payload chứa key giả — journal nhẹ không được chứa nó.
        record_exchange(
            &conn,
            &attempt_id,
            1,
            "{\"authorization\":\"Bearer sk-secret\"}",
            "{}",
            None,
            &[],
            Some(1),
            "2026-01-01T00:00:02Z",
        )
        .expect("record");

        let mut stmt = conn
            .prepare("SELECT attempt_id, save_id, request_id, request_kind, status, error_message FROM attempt_journal;")
            .expect("prepare");
        let rows: Vec<String> = stmt
            .query_map([], |r| {
                let mut s = String::new();
                for i in 0..6 {
                    let v: Option<String> = r.get(i)?;
                    s.push_str(v.as_deref().unwrap_or(""));
                }
                Ok(s)
            })
            .expect("query")
            .map(|r| r.expect("row"))
            .collect();

        for row in rows {
            assert!(!row.contains("sk-secret"), "journal leaked key: {row}");
        }
    }
}
