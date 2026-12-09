//! Đọc `WorldSnapshot` tại một revision cụ thể và phân trang transcript.
//!
//! Nguyên tắc `.plan/05 §7`: snapshot **bất biến theo revision**. Trạng thái thế giới
//! hiện tại (vị trí, chỉ số, tiền, tồn kho) nằm ở bảng nguồn đang được cập nhật; lịch
//! sử theo revision nằm ở `world_state_revisions` + các bảng `*_by_revision` /
//! `inventory_stacks` / `currency_accounts` / `relationships` / `quests`.
//!
//! Reader **không** replay ngược `CanonicalPatch`: mọi bảng đều đã bất biến theo
//! revision nên đọc thẳng tại `requested_rev` là đủ và không thể lệch (trước đây vừa
//! đọc theo revision vừa trừ delta khiến dữ liệu bị tính hai lần).

use rusqlite::{Connection, OptionalExtension};
use std::collections::{BTreeMap, BTreeSet};
use thiserror::Error;

use crate::domain::character::{
    ActualLifeState, Character, CharacterRole, CharacterStats, CultivationStage,
    StatusConditionTag, StatusEffect,
};
use crate::domain::errors::DomainError;
use crate::domain::ids::{EntityId, EventId, ItemDefId, LocationId, Revision, SaveId};
use crate::domain::world::{Location, LocationEdge, WorldSnapshot};

#[derive(Debug, Error)]
pub enum SnapshotError {
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("Domain error: {0}")]
    Domain(#[from] DomainError),

    #[error("Revision {0} not found in database")]
    RevisionNotFound(Revision),

    #[error("No player character found in world save")]
    PlayerCharacterNotFound,

    #[error("Save metadata missing from database")]
    SaveMetaMissing,
}

fn parse_life_state(raw: &str) -> ActualLifeState {
    match raw.to_lowercase().as_str() {
        "dead" => ActualLifeState::Dead,
        "unconscious" => ActualLifeState::Unconscious,
        _ => ActualLifeState::Alive,
    }
}

fn parse_status_tag(raw: &str) -> Option<StatusConditionTag> {
    StatusConditionTag::parse(raw)
}

/// Đọc snapshot yêu cầu. `requested_rev` phải tồn tại (≤ revision hiện tại).
pub fn read_world_snapshot(
    conn: &Connection,
    requested_rev: Revision,
) -> Result<WorldSnapshot, SnapshotError> {
    let (save_id_str, current_rev_num, turn_counter): (String, i64, i64) = conn
        .query_row(
            "SELECT save_id, revision, turn_counter FROM save_meta LIMIT 1;",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => SnapshotError::SaveMetaMissing,
            other => SnapshotError::Sqlite(other),
        })?;

    let save_id = SaveId::new(save_id_str)?;
    let current_rev = Revision::new(current_rev_num as u64);
    if requested_rev > current_rev {
        return Err(SnapshotError::RevisionNotFound(requested_rev));
    }

    // `None` = đọc trạng thái đang sống (khi `requested_rev` chính là revision hiện tại);
    // `Some(rev)` = đọc bảng bất biến theo revision.
    let at = if requested_rev == current_rev {
        None
    } else {
        Some(requested_rev)
    };

    let game_time_ms = read_game_time_ms(conn, at)?;
    let world_seed = read_world_seed(conn)?;
    let turn_counter = read_turn_counter(conn, at, turn_counter)?;

    let mut inventory = BTreeMap::new();
    let mut wallet = BTreeMap::new();
    read_inventory_for_player(conn, &mut inventory, requested_rev)?;
    read_wallet_for_player(conn, &mut wallet, requested_rev)?;
    let relationships = read_relationships_at(conn, requested_rev)?;
    let quests = read_quests_at(conn, requested_rev)?;

    let locations = read_locations(conn, at)?;
    let edges = read_edges(conn, at)?;
    let (characters, player_character_id) = read_characters(conn, at, requested_rev, game_time_ms)?;
    let documents = read_documents(conn, at)?;

    let player_id = player_character_id.ok_or(SnapshotError::PlayerCharacterNotFound)?;

    Ok(WorldSnapshot {
        save_id,
        revision: requested_rev,
        requested_revision: requested_rev,
        turn_counter,
        game_time_ms,
        world_seed,
        player_character_id: player_id,
        characters,
        locations,
        edges,
        documents,
        inventory,
        wallet,
        relationships,
        quests,
    })
}

