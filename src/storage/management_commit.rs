//! Giao dịch quản trị ngoài lượt chơi (T44): sửa hồ sơ nhân vật, đổi mức chơi, nhập lore.
//!
//! Khác với [`crate::storage::turn_commit`], giao dịch này **không** tăng `turn_counter`
//! và **không** đẩy `game_time_ms` — nghiệm thu T44 yêu cầu "profile edit không đổi stats
//! hoặc thời gian". Nhưng nó **vẫn phải** nâng revision theo đúng cách của một revision
//! thật: đăng ký `world_state_revisions` và chụp đủ **toàn bộ** bảng theo revision
//! (NHAT-KY 166, F23). Trước đây tầng này chỉ ghi đúng bảng của thay đổi đang làm, nên
//! mọi bảng khác thiếu dòng ở revision mới; `snapshot_reader` lọc `WHERE revision = ?1`
//! và trả **rỗng trong im lặng**, khiến panel Trạng thái, túi đồ, quan hệ, kỹ năng trắng
//! trơn chỉ vì người chơi vừa cộng một điểm thuộc tính.
//!
//! Chặn chỉnh khi lượt đang chạy: trạng thái "lượt đang chạy" được truyền vào qua tham
//! số `turn_in_flight` thay vì suy đoán từ `requests.status`, vì cột đó chỉ phản ánh
//! **request** gần nhất (được `begin_attempt` đặt `'in_flight'` và được
//! `finish_attempt`/`mark_interrupted_attempts` chốt lại trạng thái cuối — NHAT-KY 124),
//! không phải một cờ "đang chạy" mà tầng này được phép tin.

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use crate::domain::character_profile::{
    CharacterProfile, MeasurementMm, ProfileError, ProfileField, WeightGram,
};
use crate::domain::difficulty::{
    DIFFICULTY_POLICY_VERSION_SETTING_KEY, DIFFICULTY_PRESET_SETTING_KEY,
    DIFFICULTY_PROFILE_SETTING_KEY, DifficultyPreset, DifficultyProfile,
};
use crate::domain::ids::{EntityId, Revision};
use crate::storage::migrations::chrono_now_iso;

/// Lỗi khi thực hiện giao dịch quản trị.
#[derive(Debug, thiserror::Error)]
pub enum ManagementCommitError {
    #[error("Lỗi SQLite: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("Hồ sơ không hợp lệ: {0}")]
    Profile(#[from] ProfileError),

    #[error("Không tìm thấy save_meta")]
    SaveMetaMissing,

    #[error("Không thể chỉnh hồ sơ khi lượt chơi đang chạy")]
    TurnInFlight,

    #[error("Không tìm thấy nhân vật '{0}'")]
    UnknownCharacter(String),

    #[error("Xung đột revision: mong đợi {expected}, thực tế {actual}")]
    RevisionConflict { expected: u64, actual: u64 },

    #[error("Không có trường nào thay đổi, không tạo revision mới")]
    NoChanges,

    #[error("Không đủ điểm thuộc tính: cần {needed}, còn {available}")]
    NotEnoughPoints { needed: u64, available: u64 },

    #[error("Điểm thuộc tính vượt giới hạn an toàn")]
    AttributeOverflow,
}

/// Một thay đổi quản trị ngoài lượt chơi.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManagementChange {
    /// Sửa hồ sơ nhân vật (T44).
    ProfileEdit(CharacterProfile),
    /// Đổi preset mức độ chơi của save (T53). Không áp hồi tố: revision cũ giữ
    /// đúng preset đã ghi trong `difficulty_profiles_by_revision`.
    DifficultyChange(DifficultyPreset),
    /// Cộng `amount` điểm chưa tiêu vào một trong bốn thuộc tính gốc (kiểu MU Online).
    ///
    /// Đây **không** phải một lượt chơi: không gọi AI, không trôi thời gian, không đụng
    /// `turn_counter`. Chỉ đổi 4 cột thuộc tính + `unspent_points`, rồi tính lại 7 chỉ số
    /// dẫn xuất bằng [`crate::domain::attributes::refresh_derived`] — bất biến "chỉ số
    /// dẫn xuất luôn suy lại, không bao giờ `+=`".
    AttributeSpend {
        character_id: EntityId,
        kind: crate::domain::attributes::AttributeKind,
        amount: u64,
    },
}

impl ManagementChange {
    /// Nhãn ngắn dùng cho `save_revisions.summary`.
    fn summary(&self, changed_fields: &[ProfileField]) -> String {
        match self {
            Self::ProfileEdit(profile) => {
                let fields: Vec<&str> = changed_fields.iter().map(|field| field.as_str()).collect();
                format!(
                    "Chỉnh hồ sơ nhân vật {}: {}",
                    profile.character_id.as_str(),
                    fields.join(", ")
                )
            }
            Self::DifficultyChange(preset) => {
                format!("Đổi mức độ chơi sang {}", preset.display_name())
            }
            Self::AttributeSpend {
                character_id,
                kind,
                amount,
            } => format!(
                "Cộng {amount} điểm vào {} của {}",
                kind.label_vi(),
                character_id.as_str()
            ),
        }
    }
}

/// Kết quả một giao dịch quản trị đã commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagementCommitOutcome {
    /// Revision mới sau khi commit.
    pub revision: Revision,
    /// Các trường hồ sơ đã thay đổi.
    pub changed_fields: Vec<ProfileField>,
}

