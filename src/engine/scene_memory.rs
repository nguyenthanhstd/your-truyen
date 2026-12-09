//! Structured scene memory đúng revision (`.plan/18`, `.plan/24`, T56).
//!
//! Hai bảng `scenes` / `scene_participants` khoá theo `(revision, scene_id)` nên trạng
//! thái cảnh đọc lại **đúng** tại revision nền, không bị state hiện tại ghi đè. Hai bất
//! biến cốt tử:
//!
//! 1. Trường structured là authority, `summary` chỉ là cache văn xuôi: summary sai
//!    không được đổi bất kỳ số liệu nào — `fingerprint_scene` bỏ hẳn summary khỏi hash.
//! 2. `deadline_game_time_ms` là **giờ trong truyện**. Không hàm nào ở đây đọc đồng hồ
//!    máy; chỉ lượt chơi (commit) mới được đẩy thời gian, nên đóng/mở ứng dụng không
//!    làm deadline tự chạy.

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use thiserror::Error;

/// Phiên bản chính sách cảnh đang áp. Tăng khi ý nghĩa trường đổi để save cũ đọc đúng.
pub const SCENE_POLICY_VERSION: &str = "scene_policy_v1";

/// Trần ký tự của đoạn tóm tắt văn xuôi — chặn summary phình context/làm hỏng save.
pub const MAX_SCENE_SUMMARY_CHARS: usize = 4000;

#[derive(Debug, Error)]
pub enum SceneError {
    #[error("SQLite error: {0}")]
    Sqlite(String),

    #[error("Tóm tắt cảnh không hợp lệ: {0}")]
    InvalidSummary(String),

    #[error(
        "Cảnh '{scene_id}' đã quá hạn: deadline {deadline_game_time_ms} ms (giờ truyện) <= {now_game_time_ms} ms"
    )]
    DeadlineInPast {
        scene_id: String,
        deadline_game_time_ms: i64,
        now_game_time_ms: i64,
    },

    #[error("Không tìm thấy cảnh '{0}' ở revision đã cho")]
    NotFound(String),

    #[error("Dữ liệu cảnh không hợp lệ: {0}")]
    Domain(String),
}