/// Đồng hồ thế giới: bảng theo revision khi đọc lịch sử, `world_settings` khi đọc hiện tại.
fn read_game_time_ms(conn: &Connection, at: Option<Revision>) -> Result<u64, SnapshotError> {
    let raw: Option<String> = match at {
        Some(rev) => conn
            .query_row(
                "SELECT CAST(game_time_ms AS TEXT) FROM world_state_revisions WHERE revision = ?1;",
                [rev.as_u64() as i64],
                |r| r.get(0),
            )
            .optional()?,
        None => conn
            .query_row(
                "SELECT setting_value FROM world_settings WHERE setting_key = 'game_time_ms';",
                [],
                |r| r.get(0),
            )
            .optional()?,
    };
    Ok(raw.and_then(|v| v.parse::<u64>().ok()).unwrap_or(0))
}

/// Seed thế giới: bất biến trong suốt bản lưu nên luôn đọc từ `world_settings`.
fn read_world_seed(conn: &Connection) -> Result<u64, SnapshotError> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT setting_value FROM world_settings WHERE setting_key = 'world_seed';",
            [],
            |r| r.get(0),
        )
        .optional()?;
    Ok(raw.and_then(|v| v.parse::<u64>().ok()).unwrap_or(0))
}

/// Số lượt đã commit tính tới revision đang đọc.
fn read_turn_counter(
    conn: &Connection,
    at: Option<Revision>,
    live: i64,
) -> Result<u64, SnapshotError> {
    match at {
        Some(rev) => {
            let n: i64 = conn.query_row(
                "SELECT COUNT(*) FROM turn_commits WHERE revision_after <= ?1;",
                [rev.as_u64() as i64],
                |r| r.get(0),
            )?;
            Ok(n.max(0) as u64)
        }
        None => Ok(live.max(0) as u64),
    }
}

fn read_locations(
    conn: &Connection,
    at: Option<Revision>,
) -> Result<BTreeMap<LocationId, Location>, SnapshotError> {
    let sql = match at {
        Some(_) => {
            "SELECT location_id, name, description, danger_level FROM world_locations_by_revision WHERE revision = ?1;"
        }
        None => "SELECT location_id, name, description, danger_level FROM locations;",
    };
    let mut stmt = conn.prepare(sql)?;
    let map_row = |row: &rusqlite::Row<'_>| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, i64>(3)?,
        ))
    };
    let mut out = BTreeMap::new();
    let rows = match at {
        Some(rev) => stmt.query_map([rev.as_u64() as i64], map_row)?,
        None => stmt.query_map([], map_row)?,
    };
    for row in rows {
        let (id_str, name, description, danger_level) = row?;
        let loc_id = LocationId::new(id_str)?;
        out.insert(
            loc_id.clone(),
            Location {
                id: loc_id,
                name,
                description,
                danger_level: danger_level.max(0) as u32,
            },
        );
    }
    Ok(out)
}

fn read_edges(conn: &Connection, at: Option<Revision>) -> Result<Vec<LocationEdge>, SnapshotError> {
    let sql = match at {
        Some(_) => {
            "SELECT from_location_id, to_location_id, travel_time_ms, is_bidirectional, description FROM world_edges_by_revision WHERE revision = ?1;"
        }
        None => {
            "SELECT from_location_id, to_location_id, travel_time_ms, is_bidirectional, description FROM location_edges;"
        }
    };
    let mut stmt = conn.prepare(sql)?;
    let map_row = |row: &rusqlite::Row<'_>| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, i64>(2)?,
            row.get::<_, i64>(3)?,
            row.get::<_, Option<String>>(4)?,
        ))
    };
    let rows = match at {
        Some(rev) => stmt.query_map([rev.as_u64() as i64], map_row)?,
        None => stmt.query_map([], map_row)?,
    };
    let mut out = Vec::new();
    for row in rows {
        let (from_str, to_str, travel_time, is_bidi, desc) = row?;
        out.push(LocationEdge {
            from: LocationId::new(from_str)?,
            to: LocationId::new(to_str)?,
            travel_time_ms: travel_time.max(0) as u64,
            is_bidirectional: is_bidi != 0,
            description: desc,
        });
    }
    Ok(out)
}