/// Đọc hồ sơ nhân vật ở trạng thái hiện tại. Trả `None` nếu chưa có bản ghi.
pub fn read_character_profile(
    conn: &Connection,
    character_id: &EntityId,
) -> Result<Option<CharacterProfile>, ManagementCommitError> {
    let row = conn
        .query_row(
            "SELECT e.name, p.height_mm, p.weight_g, p.physique, p.personality, p.origin, p.background
             FROM entities e
             LEFT JOIN character_profiles p ON p.character_id = e.entity_id
             WHERE e.entity_id = ?1;",
            params![character_id.as_str()],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<i64>>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, Option<String>>(6)?,
                ))
            },
        )
        .optional()?;

    let Some((name, height_mm, weight_g, physique, personality, origin, background)) = row else {
        return Ok(None);
    };

    let mut profile = CharacterProfile::new(character_id.clone(), name);
    profile.height = match height_mm {
        Some(mm) => Some(MeasurementMm::new(u32::try_from(mm).map_err(|_| {
            ProfileError::MeasurementOutOfBounds {
                field: "height",
                value: u64::try_from(mm).unwrap_or(u64::MAX),
                max: u64::from(crate::domain::character_profile::MAX_HEIGHT_MM),
            }
        })?)?),
        None => None,
    };
    profile.weight = match weight_g {
        Some(g) => Some(WeightGram::new(u32::try_from(g).map_err(|_| {
            ProfileError::MeasurementOutOfBounds {
                field: "weight",
                value: u64::try_from(g).unwrap_or(u64::MAX),
                max: u64::from(crate::domain::character_profile::MAX_WEIGHT_G),
            }
        })?)?),
        None => None,
    };
    profile.physique = physique;
    profile.personality = personality;
    profile.origin = origin;
    profile.background = background.unwrap_or_default();
    Ok(Some(profile))
}