impl From<rusqlite::Error> for SceneError {
    fn from(error: rusqlite::Error) -> Self {
        SceneError::Sqlite(error.to_string())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ParticipantRole {
    Protagonist,
    Ally,
    Neutral,
    Hostile,
    Bystander,
}

impl ParticipantRole {
    pub const ALL: [Self; 5] = [
        Self::Protagonist,
        Self::Ally,
        Self::Neutral,
        Self::Hostile,
        Self::Bystander,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Protagonist => "protagonist",
            Self::Ally => "ally",
            Self::Neutral => "neutral",
            Self::Hostile => "hostile",
            Self::Bystander => "bystander",
        }
    }

    /// Nhận tên lưu trữ (canonical). Không nhận giá trị lạ.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "protagonist" => Some(Self::Protagonist),
            "ally" => Some(Self::Ally),
            "neutral" => Some(Self::Neutral),
            "hostile" => Some(Self::Hostile),
            "bystander" => Some(Self::Bystander),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopedParticipant {
    pub entity_id: String,
    pub role: ParticipantRole,
    pub activity: String,
    /// Toạ độ trong cảnh; `None` nghĩa là chưa xác định vị trí.
    pub position: Option<(i32, i32)>,
    pub is_present: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SceneGoals {
    pub short_term: Vec<String>,
    pub long_term: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SceneState {
    pub scene_id: String,
    pub location_id: String,
    pub activity: String,
    pub started_at_game_time_ms: i64,
    pub deadline_game_time_ms: Option<i64>,
    pub is_open: bool,
    pub summary: String,
    pub pending_transfer: Option<Value>,
    pub pending_plan: Option<Value>,
    pub goals: SceneGoals,
    /// Đọc ra theo `entity_id` tăng dần để round-trip ổn định.
    pub participants: Vec<ScopedParticipant>,
    pub policy_version: String,
}

/// Đọc cảnh tại **đúng** revision. Cảnh đã đóng vẫn đọc được; không có thì `NotFound`.
pub fn read_scene(
    conn: &Connection,
    revision: i64,
    scene_id: &str,
) -> Result<SceneState, SceneError> {
    let mut stmt = conn.prepare(
        "SELECT location_id, activity, started_at_game_time_ms, deadline_game_time_ms,
                is_open, summary, pending_transfer_json, pending_plan_json,
                goals_json, policy_version
         FROM scenes WHERE revision = ?1 AND scene_id = ?2",
    )?;
    let raw = stmt
        .query_row(params![revision, scene_id], |row| {
            Ok(RawScene {
                location_id: row.get(0)?,
                activity: row.get(1)?,
                started_at_game_time_ms: row.get(2)?,
                deadline_game_time_ms: row.get(3)?,
                is_open: row.get(4)?,
                summary: row.get(5)?,
                pending_transfer_json: row.get(6)?,
                pending_plan_json: row.get(7)?,
                goals_json: row.get(8)?,
                policy_version: row.get(9)?,
            })
        })
        .optional()?;
    let Some(raw) = raw else {
        return Err(SceneError::NotFound(scene_id.to_string()));
    };

    Ok(SceneState {
        scene_id: scene_id.to_string(),
        location_id: raw.location_id,
        activity: raw.activity,
        started_at_game_time_ms: raw.started_at_game_time_ms,
        deadline_game_time_ms: raw.deadline_game_time_ms,
        is_open: raw.is_open != 0,
        summary: raw.summary,
        pending_transfer: decode_optional_json(raw.pending_transfer_json, "pending_transfer_json")?,
        pending_plan: decode_optional_json(raw.pending_plan_json, "pending_plan_json")?,
        goals: parse_goals(&raw.goals_json)?,
        participants: read_participants(conn, revision, scene_id)?,
        policy_version: raw.policy_version,
    })
}

/// Chỉ các cảnh `is_open = 1` tại revision, sắp theo `scene_id`.
pub fn read_open_scenes(conn: &Connection, revision: i64) -> Result<Vec<SceneState>, SceneError> {
    let ids: Vec<String> = {
        let mut stmt = conn.prepare(
            "SELECT scene_id FROM scenes
             WHERE revision = ?1 AND is_open = 1
             ORDER BY scene_id ASC",
        )?;
        let rows = stmt.query_map(params![revision], |row| row.get::<_, String>(0))?;
        rows.collect::<Result<Vec<_>, _>>()?
    };
    ids.iter()
        .map(|scene_id| read_scene(conn, revision, scene_id))
        .collect()
}

/// Ghi cảnh (cả dòng `scenes` lẫn tham gia) trong một transaction của connection này.
pub fn write_scene(conn: &Connection, revision: i64, scene: &SceneState) -> Result<(), SceneError> {
    let tx = conn.unchecked_transaction()?;
    write_scene_in_tx(&tx, revision, scene)?;
    tx.commit()?;
    Ok(())
}

/// Ghi cảnh trong transaction do caller sở hữu — dùng để commit cùng state/events.
pub fn write_scene_in_tx(
    tx: &Transaction<'_>,
    revision: i64,
    scene: &SceneState,
) -> Result<(), SceneError> {
    validate_scene(revision, scene)?;
    let goals_json = encode_json(&serde_json::to_value(&scene.goals), "goals_json")?;
    let transfer_json =
        encode_optional_json(scene.pending_transfer.as_ref(), "pending_transfer_json")?;
    let plan_json = encode_optional_json(scene.pending_plan.as_ref(), "pending_plan_json")?;

    tx.execute(
        "INSERT INTO scenes (
             revision, scene_id, location_id, activity, started_at_game_time_ms,
             deadline_game_time_ms, is_open, summary, pending_transfer_json,
             pending_plan_json, goals_json, policy_version
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
         ON CONFLICT(revision, scene_id) DO UPDATE SET
             location_id = excluded.location_id,
             activity = excluded.activity,
             started_at_game_time_ms = excluded.started_at_game_time_ms,
             deadline_game_time_ms = excluded.deadline_game_time_ms,
             is_open = excluded.is_open,
             summary = excluded.summary,
             pending_transfer_json = excluded.pending_transfer_json,
             pending_plan_json = excluded.pending_plan_json,
             goals_json = excluded.goals_json,
             policy_version = excluded.policy_version",
        params![
            revision,
            scene.scene_id,
            scene.location_id,
            scene.activity,
            scene.started_at_game_time_ms,
            scene.deadline_game_time_ms,
            i64::from(scene.is_open),
            scene.summary,
            transfer_json,
            plan_json,
            goals_json,
            scene.policy_version,
        ],
    )?;

    tx.execute(
        "DELETE FROM scene_participants WHERE revision = ?1 AND scene_id = ?2",
        params![revision, scene.scene_id],
    )?;
    let mut stmt = tx.prepare(
        "INSERT INTO scene_participants (
             revision, scene_id, entity_id, role, activity, position_x, position_y, is_present
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
    )?;
    for participant in &scene.participants {
        let (x, y) = match participant.position {
            Some((x, y)) => (Some(x), Some(y)),
            None => (None, None),
        };
        stmt.execute(params![
            revision,
            scene.scene_id,
            participant.entity_id,
            participant.role.as_str(),
            participant.activity,
            x,
            y,
            i64::from(participant.is_present),
        ])?;
    }
    Ok(())
}

/// Vân tay ổn định của phần structured — **không** chứa `summary`.
///
/// Nhờ vậy hai cảnh chỉ khác đoạn tóm tắt văn xuôi cho ra cùng một fingerprint.
pub fn fingerprint_scene(scene: &SceneState) -> String {
    let mut buf = String::with_capacity(512);
    push_text_field(&mut buf, "policy_version", &scene.policy_version);
    push_text_field(&mut buf, "scene_id", &scene.scene_id);
    push_text_field(&mut buf, "location_id", &scene.location_id);
    push_text_field(&mut buf, "activity", &scene.activity);
    buf.push_str(&format!(
        "started_at_game_time_ms={}\n",
        scene.started_at_game_time_ms
    ));
    match scene.deadline_game_time_ms {
        Some(ms) => buf.push_str(&format!("deadline_game_time_ms={ms}\n")),
        None => buf.push_str("deadline_game_time_ms=none\n"),
    }
    buf.push_str(&format!("is_open={}\n", i64::from(scene.is_open)));
    push_json_field(
        &mut buf,
        "goals.short_term",
        &serde_json::json!(scene.goals.short_term),
    );
    push_json_field(
        &mut buf,
        "goals.long_term",
        &serde_json::json!(scene.goals.long_term),
    );
    match &scene.pending_transfer {
        Some(value) => push_json_field(&mut buf, "pending_transfer", value),
        None => buf.push_str("pending_transfer=none\n"),
    }
    match &scene.pending_plan {
        Some(value) => push_json_field(&mut buf, "pending_plan", value),
        None => buf.push_str("pending_plan=none\n"),
    }

    let mut participants: Vec<&ScopedParticipant> = scene.participants.iter().collect();
    participants.sort_by(|a, b| a.entity_id.cmp(&b.entity_id));
    for participant in participants {
        let entry = serde_json::json!({
            "entity_id": participant.entity_id,
            "role": participant.role.as_str(),
            "activity": participant.activity,
            "position": participant.position.map(|(x, y)| vec![x, y]),
            "is_present": participant.is_present,
        });
        push_json_field(&mut buf, "participant", &entry);
    }

    Sha256::digest(buf.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Quyết định "cảnh còn hạn" theo **giờ truyện do lượt chơi cấp**.
///
/// Hàm này là đường duy nhất được phép coi một deadline là đã qua; `read_scene` /
/// `write_scene` không bao giờ gọi nó, nên việc mở lại save không làm cảnh tự đóng.
pub fn ensure_deadline_still_open(
    scene: &SceneState,
    game_now_time_ms: i64,
) -> Result<(), SceneError> {
    if let Some(deadline) = scene.deadline_game_time_ms
        && deadline <= game_now_time_ms
    {
        return Err(SceneError::DeadlineInPast {
            scene_id: scene.scene_id.clone(),
            deadline_game_time_ms: deadline,
            now_game_time_ms: game_now_time_ms,
        });
    }
    Ok(())
}

struct RawScene {
    location_id: String,
    activity: String,
    started_at_game_time_ms: i64,
    deadline_game_time_ms: Option<i64>,
    is_open: i64,
    summary: String,
    pending_transfer_json: Option<String>,
    pending_plan_json: Option<String>,
    goals_json: String,
    policy_version: String,
}

fn read_participants(
    conn: &Connection,
    revision: i64,
    scene_id: &str,
) -> Result<Vec<ScopedParticipant>, SceneError> {
    let mut stmt = conn.prepare(
        "SELECT entity_id, role, activity, position_x, position_y, is_present
         FROM scene_participants WHERE revision = ?1 AND scene_id = ?2
         ORDER BY entity_id ASC",
    )?;
    let rows = stmt.query_map(params![revision, scene_id], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, Option<i64>>(3)?,
            row.get::<_, Option<i64>>(4)?,
            row.get::<_, i64>(5)?,
        ))
    })?;

    let mut participants = Vec::new();
    for row in rows {
        let (entity_id, role, activity, x, y, is_present) = row?;
        let position = match (x, y) {
            (Some(x), Some(y)) => Some((
                i32::try_from(x)
                    .map_err(|_| SceneError::Domain(format!("position_x ngoài i32: {x}")))?,
                i32::try_from(y)
                    .map_err(|_| SceneError::Domain(format!("position_y ngoài i32: {y}")))?,
            )),
            (None, None) => None,
            _ => {
                return Err(SceneError::Domain(format!(
                    "người tham gia '{entity_id}' có position_x/position_y lệch NULL"
                )));
            }
        };
        participants.push(ScopedParticipant {
            // Vai trò lạ (save cũ/viết tay) không được làm hỏng cảnh: coi là bystander.
            role: ParticipantRole::parse(&role).unwrap_or(ParticipantRole::Bystander),
            entity_id,
            activity,
            position,
            is_present: is_present != 0,
        });
    }
    Ok(participants)
}

fn validate_scene(revision: i64, scene: &SceneState) -> Result<(), SceneError> {
    if revision < 0 {
        return Err(SceneError::Domain(format!(
            "revision phải >= 0, nhận {revision}"
        )));
    }
    if scene.scene_id.trim().is_empty() {
        return Err(SceneError::Domain("scene_id không được rỗng".to_string()));
    }
    if scene.location_id.trim().is_empty() {
        return Err(SceneError::Domain(
            "location_id không được rỗng".to_string(),
        ));
    }
    if scene.policy_version.trim().is_empty() {
        return Err(SceneError::Domain(
            "policy_version không được rỗng".to_string(),
        ));
    }
    if scene.started_at_game_time_ms < 0 {
        return Err(SceneError::Domain(format!(
            "started_at_game_time_ms phải >= 0, nhận {}",
            scene.started_at_game_time_ms
        )));
    }
    validate_summary(&scene.summary)?;

    let mut seen = std::collections::HashSet::with_capacity(scene.participants.len());
    for participant in &scene.participants {
        if participant.entity_id.trim().is_empty() {
            return Err(SceneError::Domain(
                "entity_id của người tham gia không được rỗng".to_string(),
            ));
        }
        if !seen.insert(participant.entity_id.as_str()) {
            return Err(SceneError::Domain(format!(
                "người tham gia '{}' xuất hiện hai lần trong cùng cảnh",
                participant.entity_id
            )));
        }
    }
    Ok(())
}

fn validate_summary(summary: &str) -> Result<(), SceneError> {
    if summary.contains('\0') {
        return Err(SceneError::InvalidSummary(
            "chứa ký tự NUL không lưu được vào SQLite TEXT".to_string(),
        ));
    }
    let chars = summary.chars().count();
    if chars > MAX_SCENE_SUMMARY_CHARS {
        return Err(SceneError::InvalidSummary(format!(
            "{chars} ký tự vượt trần {MAX_SCENE_SUMMARY_CHARS}"
        )));
    }
    Ok(())
}

fn encode_json(
    value: &Result<Value, serde_json::Error>,
    column: &str,
) -> Result<String, SceneError> {
    let value = value
        .as_ref()
        .map_err(|error| SceneError::Domain(format!("{column} không serialize được: {error}")))?;
    serde_json::to_string(value)
        .map_err(|error| SceneError::Domain(format!("{column} không serialize được: {error}")))
}

fn encode_optional_json(value: Option<&Value>, column: &str) -> Result<Option<String>, SceneError> {
    match value {
        None => Ok(None),
        Some(value) => serde_json::to_string(value)
            .map(Some)
            .map_err(|error| SceneError::Domain(format!("{column} không serialize được: {error}"))),
    }
}

fn decode_optional_json(raw: Option<String>, column: &str) -> Result<Option<Value>, SceneError> {
    match raw {
        None => Ok(None),
        Some(text) if text.trim().is_empty() => Ok(None),
        Some(text) => serde_json::from_str(&text).map(Some).map_err(|error| {
            SceneError::Domain(format!("{column} không phải JSON hợp lệ: {error}"))
        }),
    }
}

/// `goals_json` chấp nhận cả dạng object mới lẫn `'[]'`/mảng chuỗi của save cũ.
fn parse_goals(raw: &str) -> Result<SceneGoals, SceneError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "null" {
        return Ok(SceneGoals::default());
    }
    let value: Value = serde_json::from_str(trimmed).map_err(|error| {
        SceneError::Domain(format!("goals_json không phải JSON hợp lệ: {error}"))
    })?;
    match value {
        Value::Null => Ok(SceneGoals::default()),
        Value::Array(items) => {
            let mut goals = SceneGoals::default();
            for item in items {
                match item {
                    Value::String(text) => goals.short_term.push(text),
                    other => {
                        return Err(SceneError::Domain(format!(
                            "phần tử goals_json phải là chuỗi, gặp {other}"
                        )));
                    }
                }
            }
            Ok(goals)
        }
        Value::Object(_) => serde_json::from_value(value).map_err(|error| {
            SceneError::Domain(format!("goals_json không khớp SceneGoals: {error}"))
        }),
        other => Err(SceneError::Domain(format!(
            "goals_json phải là object hoặc mảng, gặp {other}"
        ))),
    }
}

fn push_text_field(buf: &mut String, name: &str, value: &str) {
    buf.push_str(name);
    buf.push('=');
    match serde_json::to_string(value) {
        Ok(encoded) => buf.push_str(&encoded),
        Err(_) => buf.push_str("\"\""),
    }
    buf.push('\n');
}

fn push_json_field(buf: &mut String, name: &str, value: &Value) {
    buf.push_str(name);
    buf.push('=');
    match serde_json::to_string(value) {
        Ok(encoded) => buf.push_str(&encoded),
        Err(_) => buf.push_str("null"),
    }
    buf.push('\n');
}