fn read_documents(
    conn: &Connection,
    at: Option<Revision>,
) -> Result<BTreeMap<String, String>, SnapshotError> {
    let sql = match at {
        Some(_) => "SELECT path, content FROM documents_by_revision WHERE revision = ?1;",
        None => "SELECT path, content FROM documents;",
    };
    let mut stmt = conn.prepare(sql)?;
    let map_row =
        |row: &rusqlite::Row<'_>| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?));
    let rows = match at {
        Some(rev) => stmt.query_map([rev.as_u64() as i64], map_row)?,
        None => stmt.query_map([], map_row)?,
    };
    let mut out = BTreeMap::new();
    for row in rows {
        let (path, content) = row?;
        out.insert(path, content);
    }
    Ok(out)
}

type CharacterRows = (BTreeMap<EntityId, Character>, Option<EntityId>);

fn read_characters(
    conn: &Connection,
    at: Option<Revision>,
    requested_rev: Revision,
    game_time_ms: u64,
) -> Result<CharacterRows, SnapshotError> {
    // Bảng theo revision đã chứa chỉ số hiệu lực (attack/defense/accuracy/evasion/
    // cultivation_progress) nên không phải suy ra từ physical/spiritual nữa.
    let sql = match at {
        Some(_) => {
            "SELECT c.character_id, e.name, c.role, c.location_id, c.actual_life_state, c.age_at_creation,
                    s.hp, s.max_hp, s.qi, s.max_qi, s.stamina, s.max_stamina,
                    s.attack, s.defense, s.accuracy, s.evasion, s.cultivation_progress,
                    s.strength, s.agility, s.vitality, s.energy, s.unspent_points,
                    c.is_heaven_enemy
             FROM characters_by_revision c
             JOIN entities e ON c.character_id = e.entity_id
             JOIN character_stats_by_revision s
               ON s.character_id = c.character_id AND s.revision = c.revision
             WHERE c.revision = ?1;"
        }
        None => {
            "SELECT c.character_id, e.name, c.role, c.location_id, c.actual_life_state,
                    (SELECT CAST(setting_value AS INTEGER) FROM world_settings
                      WHERE setting_key = 'character.' || c.character_id || '.age'),
                    s.hp, s.max_hp, s.qi, s.max_qi, s.stamina, s.max_stamina,
                    s.attack, s.defense, s.accuracy, s.evasion, s.cultivation_progress,
                    s.strength, s.agility, s.vitality, s.energy, s.unspent_points,
                    c.is_heaven_enemy
             FROM characters c
             JOIN entities e ON c.character_id = e.entity_id
             JOIN character_stats s ON c.character_id = s.character_id;"
        }
    };
    let mut stmt = conn.prepare(sql)?;
    let map_row = |row: &rusqlite::Row<'_>| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, String>(4)?,
            row.get::<_, Option<i64>>(5)?,
            row.get::<_, i64>(6)?,
            row.get::<_, i64>(7)?,
            row.get::<_, i64>(8)?,
            row.get::<_, i64>(9)?,
            row.get::<_, i64>(10)?,
            row.get::<_, i64>(11)?,
            row.get::<_, i64>(12)?,
            row.get::<_, i64>(13)?,
            row.get::<_, i64>(14)?,
            row.get::<_, i64>(15)?,
            row.get::<_, i64>(16)?,
            row.get::<_, i64>(17)?,
            row.get::<_, i64>(18)?,
            row.get::<_, i64>(19)?,
            row.get::<_, i64>(20)?,
            row.get::<_, i64>(21)?,
            row.get::<_, i64>(22)?,
        ))
    };
    let rows = match at {
        Some(rev) => stmt.query_map([rev.as_u64() as i64], map_row)?,
        None => stmt.query_map([], map_row)?,
    };

    let mut characters = BTreeMap::new();
    let mut player_character_id: Option<EntityId> = None;
    for row in rows {
        let (
            char_id_str,
            name,
            role_str,
            loc_str,
            life_state_str,
            age,
            hp,
            max_hp,
            qi,
            max_qi,
            stamina,
            max_stamina,
            attack,
            defense,
            accuracy,
            evasion,
            cultivation_progress,
            strength,
            agility,
            vitality,
            energy,
            unspent_points,
            is_heaven_enemy,
        ) = row?;
        let char_id = EntityId::new(char_id_str)?;
        let role = if role_str.eq_ignore_ascii_case("player") {
            CharacterRole::Player
        } else {
            CharacterRole::Npc
        };
        if role == CharacterRole::Player && player_character_id.is_none() {
            player_character_id = Some(char_id.clone());
        }

        let (cultivation, level) = read_cultivation(conn, &char_id, requested_rev)?.unwrap_or((
            CultivationStage {
                realm_id: "qi_refinement".to_string(),
                realm_name: "Luyện Khí".to_string(),
                stage: 1,
            },
            1,
        ));
        let status_effects = read_status_effects(conn, &char_id, game_time_ms, requested_rev)?;

        characters.insert(
            char_id.clone(),
            Character {
                id: char_id,
                name,
                role,
                age_at_creation: age.and_then(|v| u32::try_from(v).ok()),
                birth_game_time_ms: Some(0),
                actual_life_state: parse_life_state(&life_state_str),
                location_id: LocationId::new(loc_str)?,
                level,
                cultivation,
                stats: CharacterStats {
                    hp: hp.max(0) as u64,
                    max_hp: max_hp.max(0) as u64,
                    qi: qi.max(0) as u64,
                    max_qi: max_qi.max(0) as u64,
                    stamina: stamina.max(0) as u64,
                    max_stamina: max_stamina.max(0) as u64,
                    attack: attack.max(0) as u64,
                    defense: defense.max(0) as u64,
                    accuracy: accuracy.max(0) as u64,
                    evasion: evasion.max(0) as u64,
                    cultivation_progress: cultivation_progress.max(0) as u64,
                    strength: strength.max(0) as u64,
                    agility: agility.max(0) as u64,
                    vitality: vitality.max(0) as u64,
                    energy: energy.max(0) as u64,
                    unspent_points: unspent_points.max(0) as u64,
                },
                status_effects,
                is_heaven_enemy: is_heaven_enemy != 0,
            },
        );
    }
    Ok((characters, player_character_id))
}