/// Thực hiện một thay đổi quản trị trong giao dịch `IMMEDIATE`.
///
/// `turn_in_flight` do tầng gọi truyền vào: `true` thì từ chối ngay, không mở giao dịch.
pub fn commit_management_change(
    conn: &mut Connection,
    change: &ManagementChange,
    turn_in_flight: bool,
) -> Result<ManagementCommitOutcome, ManagementCommitError> {
    if turn_in_flight {
        return Err(ManagementCommitError::TurnInFlight);
    }

    // Validate trước khi mở giao dịch để lỗi rẻ không giữ khóa ghi.
    if let ManagementChange::ProfileEdit(profile) = change {
        profile.validate()?;
    }

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    let current_rev: Option<i64> = tx
        .query_row(
            "SELECT revision FROM save_meta WHERE rowid = (SELECT MIN(rowid) FROM save_meta);",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let Some(current_rev) = current_rev else {
        return Err(ManagementCommitError::SaveMetaMissing);
    };
    let current_rev =
        Revision::try_from(current_rev).map_err(|_| ManagementCommitError::RevisionConflict {
            expected: 0,
            actual: u64::try_from(current_rev).unwrap_or(0),
        })?;

    let new_rev =
        current_rev
            .checked_next()
            .map_err(|_| ManagementCommitError::RevisionConflict {
                expected: current_rev.as_u64(),
                actual: u64::MAX,
            })?;
    let new_rev_i64 =
        new_rev
            .try_to_i64()
            .map_err(|_| ManagementCommitError::RevisionConflict {
                expected: current_rev.as_u64(),
                actual: new_rev.as_u64(),
            })?;
    let now = chrono_now_iso();

    // 1. Đăng ký revision mới **trước** mọi bảng theo revision: các bảng đó có khóa
    //    ngoại tới `world_state_revisions`, và bước chép dòng chỉ nhìn thấy revision đã
    //    đăng ký. Đồng hồ **không** đổi — chỉ mượn giá trị `game_time_ms` hiện hành.
    register_management_revision(&tx, new_rev_i64)?;

    // 2. Chụp trạng thái đang sống sang revision mới **trước** khi áp thay đổi, để bước
    //    áp chỉ việc ghi đè đúng bảng của nó (`INSERT OR REPLACE`) thay vì đụng khóa
    //    duy nhất của bản chụp.
    crate::storage::turn_commit::snapshot_per_revision(&tx, new_rev)?;
    crate::storage::turn_commit::copy_rows_from_previous(
        &tx,
        new_rev_i64,
        "character_profiles_by_revision",
        "revision, character_id, height_mm, weight_g, physique, personality, origin, background",
    )?;

    let mut changed_fields = Vec::new();
    match change {
        ManagementChange::ProfileEdit(profile) => {
            changed_fields = apply_profile_edit(&tx, profile, new_rev_i64, &now)?;
        }
        ManagementChange::DifficultyChange(preset) => {
            apply_difficulty_change(&tx, *preset, new_rev_i64)?;
        }
        ManagementChange::AttributeSpend {
            character_id,
            kind,
            amount,
        } => {
            apply_attribute_spend(&tx, character_id, *kind, *amount, new_rev_i64)?;
        }
    }

    tx.execute(
        "UPDATE save_meta SET revision = ?1, updated_at = ?2
         WHERE rowid = (SELECT MIN(rowid) FROM save_meta);",
        params![new_rev_i64, now],
    )?;

    tx.execute(
        "INSERT INTO save_revisions (revision, committed_at, request_id, turn_id, summary)
         VALUES (?1, ?2, NULL, NULL, ?3);",
        params![new_rev_i64, now, change.summary(&changed_fields)],
    )?;

    tx.commit()?;

    Ok(ManagementCommitOutcome {
        revision: new_rev,
        changed_fields,
    })
}

/// Đăng ký `new_rev` trong `world_state_revisions` mà **không** nhích đồng hồ thế giới.
///
/// Khác [`crate::storage::turn_commit`] (nơi `advance_save_revision` vừa đăng ký vừa
/// tăng `turn_counter`), giao dịch quản trị chỉ cần dòng đăng ký: thiếu nó thì
/// `copy_rows_from_previous` không tìm được revision liền trước và `turn_rewind` để lại
/// lịch sử treo.
fn register_management_revision(
    tx: &rusqlite::Transaction<'_>,
    new_rev_i64: i64,
) -> Result<(), ManagementCommitError> {
    let game_ms: String = tx.query_row(
        "SELECT COALESCE((SELECT setting_value FROM world_settings WHERE setting_key = 'game_time_ms'), '0');",
        [],
        |r| r.get(0),
    )?;
    let game_ms: i64 = game_ms.parse().unwrap_or(0);
    tx.execute(
        "INSERT INTO world_state_revisions (revision, game_time_ms) VALUES (?1, ?2)
         ON CONFLICT(revision) DO UPDATE SET game_time_ms = excluded.game_time_ms;",
        params![new_rev_i64, game_ms],
    )?;
    Ok(())
}

/// Ghi hồ sơ nhân vật ở `revision` mới và trả về danh sách trường đã đổi.
fn apply_profile_edit(
    tx: &rusqlite::Transaction<'_>,
    profile: &CharacterProfile,
    new_rev_i64: i64,
    now: &str,
) -> Result<Vec<ProfileField>, ManagementCommitError> {
    let exists: Option<i64> = tx
        .query_row(
            "SELECT 1 FROM characters WHERE character_id = ?1;",
            params![profile.character_id.as_str()],
            |r| r.get(0),
        )
        .optional()?;
    if exists.is_none() {
        return Err(ManagementCommitError::UnknownCharacter(
            profile.character_id.as_str().to_string(),
        ));
    }

    let previous = read_character_profile(tx, &profile.character_id)?
        .unwrap_or_else(|| CharacterProfile::new(profile.character_id.clone(), String::new()));
    let diff = previous.diff(profile)?;
    if diff.is_empty() {
        return Err(ManagementCommitError::NoChanges);
    }

    if previous.name != profile.name {
        tx.execute(
            "UPDATE entities SET name = ?1 WHERE entity_id = ?2;",
            params![profile.name, profile.character_id.as_str()],
        )?;
    }

    let height_mm = profile.height.map(|h| i64::from(h.as_mm()));
    let weight_g = profile.weight.map(|w| i64::from(w.as_g()));
    tx.execute(
        "INSERT INTO character_profiles
             (character_id, height_mm, weight_g, physique, personality, origin, background, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(character_id) DO UPDATE SET
             height_mm = excluded.height_mm,
             weight_g = excluded.weight_g,
             physique = excluded.physique,
             personality = excluded.personality,
             origin = excluded.origin,
             background = excluded.background,
             updated_at = excluded.updated_at;",
        params![
            profile.character_id.as_str(),
            height_mm,
            weight_g,
            profile.physique,
            profile.personality,
            profile.origin,
            profile.background,
            now,
        ],
    )?;

    tx.execute(
        "INSERT OR REPLACE INTO character_profiles_by_revision
             (revision, character_id, height_mm, weight_g, physique, personality, origin, background)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8);",
        params![
            new_rev_i64,
            profile.character_id.as_str(),
            height_mm,
            weight_g,
            profile.physique,
            profile.personality,
            profile.origin,
            profile.background,
        ],
    )?;

    Ok(diff.changed_fields)
}

/// Cộng điểm thuộc tính vào một nhân vật (kiểu MU Online) và tính lại chỉ số dẫn xuất.
///
/// Chỉ đổi 5 cột thuộc tính của `character_stats`, rồi ghi **một dòng đầy đủ** vào
/// `character_stats_by_revision` ở revision mới. Ghi dòng đó là bắt buộc: `turn_rewind`
/// dựng lại chỉ số từ `character_stats_by_revision`, nếu thiếu thì lần tua về sau khi
/// cộng điểm sẽ trả nhân vật về thuộc tính cũ và **mất điểm đã tiêu**.
fn apply_attribute_spend(
    tx: &rusqlite::Transaction<'_>,
    character_id: &EntityId,
    kind: crate::domain::attributes::AttributeKind,
    amount: u64,
    new_rev_i64: i64,
) -> Result<(), ManagementCommitError> {
    if amount == 0 {
        return Err(ManagementCommitError::NoChanges);
    }

    let row = tx
        .query_row(
            "SELECT hp, max_hp, qi, max_qi, stamina, max_stamina, attack, defense,
                    accuracy, evasion, cultivation_progress,
                    strength, agility, vitality, energy, unspent_points
               FROM character_stats WHERE character_id = ?1;",
            params![character_id.as_str()],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, i64>(6)?,
                    r.get::<_, i64>(7)?,
                    r.get::<_, i64>(8)?,
                    r.get::<_, i64>(9)?,
                    r.get::<_, i64>(10)?,
                    r.get::<_, i64>(11)?,
                    r.get::<_, i64>(12)?,
                    r.get::<_, i64>(13)?,
                    r.get::<_, i64>(14)?,
                    r.get::<_, i64>(15)?,
                ))
            },
        )
        .optional()?
        .ok_or_else(|| {
            ManagementCommitError::UnknownCharacter(character_id.as_str().to_string())
        })?;

    let to_u64 = |v: i64| u64::try_from(v).unwrap_or(0);
    let unspent = to_u64(row.15);
    if amount > unspent {
        return Err(ManagementCommitError::NotEnoughPoints {
            needed: amount,
            available: unspent,
        });
    }

    let mut attributes = crate::domain::attributes::Attributes::new(
        to_u64(row.11),
        to_u64(row.12),
        to_u64(row.13),
        to_u64(row.14),
    );
    if !attributes.add(kind, amount) {
        return Err(ManagementCommitError::AttributeOverflow);
    }

    // Cấp tu luyện dùng cho công thức dẫn xuất: lấy dòng `cultivation_state` mới nhất.
    // Đọc trực tiếp ở đây thay vì qua `snapshot_reader` (hàm đó riêng tư và đòi revision).
    let level: u32 = tx
        .query_row(
            "SELECT stage FROM cultivation_state
              WHERE character_id = ?1 ORDER BY revision DESC LIMIT 1;",
            params![character_id.as_str()],
            |r| r.get::<_, i64>(0),
        )
        .optional()?
        .map_or(1, |s| u32::try_from(s.max(1)).unwrap_or(1));

    let mut stats = crate::domain::character::CharacterStats {
        hp: to_u64(row.0),
        max_hp: to_u64(row.1),
        qi: to_u64(row.2),
        max_qi: to_u64(row.3),
        stamina: to_u64(row.4),
        max_stamina: to_u64(row.5),
        attack: to_u64(row.6),
        defense: to_u64(row.7),
        accuracy: to_u64(row.8),
        evasion: to_u64(row.9),
        cultivation_progress: to_u64(row.10),
        strength: attributes.strength,
        agility: attributes.agility,
        vitality: attributes.vitality,
        energy: attributes.energy,
        unspent_points: unspent - amount,
    };
    crate::domain::attributes::refresh_derived(&mut stats, level);

    let to_i64 = |v: u64| i64::try_from(v).unwrap_or(i64::MAX);
    tx.execute(
        "UPDATE character_stats SET
            hp = ?2, max_hp = ?3, qi = ?4, max_qi = ?5, stamina = ?6, max_stamina = ?7,
            attack = ?8, defense = ?9, accuracy = ?10, evasion = ?11,
            strength = ?12, agility = ?13, vitality = ?14, energy = ?15, unspent_points = ?16
          WHERE character_id = ?1;",
        params![
            character_id.as_str(),
            to_i64(stats.hp),
            to_i64(stats.max_hp),
            to_i64(stats.qi),
            to_i64(stats.max_qi),
            to_i64(stats.stamina),
            to_i64(stats.max_stamina),
            to_i64(stats.attack),
            to_i64(stats.defense),
            to_i64(stats.accuracy),
            to_i64(stats.evasion),
            to_i64(stats.strength),
            to_i64(stats.agility),
            to_i64(stats.vitality),
            to_i64(stats.energy),
            to_i64(stats.unspent_points),
        ],
    )?;

    tx.execute(
        "INSERT OR REPLACE INTO character_stats_by_revision
             (revision, character_id, hp, max_hp, qi, max_qi, stamina, max_stamina,
              attack, defense, accuracy, evasion, cultivation_progress,
              strength, agility, vitality, energy, unspent_points)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18);",
        params![
            new_rev_i64,
            character_id.as_str(),
            to_i64(stats.hp),
            to_i64(stats.max_hp),
            to_i64(stats.qi),
            to_i64(stats.max_qi),
            to_i64(stats.stamina),
            to_i64(stats.max_stamina),
            to_i64(stats.attack),
            to_i64(stats.defense),
            to_i64(stats.accuracy),
            to_i64(stats.evasion),
            to_i64(stats.cultivation_progress),
            to_i64(stats.strength),
            to_i64(stats.agility),
            to_i64(stats.vitality),
            to_i64(stats.energy),
            to_i64(stats.unspent_points),
        ],
    )?;

    Ok(())
}