fn read_quests_at(
    conn: &Connection,
    revision: Revision,
) -> Result<Vec<crate::domain::quest::QuestProgress>, SnapshotError> {
    let mut stmt = conn.prepare(
        "SELECT quest_id, state, step FROM quests WHERE revision = ?1 ORDER BY quest_id;",
    )?;
    let rows = stmt.query_map([revision.as_u64() as i64], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (quest_id, state, step) = row?;
        let state = crate::domain::quest::QuestState::parse(&state).ok_or_else(|| {
            DomainError::ValidationFailed {
                field: "quests.state",
                reason: format!("trạng thái '{state}' không hợp lệ"),
            }
        })?;
        out.push(crate::domain::quest::QuestProgress {
            quest_id,
            state,
            step: step.clamp(1, u16::MAX as i64) as u16,
        });
    }
    Ok(out)
}

fn read_inventory_for_player(
    conn: &Connection,
    out: &mut BTreeMap<ItemDefId, u32>,
    revision: Revision,
) -> Result<(), SnapshotError> {
    let mut stmt = conn.prepare(
        "SELECT i.owner_id, i.item_def_id, i.quantity FROM inventory_stacks i
         JOIN characters c ON c.character_id = i.owner_id
         WHERE c.role = 'player' AND i.revision = ?1;",
    )?;
    let rows = stmt.query_map([revision.as_u64() as i64], |r| {
        Ok((r.get::<_, String>(1)?, r.get::<_, i64>(2)?))
    })?;
    for row in rows {
        let (item, qty) = row?;
        out.insert(ItemDefId::new(item)?, qty.max(0) as u32);
    }
    Ok(())
}

fn read_wallet_for_player(
    conn: &Connection,
    out: &mut BTreeMap<String, i64>,
    revision: Revision,
) -> Result<(), SnapshotError> {
    let mut stmt = conn.prepare(
        "SELECT a.currency, a.balance FROM currency_accounts a
         JOIN characters c ON c.character_id = a.owner_id
         WHERE c.role = 'player' AND a.revision = ?1;",
    )?;
    let rows = stmt.query_map([revision.as_u64() as i64], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
    })?;
    for row in rows {
        let (currency, balance) = row?;
        out.insert(currency, balance);
    }
    Ok(())
}

fn read_relationships_at(
    conn: &Connection,
    revision: Revision,
) -> Result<Vec<crate::domain::relationship::Relationship>, SnapshotError> {
    let mut stmt = conn.prepare(
        "SELECT owner_id, target_id, affinity, trust, category FROM relationships
         WHERE revision = ?1 ORDER BY owner_id, target_id;",
    )?;
    let rows = stmt.query_map([revision.as_u64() as i64], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)?,
            r.get::<_, i64>(3)?,
            r.get::<_, String>(4)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (owner, target, affinity, trust, category) = row?;
        out.push(crate::domain::relationship::Relationship {
            owner_id: EntityId::new(owner)?,
            target_id: EntityId::new(target)?,
            affinity: affinity.clamp(i32::MIN as i64, i32::MAX as i64) as i32,
            trust: trust.clamp(i32::MIN as i64, i32::MAX as i64) as i32,
            category: crate::domain::relationship::validate_category_label(&category)?,
        });
    }
    Ok(out)
}

fn read_cultivation(
    conn: &Connection,
    character: &EntityId,
    revision: Revision,
) -> Result<Option<(CultivationStage, u32)>, SnapshotError> {
    let row = conn
        .query_row(
            "SELECT realm_id, realm_name, stage FROM cultivation_state
             WHERE character_id = ?1 AND revision = ?2;",
            rusqlite::params![character.as_str(), revision.as_u64() as i64],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            },
        )
        .optional()?;
    Ok(row.map(|(realm_id, realm_name, stage)| {
        let stage = u32::try_from(stage.max(1)).unwrap_or(1);
        (
            CultivationStage {
                realm_id,
                realm_name,
                stage,
            },
            stage,
        )
    }))
}

fn read_status_effects(
    conn: &Connection,
    character: &EntityId,
    _now_ms: u64,
    revision: Revision,
) -> Result<BTreeMap<String, StatusEffect>, SnapshotError> {
    let mut stmt = conn.prepare(
        "SELECT effect_id, effect_def_id, tags_json, starts_at_game_time_ms, expires_at_game_time_ms, source_event_id
         FROM status_effects
         WHERE character_id = ?1 AND revision = ?2;",
    )?;
    let rows = stmt.query_map(
        rusqlite::params![character.as_str(), revision.as_u64() as i64],
        |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, Option<i64>>(4)?,
                r.get::<_, Option<String>>(5)?,
            ))
        },
    )?;
    let mut out = BTreeMap::new();
    for row in rows {
        let (effect_id, effect_def_id, tags_json, starts, expires, source) = row?;
        let raw_tags: Vec<String> = serde_json::from_str(&tags_json).unwrap_or_default();
        let tags: BTreeSet<StatusConditionTag> = raw_tags
            .iter()
            .filter_map(|t| parse_status_tag(t))
            .collect();
        let source_event_id = source.and_then(|s| EventId::new(s).ok());
        out.insert(
            effect_id.clone(),
            StatusEffect {
                id: effect_id,
                effect_def_id,
                tags,
                starts_at_game_time_ms: starts.max(0) as u64,
                expires_at_game_time_ms: expires.map(|e| e.max(0) as u64),
                source_event_id,
            },
        );
    }
    Ok(out)
}