/// Ghi preset mức độ chơi mới. Chỉ đổi `world_settings` (giá trị hiện hành) và thêm
/// một dòng ảnh chụp theo revision — **không** đụng stats, `game_time_ms` hay RNG.
fn apply_difficulty_change(
    tx: &rusqlite::Transaction<'_>,
    preset: DifficultyPreset,
    new_rev_i64: i64,
) -> Result<(), ManagementCommitError> {
    let current: Option<String> = tx
        .query_row(
            "SELECT setting_value FROM world_settings WHERE setting_key = ?1;",
            params![DIFFICULTY_PRESET_SETTING_KEY],
            |r| r.get(0),
        )
        .optional()?;

    if current.as_deref() == Some(preset.as_setting_key()) {
        return Err(ManagementCommitError::NoChanges);
    }

    let profile = DifficultyProfile::for_preset(preset);

    tx.execute(
        "INSERT INTO world_settings (setting_key, setting_value) VALUES (?1, ?2)
         ON CONFLICT(setting_key) DO UPDATE SET setting_value = excluded.setting_value;",
        params![DIFFICULTY_PRESET_SETTING_KEY, preset.as_setting_key()],
    )?;
    tx.execute(
        "INSERT INTO world_settings (setting_key, setting_value) VALUES (?1, ?2)
         ON CONFLICT(setting_key) DO UPDATE SET setting_value = excluded.setting_value;",
        params![
            DIFFICULTY_PROFILE_SETTING_KEY,
            serde_json::json!({
                "policy_version": profile.policy_version,
                "preset": profile.preset,
                "display_name": profile.display_name,
                "damage_received_multiplier": profile.damage_received_multiplier,
                "cultivation_speed_multiplier": profile.cultivation_speed_multiplier,
                "retreat_penalty": profile.retreat_penalty,
                "resource_budget_multiplier": profile.resource_budget_multiplier,
            })
            .to_string()
        ],
    )?;
    tx.execute(
        "INSERT INTO world_settings (setting_key, setting_value) VALUES (?1, ?2)
         ON CONFLICT(setting_key) DO UPDATE SET setting_value = excluded.setting_value;",
        params![
            DIFFICULTY_POLICY_VERSION_SETTING_KEY,
            profile.policy_version
        ],
    )?;

    tx.execute(
        "INSERT OR REPLACE INTO difficulty_profiles_by_revision
             (revision, preset, policy_version, damage_received_multiplier,
              cultivation_speed_multiplier, resource_budget_multiplier, retreat_penalty)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7);",
        params![
            new_rev_i64,
            preset.as_setting_key(),
            profile.policy_version,
            f64::from(profile.damage_received_multiplier),
            f64::from(profile.cultivation_speed_multiplier),
            f64::from(profile.resource_budget_multiplier),
            i64::try_from(profile.retreat_penalty).unwrap_or(i64::MAX),
        ],
    )?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::migrations::run_migrations;

    fn fresh_db() -> Connection {
        let mut conn = Connection::open_in_memory().expect("open in-memory db");
        conn.pragma_update(None, "foreign_keys", "ON")
            .expect("enable foreign keys");
        run_migrations(&mut conn).expect("run migrations");
        conn.execute(
            "INSERT INTO save_meta (
                 save_id, schema_version, revision, turn_counter,
                 created_at, updated_at, lineage_root_id, branch_kind
             ) VALUES ('save_1', ?1, 1, 0, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', 'save_1', 'root');",
            params![crate::storage::migrations::CURRENT_SCHEMA_VERSION],
        )
        .expect("insert save_meta");
        conn.execute(
            "INSERT INTO entities (entity_id, kind, name, description) VALUES ('player_1', 'character', 'Lâm Phong', '');",
            [],
        )
        .expect("insert entity");
        conn.execute(
            "INSERT INTO entities (entity_id, kind, name, description) VALUES ('loc_sect_gate', 'location', 'Sơn Môn', '');",
            [],
        )
        .expect("insert location entity");
        conn.execute(
            "INSERT INTO locations (location_id, name, description, danger_level)
             VALUES ('loc_sect_gate', 'Sơn Môn', '', 0);",
            [],
        )
        .expect("insert location");
        conn.execute(
            "INSERT INTO characters (character_id, role, location_id, actual_life_state, known_life_status)
             VALUES ('player_1', 'player', 'loc_sect_gate', 'alive', 'alive');",
            [],
        )
        .expect("insert character");
        conn.execute(
            "INSERT INTO character_stats (character_id, hp, max_hp, qi, max_qi, stamina, max_stamina,
                 physical_atk, spiritual_atk, physical_def, spiritual_def, speed)
             VALUES ('player_1', 90, 100, 40, 50, 30, 40, 12, 10, 8, 6, 10);",
            [],
        )
        .expect("insert stats");
        conn
    }

    fn entity(id: &str) -> EntityId {
        EntityId::new(id).expect("valid entity id")
    }

    /// Như [`fresh_db`] nhưng cấp thêm `unspent_points` và một dòng `cultivation_state`
    /// ở `stage` cho trước — cần cho mọi kiểm thử cộng điểm thuộc tính.
    fn fresh_db_with_points(unspent: i64, stage: i64) -> Connection {
        let conn = fresh_db();
        conn.execute(
            "UPDATE character_stats SET unspent_points = ?1 WHERE character_id = 'player_1';",
            params![unspent],
        )
        .expect("seed unspent points");
        conn.execute(
            "INSERT INTO world_state_revisions (revision, game_time_ms) VALUES (1, 0);",
            [],
        )
        .expect("seed world revision");
        conn.execute(
            "INSERT INTO cultivation_state (revision, character_id, realm_id, realm_name, stage, progress, breakthrough_threshold)
             VALUES (1, 'player_1', 'qi_refinement', 'Luyện Khí', ?1, 0, 0);",
            params![stage],
        )
        .expect("seed cultivation state");
        conn
    }

    fn spend(kind: crate::domain::attributes::AttributeKind, amount: u64) -> ManagementChange {
        ManagementChange::AttributeSpend {
            character_id: entity("player_1"),
            kind,
            amount,
        }
    }

    #[test]
    fn attribute_spend_moves_points_and_recomputes_derived_stats() {
        use crate::domain::attributes::{AttributeKind, Attributes, derive};
        let mut conn = fresh_db_with_points(5, 1);

        let outcome =
            commit_management_change(&mut conn, &spend(AttributeKind::Vitality, 3), false)
                .expect("commit spend");
        assert_eq!(outcome.revision.as_u64(), 2);

        let (str_v, agi, vit, ene, unspent): (i64, i64, i64, i64, i64) = conn
            .query_row(
                "SELECT strength, agility, vitality, energy, unspent_points
                   FROM character_stats WHERE character_id = 'player_1';",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .expect("read attributes");
        assert_eq!((str_v, agi, vit, ene), (10, 10, 13, 10));
        assert_eq!(unspent, 2, "chỉ trừ đúng số điểm đã cộng");

        // Trần chỉ số phải là kết quả của công thức, không phải `+=` trên giá trị cũ.
        let expected = derive(Attributes::new(10, 10, 13, 10), 1);
        let (max_hp, max_stamina, hp, stamina): (i64, i64, i64, i64) = conn
            .query_row(
                "SELECT max_hp, max_stamina, hp, stamina
                   FROM character_stats WHERE character_id = 'player_1';",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .expect("read derived");
        assert_eq!(max_hp, i64::try_from(expected.max_hp).unwrap());
        assert_eq!(max_stamina, i64::try_from(expected.max_stamina).unwrap());
        // Máu/thể lực hiện tại không được vượt trần mới.
        assert!(hp <= max_hp && stamina <= max_stamina);
    }

    #[test]
    fn attribute_spend_writes_revision_snapshot_so_rewind_keeps_it() {
        let mut conn = fresh_db_with_points(5, 1);
        let change = spend(crate::domain::attributes::AttributeKind::Strength, 2);
        let outcome = commit_management_change(&mut conn, &change, false).expect("commit spend");

        let rev = i64::try_from(outcome.revision.as_u64()).unwrap();
        let (str_v, unspent): (i64, i64) = conn
            .query_row(
                "SELECT strength, unspent_points FROM character_stats_by_revision
                  WHERE revision = ?1 AND character_id = 'player_1';",
                params![rev],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .expect("snapshot row must exist");
        assert_eq!(str_v, 12);
        assert_eq!(unspent, 3);
    }

    #[test]
    fn attribute_spend_rejects_more_points_than_available() {
        let mut conn = fresh_db_with_points(2, 1);
        let err = commit_management_change(
            &mut conn,
            &spend(crate::domain::attributes::AttributeKind::Agility, 5),
            false,
        )
        .expect_err("must reject");
        assert!(matches!(
            err,
            ManagementCommitError::NotEnoughPoints {
                needed: 5,
                available: 2
            }
        ));

        let rev: i64 = conn
            .query_row("SELECT revision FROM save_meta;", [], |r| r.get(0))
            .expect("read revision");
        assert_eq!(rev, 1, "bị từ chối thì không tăng revision");
    }

    #[test]
    fn attribute_spend_rejects_zero_amount() {
        let mut conn = fresh_db_with_points(5, 1);
        let err = commit_management_change(
            &mut conn,
            &spend(crate::domain::attributes::AttributeKind::Energy, 0),
            false,
        )
        .expect_err("must reject");
        assert!(matches!(err, ManagementCommitError::NoChanges));
    }

    #[test]
    fn attribute_spend_uses_current_stage_for_the_derived_ceiling() {
        // Cấp càng cao thì trần càng cao: cùng thuộc tính, stage 100 phải hơn stage 1.
        let mut low = fresh_db_with_points(5, 1);
        let mut high = fresh_db_with_points(5, 100);
        let change = spend(crate::domain::attributes::AttributeKind::Vitality, 1);
        commit_management_change(&mut low, &change, false).expect("low commit");
        commit_management_change(&mut high, &change, false).expect("high commit");

        let read_max_hp = |conn: &Connection| -> i64 {
            conn.query_row(
                "SELECT max_hp FROM character_stats WHERE character_id = 'player_1';",
                [],
                |r| r.get(0),
            )
            .expect("read max_hp")
        };
        assert!(read_max_hp(&high) > read_max_hp(&low));
    }

    fn profile_with_height() -> CharacterProfile {
        let mut profile = CharacterProfile::new(entity("player_1"), "Lâm Phong");
        profile.height = Some(MeasurementMm::new(1_755).expect("valid height"));
        profile.weight = Some(WeightGram::new(68_200).expect("valid weight"));
        profile.physique = Some("cân đối".to_string());
        profile.personality = Some("trầm ổn".to_string());
        profile.origin = Some("Thanh Vân Tông".to_string());
        profile.background = "Nhập môn năm mười sáu tuổi.".to_string();
        profile
    }

    #[test]
    fn profile_edit_bumps_revision_and_writes_snapshot() {
        let mut conn = fresh_db();
        let change = ManagementChange::ProfileEdit(profile_with_height());
        let outcome = commit_management_change(&mut conn, &change, false).expect("commit");

        assert_eq!(outcome.revision.as_u64(), 2);
        assert_eq!(outcome.changed_fields.len(), 6);

        let (rev, name): (i64, String) = conn
            .query_row(
                "SELECT sm.revision, e.name FROM save_meta sm, entities e WHERE e.entity_id = 'player_1';",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .expect("read back");
        assert_eq!(rev, 2);
        assert_eq!(name, "Lâm Phong");

        let (height, weight, origin): (Option<i64>, Option<i64>, Option<String>) = conn
            .query_row(
                "SELECT height_mm, weight_g, origin FROM character_profiles WHERE character_id = 'player_1';",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .expect("read profile");
        assert_eq!(height, Some(1_755));
        assert_eq!(weight, Some(68_200));
        assert_eq!(origin.as_deref(), Some("Thanh Vân Tông"));

        let snapshot_height: Option<i64> = conn
            .query_row(
                "SELECT height_mm FROM character_profiles_by_revision
                 WHERE revision = 2 AND character_id = 'player_1';",
                [],
                |r| r.get(0),
            )
            .expect("read snapshot");
        assert_eq!(snapshot_height, Some(1_755));
    }

    #[test]
    fn profile_edit_does_not_touch_stats_time_or_turn_counter() {
        let mut conn = fresh_db();
        let before: (i64, i64, i64, i64) = conn
            .query_row(
                "SELECT sm.turn_counter,
                        COALESCE((SELECT setting_value FROM world_settings WHERE setting_key = 'game_time_ms'), '0'),
                        cs.hp, cs.max_hp
                 FROM save_meta sm, character_stats cs
                 WHERE cs.character_id = 'player_1';",
                [],
                |r| {
                    let time: String = r.get(1)?;
                    Ok((r.get(0)?, time.parse().unwrap_or(0), r.get(2)?, r.get(3)?))
                },
            )
            .expect("read before");

        let change = ManagementChange::ProfileEdit(profile_with_height());
        commit_management_change(&mut conn, &change, false).expect("commit");

        let after: (i64, i64, i64, i64) = conn
            .query_row(
                "SELECT sm.turn_counter,
                        COALESCE((SELECT setting_value FROM world_settings WHERE setting_key = 'game_time_ms'), '0'),
                        cs.hp, cs.max_hp
                 FROM save_meta sm, character_stats cs
                 WHERE cs.character_id = 'player_1';",
                [],
                |r| {
                    let time: String = r.get(1)?;
                    Ok((r.get(0)?, time.parse().unwrap_or(0), r.get(2)?, r.get(3)?))
                },
            )
            .expect("read after");

        assert_eq!(before, after, "hồ sơ không được đổi stats/thời gian");

        // F23 (NHAT-KY 166): revision mới **phải** được đăng ký trong
        // `world_state_revisions`, nếu không mọi bảng theo revision khác đều thiếu dòng
        // và `snapshot_reader` trả rỗng trong im lặng.
        let (revision, game_ms): (i64, i64) = conn
            .query_row(
                "SELECT revision, game_time_ms FROM world_state_revisions;",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .expect("revision mới phải có dòng world_state_revisions");
        assert_eq!(revision, 2);
        assert_eq!(game_ms, 0, "đồng hồ phải đứng yên");
    }

    #[test]
    fn every_management_change_keeps_per_revision_tables_readable() {
        // F23: đăng ký revision mà không chụp snapshot thì panel Trạng thái / túi đồ /
        // quan hệ / kỹ năng trắng trơn đúng lúc người chơi vừa cộng điểm.
        for change in [
            ManagementChange::ProfileEdit(profile_with_height()),
            spend(crate::domain::attributes::AttributeKind::Strength, 1),
            ManagementChange::DifficultyChange(DifficultyPreset::VeryEasy),
        ] {
            let mut conn = fresh_db_with_points(3, 4);
            seed_visible_state(&conn);

            let outcome = commit_management_change(&mut conn, &change, false).expect("commit");
            let rev = Revision::new(outcome.revision.as_u64());

            // Dữ liệu phải đọc lại được ở revision mới qua đúng API mà UI dùng.
            let snap = crate::storage::snapshot_reader::read_world_snapshot(&conn, rev)
                .expect("snapshot ở revision mới phải đọc được");
            assert!(!snap.inventory.is_empty(), "túi đồ biến mất sau {change:?}");
            assert!(!snap.wallet.is_empty(), "số dư biến mất sau {change:?}");
            assert_eq!(
                snap.relationships.len(),
                1,
                "quan hệ biến mất sau {change:?}"
            );

            let abilities = crate::storage::snapshot_reader::read_ability_loadout(
                &conn,
                rev,
                &snap.player_character_id,
            )
            .expect("đọc kỹ năng");
            assert!(!abilities.is_empty(), "kỹ năng biến mất sau {change:?}");

            let effects: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM status_effects WHERE revision = ?1;",
                    [rev.as_u64() as i64],
                    |r| r.get(0),
                )
                .expect("đếm hiệu ứng trạng thái");
            assert!(effects > 0, "hiệu ứng trạng thái biến mất sau {change:?}");
        }
    }

    /// Nạp sẵn dữ liệu hiển thị (túi đồ, tiền, quan hệ, hiệu ứng, kỹ năng) ở revision 1.
    fn seed_visible_state(conn: &Connection) {
        let exec = |sql: &str| conn.execute(sql, []).expect(sql);
        exec(
            "INSERT INTO entities (entity_id, kind, name, description) VALUES ('npc_2', 'character', 'Lão Già', '');",
        );
        exec(
            "INSERT INTO characters (character_id, role, location_id, actual_life_state, known_life_status)
             VALUES ('npc_2', 'npc', 'loc_sect_gate', 'alive', 'alive');",
        );
        exec(
            "INSERT INTO inventory_stacks (revision, owner_id, item_def_id, quantity)
             VALUES (1, 'player_1', 'item_hoi_linh_dan', 2);",
        );
        exec(
            "INSERT INTO currency_accounts (revision, owner_id, currency, balance)
             VALUES (1, 'player_1', 'linh_thach', 100);",
        );
        exec(
            "INSERT INTO relationships (revision, owner_id, target_id, affinity, trust, category)
             VALUES (1, 'player_1', 'npc_2', 10, 4, 'acquaintance');",
        );
        exec(
            "INSERT INTO status_effects (revision, character_id, effect_id, effect_def_id, tags_json,
                 starts_at_game_time_ms, expires_at_game_time_ms, source_event_id)
             VALUES (1, 'player_1', 'eff_1', 'opening_injured', '[]', 0, NULL, NULL);",
        );
        exec(
            "INSERT INTO ability_definitions (ability_def_id, name) VALUES ('abil_1', 'Ngưng Khí Quyết');",
        );
        exec(
            "INSERT INTO character_abilities (revision, character_id, ability_def_id, state)
             VALUES (1, 'player_1', 'abil_1', 'learned');",
        );
    }

    #[test]
    fn profile_edit_blocked_while_turn_in_flight() {
        let mut conn = fresh_db();
        let change = ManagementChange::ProfileEdit(profile_with_height());
        let err = commit_management_change(&mut conn, &change, true).expect_err("must reject");
        assert!(matches!(err, ManagementCommitError::TurnInFlight));

        let rev: i64 = conn
            .query_row("SELECT revision FROM save_meta;", [], |r| r.get(0))
            .expect("read revision");
        assert_eq!(rev, 1, "revision không được đổi khi bị chặn");
    }

    #[test]
    fn profile_edit_without_changes_is_rejected() {
        let mut conn = fresh_db();
        let change = ManagementChange::ProfileEdit(profile_with_height());
        commit_management_change(&mut conn, &change, false).expect("first commit");

        let err = commit_management_change(&mut conn, &change, false).expect_err("must reject");
        assert!(matches!(err, ManagementCommitError::NoChanges));

        let rev: i64 = conn
            .query_row("SELECT revision FROM save_meta;", [], |r| r.get(0))
            .expect("read revision");
        assert_eq!(rev, 2, "không tạo revision khi không có thay đổi");
    }

    #[test]
    fn profile_edit_rejects_unknown_character() {
        let mut conn = fresh_db();
        let mut profile = CharacterProfile::new(entity("player_1"), "Lâm Phong");
        profile.character_id = entity("npc_999");
        let change = ManagementChange::ProfileEdit(profile);
        let err = commit_management_change(&mut conn, &change, false).expect_err("must reject");
        assert!(matches!(err, ManagementCommitError::UnknownCharacter(ref id) if id == "npc_999"));
    }

    #[test]
    fn profile_edit_rejects_invalid_profile() {
        let mut conn = fresh_db();
        let mut profile = CharacterProfile::new(entity("player_1"), "   ");
        profile.origin = Some("bad\u{0007}origin".to_string());
        let change = ManagementChange::ProfileEdit(profile);
        let err = commit_management_change(&mut conn, &change, false).expect_err("must reject");
        assert!(matches!(err, ManagementCommitError::Profile(_)));
    }

    #[test]
    fn read_character_profile_returns_none_for_unknown_entity() {
        let conn = fresh_db();
        assert!(
            read_character_profile(&conn, &entity("npc_999"))
                .expect("read")
                .is_none()
        );
    }

    #[test]
    fn read_character_profile_roundtrips_null_measurements() {
        let mut conn = fresh_db();
        let mut profile = CharacterProfile::new(entity("player_1"), "Lâm Phong");
        profile.origin = Some("Thanh Vân Tông".to_string());
        let change = ManagementChange::ProfileEdit(profile);
        commit_management_change(&mut conn, &change, false).expect("commit");

        let read = read_character_profile(&conn, &entity("player_1"))
            .expect("read")
            .expect("profile exists");
        assert_eq!(read.height, None, "null phải khác 0");
        assert_eq!(read.weight, None);
        assert_eq!(read.origin.as_deref(), Some("Thanh Vân Tông"));
    }

    #[test]
    fn profile_edit_rename_preserves_entity_id() {
        let mut conn = fresh_db();
        let mut profile = CharacterProfile::new(entity("player_1"), "Lâm Phong");
        profile.origin = Some("Thanh Vân Tông".to_string());
        commit_management_change(&mut conn, &ManagementChange::ProfileEdit(profile), false)
            .expect("first commit");

        let mut renamed = CharacterProfile::new(entity("player_1"), "Lâm Vân Phong");
        renamed.origin = Some("Thanh Vân Tông".to_string());
        let outcome =
            commit_management_change(&mut conn, &ManagementChange::ProfileEdit(renamed), false)
                .expect("rename commit");

        assert_eq!(outcome.changed_fields, vec![ProfileField::Name]);
        let (id, name): (String, String) = conn
            .query_row(
                "SELECT e.entity_id, e.name FROM entities e WHERE e.entity_id = 'player_1';",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .expect("read entity");
        assert_eq!(id, "player_1");
        assert_eq!(name, "Lâm Vân Phong");
    }

    #[test]
    fn difficulty_change_bumps_revision_and_writes_revision_snapshot() {
        let mut conn = fresh_db();
        let outcome = commit_management_change(
            &mut conn,
            &ManagementChange::DifficultyChange(DifficultyPreset::Hardcore),
            false,
        )
        .expect("commit difficulty");

        assert_eq!(outcome.revision.as_u64(), 2);
        assert!(outcome.changed_fields.is_empty());

        let preset: String = conn
            .query_row(
                "SELECT setting_value FROM world_settings WHERE setting_key = 'difficulty_preset';",
                [],
                |r| r.get(0),
            )
            .expect("read preset");
        assert_eq!(preset, "than_thanh");

        let (snapshot_preset, penalty, policy): (String, i64, String) = conn
            .query_row(
                "SELECT preset, retreat_penalty, policy_version
                 FROM difficulty_profiles_by_revision WHERE revision = 2;",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .expect("read revision snapshot");
        assert_eq!(snapshot_preset, "than_thanh");
        assert_eq!(penalty, 50);
        assert_eq!(policy, crate::domain::difficulty::DIFFICULTY_POLICY_VERSION);

        let policy_setting: String = conn
            .query_row(
                "SELECT setting_value FROM world_settings WHERE setting_key = 'difficulty_policy_version';",
                [],
                |r| r.get(0),
            )
            .expect("read policy version");
        assert_eq!(
            policy_setting,
            crate::domain::difficulty::DIFFICULTY_POLICY_VERSION
        );
    }

    #[test]
    fn difficulty_change_does_not_touch_stats_time_or_turn_counter() {
        let mut conn = fresh_db();
        let before: (i64, i64, i64) = conn
            .query_row(
                "SELECT sm.turn_counter, cs.hp, cs.max_hp
                 FROM save_meta sm, character_stats cs
                 WHERE cs.character_id = 'player_1';",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .expect("read before");

        commit_management_change(
            &mut conn,
            &ManagementChange::DifficultyChange(DifficultyPreset::VeryEasy),
            false,
        )
        .expect("commit difficulty");

        let after: (i64, i64, i64) = conn
            .query_row(
                "SELECT sm.turn_counter, cs.hp, cs.max_hp
                 FROM save_meta sm, character_stats cs
                 WHERE cs.character_id = 'player_1';",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .expect("read after");

        assert_eq!(before, after, "đổi độ khó không được áp hồi tố stats");
        let (revision, game_ms): (i64, i64) = conn
            .query_row(
                "SELECT revision, game_time_ms FROM world_state_revisions;",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .expect("revision mới phải có dòng world_state_revisions");
        assert_eq!(revision, 2);
        assert_eq!(game_ms, 0, "đổi độ khó không được đẩy đồng hồ");
    }

    #[test]
    fn difficulty_change_blocked_while_turn_in_flight() {
        let mut conn = fresh_db();
        let err = commit_management_change(
            &mut conn,
            &ManagementChange::DifficultyChange(DifficultyPreset::Hard),
            true,
        )
        .expect_err("must reject");
        assert!(matches!(err, ManagementCommitError::TurnInFlight));
    }

    #[test]
    fn difficulty_change_with_same_preset_is_rejected() {
        let mut conn = fresh_db();
        commit_management_change(
            &mut conn,
            &ManagementChange::DifficultyChange(DifficultyPreset::Hard),
            false,
        )
        .expect("first commit");

        let err = commit_management_change(
            &mut conn,
            &ManagementChange::DifficultyChange(DifficultyPreset::Hard),
            false,
        )
        .expect_err("must reject");
        assert!(matches!(err, ManagementCommitError::NoChanges));
    }

    #[test]
    fn difficulty_change_does_not_rewrite_older_revision_snapshots() {
        let mut conn = fresh_db();
        // Preset mặc định của save mới là trung_binh → revision 1 phải giữ nguyên.
        commit_management_change(
            &mut conn,
            &ManagementChange::DifficultyChange(DifficultyPreset::Hardcore),
            false,
        )
        .expect("commit difficulty");

        let rev1: Option<i64> = conn
            .query_row(
                "SELECT revision FROM difficulty_profiles_by_revision WHERE revision = 1;",
                [],
                |r| r.get(0),
            )
            .ok();
        assert_eq!(
            rev1, None,
            "không được bịa ảnh chụp cho revision chưa đổi độ khó"
        );
    }
}