/// Một kỹ năng đã học của một nhân vật tại một revision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AbilityRow {
    pub ability_id: String,
    pub name: String,
    /// Mã trạng thái ổn định (`learned`, `sealed`, `available`, …).
    pub state: String,
    /// Mã cảnh giới tối thiểu (`None` = mọi cảnh giới).
    pub requires_realm: Option<String>,
    /// Cấp tối thiểu để dùng.
    pub requires_level: u32,
    /// Chi phí linh khí gốc (trước khi trừ theo Năng lượng).
    pub cost_qi: u64,
    /// Chi phí thể lực gốc.
    pub cost_stamina: u64,
    /// Hồi chiêu (ms).
    pub cooldown_ms: u64,
    /// Thời điểm hết hồi chiêu đã ghi trong bản lưu (0 = chưa hồi chiêu lần nào).
    pub cooldown_until_ms: u64,
}

/// Đọc kỹ năng đã học của `character_id` tại `revision`, sắp theo tên.
///
/// Bảng năng lực không nằm trong [`WorldSnapshot`] nên UI và context phải gọi hàm này
/// riêng. Bản lưu cũ chưa có dữ liệu năng lực sẽ trả về danh sách rỗng.
pub fn read_ability_loadout(
    conn: &Connection,
    revision: Revision,
    character_id: &EntityId,
) -> Result<Vec<AbilityRow>, SnapshotError> {
    let mut stmt = conn.prepare(
        "SELECT ca.ability_def_id,
                COALESCE(ad.name, ca.ability_def_id),
                ca.state,
                ad.requires_realm,
                COALESCE(ad.requires_level, 1),
                COALESCE(ad.cost_qi, 0),
                COALESCE(ad.cost_stamina, 0),
                COALESCE(ad.cooldown_ms, 0),
                COALESCE(ca.cooldown_until_game_time_ms, 0)
         FROM character_abilities ca
         LEFT JOIN ability_definitions ad ON ad.ability_def_id = ca.ability_def_id
         WHERE ca.revision = ?1 AND ca.character_id = ?2
         ORDER BY COALESCE(ad.name, ca.ability_def_id) COLLATE NOCASE;",
    )?;
    let rows = stmt.query_map(
        rusqlite::params![revision.as_u64() as i64, character_id.as_str()],
        |r| {
            Ok(AbilityRow {
                ability_id: r.get(0)?,
                name: r.get(1)?,
                state: r.get(2)?,
                requires_realm: r.get(3)?,
                requires_level: r.get::<_, i64>(4)?.max(1) as u32,
                cost_qi: r.get::<_, i64>(5)?.max(0) as u64,
                cost_stamina: r.get::<_, i64>(6)?.max(0) as u64,
                cooldown_ms: r.get::<_, i64>(7)?.max(0) as u64,
                cooldown_until_ms: r.get::<_, i64>(8)?.max(0) as u64,
            })
        },
    )?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

/// Một trang transcript 50 lượt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptTurnRow {
    pub turn_id: i64,
    pub revision: Revision,
    pub summary: Option<String>,
}

pub const TRANSCRIPT_PAGE_SIZE: usize = 50;

/// Phân trang transcript theo `turn_id` giảm dần (mới nhất trước).
pub fn read_transcript_page(
    conn: &Connection,
    before_turn_id: Option<i64>,
    limit: usize,
) -> Result<Vec<TranscriptTurnRow>, SnapshotError> {
    let limit_i64 = limit.clamp(1, 500) as i64;
    let before = before_turn_id.unwrap_or(i64::MAX);
    let mut stmt = conn.prepare(
        "SELECT tc.turn_id, tc.revision_after, sr.summary
         FROM turn_commits tc
         LEFT JOIN save_revisions sr ON sr.revision = tc.revision_after
         WHERE tc.turn_id < ?1 ORDER BY tc.turn_id DESC LIMIT ?2;",
    )?;
    let rows = stmt.query_map(rusqlite::params![before, limit_i64], |r| {
        Ok(TranscriptTurnRow {
            turn_id: r.get(0)?,
            revision: Revision::new(r.get::<_, i64>(1)? as u64),
            summary: r.get(2)?,
        })
    })?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::storage::migrations::run_migrations;

    /// Dựng một thế giới tối thiểu ở cả bảng sống lẫn bảng bất biến theo `revision`.
    /// `hp`/`game_time_ms` khác nhau giữa các revision để kiểm chứng reader đọc đúng
    /// nguồn tại từng thời điểm.
    pub(crate) fn insert_world_at(conn: &Connection, revision: i64, hp: i64, game_time_ms: i64) {
        let rev = revision;
        let schema_version = crate::storage::migrations::CURRENT_SCHEMA_VERSION;
        conn.execute_batch(&format!(
            "INSERT INTO save_meta VALUES ('save_t', {schema_version}, {rev}, 0, '2026-01-01', '2026-01-01', 'r1', NULL, NULL, NULL, 'root', NULL)
                ON CONFLICT(save_id) DO UPDATE SET revision = excluded.revision;
             INSERT OR REPLACE INTO world_settings VALUES ('game_time_ms', '{game_time_ms}');
             INSERT OR REPLACE INTO world_settings VALUES ('character.player_1.age', '18');
             INSERT OR IGNORE INTO entities VALUES ('player_1', 'character', 'Lâm Phong', 'desc', 1);
             INSERT OR IGNORE INTO entities VALUES ('loc_a', 'location', 'A', 'desc', 1);
             INSERT OR IGNORE INTO locations (location_id, name, description, danger_level) VALUES ('loc_a', 'A', 'desc', 0);
             INSERT OR REPLACE INTO characters (character_id, role, location_id, actual_life_state, known_life_status, is_heaven_enemy)
                VALUES ('player_1', 'player', 'loc_a', 'alive', 'alive', 0);
             INSERT OR REPLACE INTO character_stats (character_id, hp, max_hp, qi, max_qi, stamina, max_stamina, physical_atk, spiritual_atk, physical_def, spiritual_def, speed, attack, defense, accuracy, evasion, cultivation_progress, strength, agility, vitality, energy, unspent_points)
                VALUES ('player_1', {hp}, 100, 20, 50, 60, 100, 12, 8, 6, 4, 9, 20, 10, 89, 9, 0, 10, 10, 10, 10, 0);
             INSERT OR REPLACE INTO world_state_revisions VALUES ({rev}, {game_time_ms});
             INSERT OR REPLACE INTO world_locations_by_revision (revision, location_id, name, description, danger_level) VALUES ({rev}, 'loc_a', 'A', 'desc', 0);
             INSERT OR REPLACE INTO world_edges_by_revision VALUES ({rev}, 'loc_a', 'loc_a', 500, 1, NULL);
             INSERT OR REPLACE INTO characters_by_revision (revision, character_id, role, location_id, actual_life_state, known_life_status, age_at_creation, is_heaven_enemy)
                VALUES ({rev}, 'player_1', 'player', 'loc_a', 'alive', 'alive', 18, 0);
             INSERT OR REPLACE INTO character_stats_by_revision (revision, character_id, hp, max_hp, qi, max_qi, stamina, max_stamina, attack, defense, accuracy, evasion, cultivation_progress, strength, agility, vitality, energy, unspent_points)
                VALUES ({rev}, 'player_1', {hp}, 100, 20, 50, 60, 100, 20, 10, 89, 9, 0, 10, 10, 10, 10, 0);
             INSERT OR REPLACE INTO documents_by_revision VALUES ({rev}, 'guides/a.md', 'nội dung {rev}');
             INSERT OR REPLACE INTO documents VALUES ('doc_a', 'guides/a.md', 'A', 'nội dung {rev}', 'sha');
             INSERT OR IGNORE INTO item_definitions (item_def_id, name, description, category, max_stack) VALUES ('item_hoi_linh_dan', 'Hồi Linh Đan', 'd', 'consumable', 20);
             INSERT OR REPLACE INTO inventory_stacks VALUES ({rev}, 'player_1', 'item_hoi_linh_dan', 3);
             INSERT OR REPLACE INTO currency_accounts VALUES ({rev}, 'player_1', 'linh_thach', 75);
             INSERT OR REPLACE INTO cultivation_state VALUES ({rev}, 'player_1', 'qi_refinement', 'Luyện Khí', 1, 40, 100, 0);"
        ))
        .unwrap();
    }

    /// Giữ tương thích với các test khác đang dùng helper này.
    pub(crate) fn insert_minimal_world(conn: &Connection, revision: i64) {
        insert_world_at(conn, revision, 80, 12_000);
    }

    fn fresh_db() -> Connection {
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        run_migrations(&mut conn).unwrap();
        conn
    }

    #[test]
    fn reads_full_stats_game_time_and_inventory() {
        let conn = fresh_db();
        insert_minimal_world(&conn, 4);
        let snap = read_world_snapshot(&conn, Revision::new(4)).unwrap();
        assert_eq!(snap.game_time_ms, 12_000);
        assert_eq!(snap.requested_revision, Revision::new(4));
        let player = &snap.characters[&snap.player_character_id];
        assert_eq!(player.stats.attack, 20);
        assert_eq!(player.stats.defense, 10);
        assert_eq!(player.stats.evasion, 9);
        assert_eq!(player.age_at_creation, Some(18));
        assert_eq!(
            snap.inventory[&ItemDefId::new("item_hoi_linh_dan").unwrap()],
            3
        );
        assert_eq!(snap.wallet["linh_thach"], 75);
        assert_eq!(snap.documents["guides/a.md"], "nội dung 4");
    }

    #[test]
    fn rejects_future_revision_instead_of_returning_current_state() {
        let conn = fresh_db();
        insert_minimal_world(&conn, 2);
        assert!(matches!(
            read_world_snapshot(&conn, Revision::new(5)),
            Err(SnapshotError::RevisionNotFound(_))
        ));
    }

    #[test]
    fn historical_revision_reads_immutable_tables_not_live_state() {
        let conn = fresh_db();
        insert_world_at(&conn, 1, 90, 9_000);
        insert_world_at(&conn, 2, 80, 12_000);

        let at_two = read_world_snapshot(&conn, Revision::new(2)).unwrap();
        assert_eq!(at_two.characters[&at_two.player_character_id].stats.hp, 80);
        assert_eq!(at_two.game_time_ms, 12_000);
        assert_eq!(at_two.documents["guides/a.md"], "nội dung 2");

        let at_one = read_world_snapshot(&conn, Revision::new(1)).unwrap();
        assert_eq!(at_one.revision, Revision::new(1));
        assert_eq!(at_one.requested_revision, Revision::new(1));
        assert_eq!(at_one.characters[&at_one.player_character_id].stats.hp, 90);
        assert_eq!(at_one.game_time_ms, 9_000);
        assert_eq!(at_one.documents["guides/a.md"], "nội dung 1");
        assert_eq!(at_one.locations.len(), 1);
        assert_eq!(at_one.edges.len(), 1);
    }

    #[test]
    fn historical_turn_counter_counts_commits_up_to_revision() {
        let conn = fresh_db();
        insert_world_at(&conn, 1, 90, 9_000);
        insert_world_at(&conn, 2, 80, 12_000);
        conn.execute(
            "INSERT INTO requests VALUES ('req_x', 'save_t', X'00', 'gameplay', 1, 'committed', 2, 'now');",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO turn_commits VALUES (1, 1, 2, 'req_x', 'now', '{}', '{}');",
            [],
        )
        .unwrap();
        conn.execute("UPDATE save_meta SET turn_counter = 1;", [])
            .unwrap();

        assert_eq!(
            read_world_snapshot(&conn, Revision::new(1))
                .unwrap()
                .turn_counter,
            0
        );
        assert_eq!(
            read_world_snapshot(&conn, Revision::new(2))
                .unwrap()
                .turn_counter,
            1
        );
    }
}
