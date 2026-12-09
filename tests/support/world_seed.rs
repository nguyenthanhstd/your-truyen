#![allow(dead_code, unused_imports)]

use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use your_truyen::domain::character::{
    ActualLifeState, Character, CharacterRole, CharacterStats, CultivationStage,
};
use your_truyen::domain::errors::DomainError;
use your_truyen::domain::ids::{EntityId, LocationId, Revision, SaveId, validate_control_field};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaveMetaSeed {
    pub save_id: String,
    pub schema_version: u32,
    pub revision: u64,
    pub turn_counter: u64,
    pub created_at: String,
    pub updated_at: String,
    pub lineage_root_id: String,
    pub parent_save_id: Option<String>,
    pub parent_revision: Option<u64>,
    pub parent_turn_id: Option<u64>,
    pub branch_kind: String,
    pub branch_note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorldSettingsSeed {
    pub setting_key: String,
    pub setting_value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaveRevisionSeed {
    pub revision: u64,
    pub committed_at: String,
    pub request_id: Option<String>,
    pub turn_id: Option<u64>,
    pub summary: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EntitySeed {
    pub entity_id: String,
    pub kind: String,
    pub name: String,
    pub description: String,
    #[serde(default = "default_active")]
    pub is_active: u32,
}

fn default_active() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CharacterSeed {
    pub character_id: String,
    pub role: String,
    pub location_id: String,
    pub actual_life_state: String,
    pub known_life_status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CharacterStatsSeed {
    pub character_id: String,
    pub hp: u64,
    pub max_hp: u64,
    pub qi: u64,
    pub max_qi: u64,
    pub stamina: u64,
    pub max_stamina: u64,
    pub physical_atk: u64,
    pub spiritual_atk: u64,
    pub physical_def: u64,
    pub spiritual_def: u64,
    pub speed: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocationSeed {
    pub location_id: String,
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub danger_level: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocationEdgeSeed {
    pub from_location_id: String,
    pub to_location_id: String,
    pub travel_time_ms: u64,
    #[serde(default = "default_bidirectional")]
    pub is_bidirectional: u32,
    pub description: Option<String>,
}

fn default_bidirectional() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocumentSeed {
    pub document_id: String,
    pub path: String,
    pub title: String,
    pub content: String,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EntityDocumentSeed {
    pub entity_id: String,
    pub document_id: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MinimalWorldData {
    pub save_meta: Option<SaveMetaSeed>,
    #[serde(default)]
    pub world_settings: Vec<WorldSettingsSeed>,
    #[serde(default)]
    pub save_revisions: Vec<SaveRevisionSeed>,
    #[serde(default)]
    pub entities: Vec<EntitySeed>,
    #[serde(default)]
    pub characters: Vec<CharacterSeed>,
    #[serde(default)]
    pub character_stats: Vec<CharacterStatsSeed>,
    #[serde(default)]
    pub locations: Vec<LocationSeed>,
    #[serde(default)]
    pub location_edges: Vec<LocationEdgeSeed>,
    #[serde(default)]
    pub documents: Vec<DocumentSeed>,
    #[serde(default)]
    pub entity_documents: Vec<EntityDocumentSeed>,
}

#[derive(Debug, thiserror::Error)]
pub enum SeedInvariantError {
    #[error("Dangling entity ID referenced: {0}")]
    DanglingEntityId(String),
    #[error("Location ID not found in locations table: {0}")]
    DanglingLocationId(String),
    #[error("Document ID not found in documents table: {0}")]
    DanglingDocumentId(String),
    #[error("Invalid edge definition: from={from}, to={to}, reason={reason}")]
    InvalidEdge {
        from: String,
        to: String,
        reason: String,
    },
    #[error("Stat invariant violation for character {character_id}: {reason}")]
    StatInvariantViolation {
        character_id: String,
        reason: String,
    },
    #[error("Player character missing or duplicate in seed (found {found})")]
    InvalidPlayerCount { found: usize },
    #[error("Document {doc_id} sha256 mismatch: expected {expected}, found {found}")]
    InvalidDocumentSha256 {
        doc_id: String,
        expected: String,
        found: String,
    },
    #[error("Domain validation error: {0}")]
    Domain(#[from] DomainError),
    #[error("Save meta missing from seed")]
    MissingSaveMeta,
}

pub fn load_minimal_world_fixture() -> Result<MinimalWorldData, Box<dyn std::error::Error>> {
    let json_str = include_str!("../fixtures/minimal_world.json");
    let seed: MinimalWorldData = serde_json::from_str(json_str)?;
    validate_seed_invariants(&seed)?;
    Ok(seed)
}

pub fn default_minimal_world() -> MinimalWorldData {
    load_minimal_world_fixture().expect("Fixture minimal_world.json phải hợp lệ")
}

pub fn validate_seed_invariants(seed: &MinimalWorldData) -> Result<(), SeedInvariantError> {
    let save_meta = seed
        .save_meta
        .as_ref()
        .ok_or(SeedInvariantError::MissingSaveMeta)?;

    // 1. Kiểm tra an toàn SaveId
    SaveId::new(&save_meta.save_id)?;

    // 2. Thu thập IDs
    let mut entity_ids = BTreeSet::new();
    for ent in &seed.entities {
        validate_control_field("entity.id", &ent.entity_id)?;
        EntityId::new(&ent.entity_id)?;
        entity_ids.insert(ent.entity_id.clone());
    }

    let mut location_ids = BTreeSet::new();
    for loc in &seed.locations {
        validate_control_field("location.id", &loc.location_id)?;
        LocationId::new(&loc.location_id)?;
        if !entity_ids.contains(&loc.location_id) {
            return Err(SeedInvariantError::DanglingEntityId(
                loc.location_id.clone(),
            ));
        }
        location_ids.insert(loc.location_id.clone());
    }

    let mut doc_ids = BTreeSet::new();
    for doc in &seed.documents {
        validate_control_field("document.id", &doc.document_id)?;
        if !entity_ids.contains(&doc.document_id) {
            return Err(SeedInvariantError::DanglingEntityId(
                doc.document_id.clone(),
            ));
        }
        use sha2::{Digest, Sha256};
        let hash_bytes = Sha256::digest(doc.content.as_bytes());
        let computed_hash: String = hash_bytes.iter().map(|b| format!("{:02x}", b)).collect();
        if computed_hash != doc.sha256 {
            return Err(SeedInvariantError::InvalidDocumentSha256 {
                doc_id: doc.document_id.clone(),
                expected: computed_hash,
                found: doc.sha256.clone(),
            });
        }
        doc_ids.insert(doc.document_id.clone());
    }

    // 3. Kiểm tra character & stats
    let mut player_count = 0;
    let mut stats_map = BTreeMap::new();
    for st in &seed.character_stats {
        stats_map.insert(st.character_id.clone(), st);
    }

    for ch in &seed.characters {
        validate_control_field("character.id", &ch.character_id)?;
        EntityId::new(&ch.character_id)?;

        if !entity_ids.contains(&ch.character_id) {
            return Err(SeedInvariantError::DanglingEntityId(
                ch.character_id.clone(),
            ));
        }
        if !location_ids.contains(&ch.location_id) {
            return Err(SeedInvariantError::DanglingLocationId(
                ch.location_id.clone(),
            ));
        }

        if ch.role == "player" {
            player_count += 1;
        }

        if let Some(stats) = stats_map.get(&ch.character_id) {
            if stats.hp > stats.max_hp {
                return Err(SeedInvariantError::StatInvariantViolation {
                    character_id: ch.character_id.clone(),
                    reason: format!("hp ({}) vượt quá max_hp ({})", stats.hp, stats.max_hp),
                });
            }
            if stats.qi > stats.max_qi {
                return Err(SeedInvariantError::StatInvariantViolation {
                    character_id: ch.character_id.clone(),
                    reason: format!("qi ({}) vượt quá max_qi ({})", stats.qi, stats.max_qi),
                });
            }
            if stats.stamina > stats.max_stamina {
                return Err(SeedInvariantError::StatInvariantViolation {
                    character_id: ch.character_id.clone(),
                    reason: format!(
                        "stamina ({}) vượt quá max_stamina ({})",
                        stats.stamina, stats.max_stamina
                    ),
                });
            }
            if ch.actual_life_state == "dead" && stats.hp > 0 {
                return Err(SeedInvariantError::StatInvariantViolation {
                    character_id: ch.character_id.clone(),
                    reason: "nhân vật đã chết không thể có hp > 0".to_string(),
                });
            }
        }
    }

    if player_count != 1 {
        return Err(SeedInvariantError::InvalidPlayerCount {
            found: player_count,
        });
    }

    // 4. Kiểm tra edges
    for edge in &seed.location_edges {
        if !location_ids.contains(&edge.from_location_id) {
            return Err(SeedInvariantError::InvalidEdge {
                from: edge.from_location_id.clone(),
                to: edge.to_location_id.clone(),
                reason: "from_location_id không tồn tại trong locations".to_string(),
            });
        }
        if !location_ids.contains(&edge.to_location_id) {
            return Err(SeedInvariantError::InvalidEdge {
                from: edge.from_location_id.clone(),
                to: edge.to_location_id.clone(),
                reason: "to_location_id không tồn tại trong locations".to_string(),
            });
        }
    }

    // 5. Kiểm tra entity_documents
    for ed in &seed.entity_documents {
        if !entity_ids.contains(&ed.entity_id) {
            return Err(SeedInvariantError::DanglingEntityId(ed.entity_id.clone()));
        }
        if !doc_ids.contains(&ed.document_id) {
            return Err(SeedInvariantError::DanglingDocumentId(
                ed.document_id.clone(),
            ));
        }
    }

    Ok(())
}

pub fn inject_seed_data(
    conn: &mut Connection,
    seed: &MinimalWorldData,
) -> Result<(), Box<dyn std::error::Error>> {
    let tx = conn.transaction()?;

    // 1. save_meta
    if let Some(ref meta) = seed.save_meta {
        tx.execute(
            "INSERT OR REPLACE INTO save_meta (
                save_id, schema_version, revision, turn_counter,
                created_at, updated_at, lineage_root_id, parent_save_id,
                parent_revision, parent_turn_id, branch_kind, branch_note
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                meta.save_id,
                meta.schema_version,
                meta.revision as i64,
                meta.turn_counter as i64,
                meta.created_at,
                meta.updated_at,
                meta.lineage_root_id,
                meta.parent_save_id,
                meta.parent_revision.map(|r| r as i64),
                meta.parent_turn_id.map(|t| t as i64),
                meta.branch_kind,
                meta.branch_note,
            ],
        )?;
    }

    // 2. world_settings
    for ws in &seed.world_settings {
        tx.execute(
            "INSERT OR REPLACE INTO world_settings (setting_key, setting_value) VALUES (?1, ?2)",
            params![ws.setting_key, ws.setting_value],
        )?;
    }

    // 3. save_revisions
    for rev in &seed.save_revisions {
        tx.execute(
            "INSERT OR REPLACE INTO save_revisions (revision, committed_at, request_id, turn_id, summary)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                rev.revision as i64,
                rev.committed_at,
                rev.request_id,
                rev.turn_id.map(|t| t as i64),
                rev.summary,
            ],
        )?;
    }

    // 4. entities
    for ent in &seed.entities {
        tx.execute(
            "INSERT OR REPLACE INTO entities (entity_id, kind, name, description, is_active)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                ent.entity_id,
                ent.kind,
                ent.name,
                ent.description,
                ent.is_active
            ],
        )?;
    }

    // 5. locations
    for loc in &seed.locations {
        tx.execute(
            "INSERT OR REPLACE INTO locations (location_id, name, description, danger_level)
             VALUES (?1, ?2, ?3, ?4)",
            params![loc.location_id, loc.name, loc.description, loc.danger_level],
        )?;
    }

    // 6. location_edges
    for edge in &seed.location_edges {
        tx.execute(
            "INSERT OR REPLACE INTO location_edges (from_location_id, to_location_id, travel_time_ms, is_bidirectional, description)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                edge.from_location_id,
                edge.to_location_id,
                edge.travel_time_ms as i64,
                edge.is_bidirectional,
                edge.description,
            ],
        )?;
    }

    // 7. characters
    for ch in &seed.characters {
        tx.execute(
            "INSERT OR REPLACE INTO characters (character_id, role, location_id, actual_life_state, known_life_status)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                ch.character_id,
                ch.role,
                ch.location_id,
                ch.actual_life_state,
                ch.known_life_status,
            ],
        )?;
    }

    // 8. character_stats
    for st in &seed.character_stats {
        // Bảng live phải mang đủ 22 cột mà `snapshot_per_revision` sao chép, nếu không thì
        // rewind (đọc từ `*_by_revision`) trả về bộ chỉ số khác với lúc seed và test
        // round-trip sẽ sai lệch một cách khó hiểu.
        tx.execute(
            "INSERT OR REPLACE INTO character_stats (
                character_id, hp, max_hp, qi, max_qi, stamina, max_stamina,
                physical_atk, spiritual_atk, physical_def, spiritual_def, speed,
                attack, defense, accuracy, evasion, cultivation_progress,
                strength, agility, vitality, energy, unspent_points
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12,
                      ?13, ?14, ?15, ?16, 0, 10, 10, 10, 10, 0)",
            params![
                st.character_id,
                st.hp as i64,
                st.max_hp as i64,
                st.qi as i64,
                st.max_qi as i64,
                st.stamina as i64,
                st.max_stamina as i64,
                st.physical_atk as i64,
                st.spiritual_atk as i64,
                st.physical_def as i64,
                st.spiritual_def as i64,
                st.speed as i64,
                (st.physical_atk + st.spiritual_atk) as i64,
                (st.physical_def + st.spiritual_def) as i64,
                (80 + st.speed) as i64,
                st.speed as i64,
            ],
        )?;
    }

    // 9. documents
    for doc in &seed.documents {
        tx.execute(
            "INSERT OR REPLACE INTO documents (document_id, path, title, content, sha256)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                doc.document_id,
                doc.path,
                doc.title,
                doc.content,
                doc.sha256
            ],
        )?;
    }

    // 10. entity_documents
    for ed in &seed.entity_documents {
        tx.execute(
            "INSERT OR REPLACE INTO entity_documents (entity_id, document_id) VALUES (?1, ?2)",
            params![ed.entity_id, ed.document_id],
        )?;
    }

    // 11. Bảng bất biến theo revision: reader đọc snapshot lịch sử từ đây nên fixture
    //     phải chụp lại đúng trạng thái tại revision của save_meta.
    let rev = seed.save_meta.as_ref().map(|m| m.revision).unwrap_or(1) as i64;
    let game_time_ms: i64 = seed
        .world_settings
        .iter()
        .find(|ws| ws.setting_key == "game_time_ms")
        .and_then(|ws| ws.setting_value.parse::<i64>().ok())
        .unwrap_or(0);
    tx.execute(
        "INSERT OR REPLACE INTO world_state_revisions (revision, game_time_ms) VALUES (?1, ?2)",
        params![rev, game_time_ms],
    )?;
    for loc in &seed.locations {
        tx.execute(
            "INSERT OR REPLACE INTO world_locations_by_revision
                (revision, location_id, name, description, danger_level)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                rev,
                loc.location_id,
                loc.name,
                loc.description,
                loc.danger_level
            ],
        )?;
    }
    for edge in &seed.location_edges {
        tx.execute(
            "INSERT OR REPLACE INTO world_edges_by_revision
                (revision, from_location_id, to_location_id, travel_time_ms, is_bidirectional, description)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                rev,
                edge.from_location_id,
                edge.to_location_id,
                edge.travel_time_ms as i64,
                edge.is_bidirectional,
                edge.description,
            ],
        )?;
    }
    for ch in &seed.characters {
        tx.execute(
            "INSERT OR REPLACE INTO characters_by_revision
                (revision, character_id, role, location_id, actual_life_state, known_life_status, age_at_creation)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL)",
            params![
                rev,
                ch.character_id,
                ch.role,
                ch.location_id,
                ch.actual_life_state,
                ch.known_life_status,
            ],
        )?;
    }
    for st in &seed.character_stats {
        tx.execute(
            "INSERT OR REPLACE INTO character_stats_by_revision (
                revision, character_id, hp, max_hp, qi, max_qi, stamina, max_stamina,
                attack, defense, accuracy, evasion, cultivation_progress
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 0)",
            params![
                rev,
                st.character_id,
                st.hp as i64,
                st.max_hp as i64,
                st.qi as i64,
                st.max_qi as i64,
                st.stamina as i64,
                st.max_stamina as i64,
                (st.physical_atk + st.spiritual_atk) as i64,
                (st.physical_def + st.spiritual_def) as i64,
                (80 + st.speed) as i64,
                st.speed as i64,
            ],
        )?;
    }
    for doc in &seed.documents {
        tx.execute(
            "INSERT OR REPLACE INTO documents_by_revision (revision, path, content)
             VALUES (?1, ?2, ?3)",
            params![rev, doc.path, doc.content],
        )?;
    }

    // 12. Cửa hàng + cảnh giới khởi đầu, để test tích hợp chạm được đường mua/bán và tu luyện
    //     thật (resolver + writer) thay vì chỉ dùng helper giả. Không seed inventory/currency
    //     vì các test hiện có đang khẳng định số dư/túi đồ chính xác sau phần thưởng nhiệm vụ.
    for (offer_id, item_def_id, unit_price, stock) in [
        ("offer_hoi_linh_dan", "item_hoi_linh_dan", 20_i64, 20_i64),
        ("offer_tu_khi_dan", "item_tu_khi_dan", 25_i64, 20_i64),
    ] {
        let location_id = seed
            .locations
            .first()
            .map(|l| l.location_id.as_str())
            .unwrap_or("loc_sect_gate");
        tx.execute(
            "INSERT OR REPLACE INTO shop_offers
                (offer_id, location_id, seller_id, item_def_id, unit_price, stock, is_buy_offer)
             VALUES (?1, ?2, 'entity_system_treasury', ?3, ?4, ?5, 1)",
            params![offer_id, location_id, item_def_id, unit_price, stock],
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO shop_stock_by_revision (revision, offer_id, stock)
             VALUES (?1, ?2, ?3)",
            params![rev, offer_id, stock],
        )?;
    }
    for ch in &seed.characters {
        tx.execute(
            "INSERT OR REPLACE INTO cultivation_state
                (revision, character_id, realm_id, realm_name, stage, progress, breakthrough_threshold, is_sealed)
             VALUES (?1, ?2, 'qi_refinement', 'Luyện Khí', 1, 0, 100, 0)",
            params![rev, ch.character_id],
        )?;
    }

    tx.commit()?;

    // Foreign key check xác minh toàn vẹn
    let mut stmt = conn.prepare("PRAGMA foreign_key_check")?;
    let mut rows = stmt.query([])?;
    if rows.next()?.is_some() {
        return Err("Dữ liệu nạp vi phạm ràng buộc Foreign Key của SQLite".into());
    }

    Ok(())
}

pub fn apply_schema_0001(conn: &mut Connection) -> Result<(), Box<dyn std::error::Error>> {
    // Chạy toàn bộ migration đã đăng ký (kể cả bảng trạng thái theo revision của 0002/0003)
    // để fixture thử nghiệm có cùng schema với sản phẩm.
    your_truyen::storage::migrations::run_migrations(conn)?;
    Ok(())
}

/// Nạp dữ liệu thế giới tối thiểu vào một connection đã mở và trả về revision ban đầu
pub fn seed_minimal_world(conn: &mut Connection) -> Result<Revision, Box<dyn std::error::Error>> {
    your_truyen::storage::migrations::run_migrations(conn)?;
    let seed = load_minimal_world_fixture()?;
    inject_seed_data(conn, &seed)?;
    let rev_num = seed.save_meta.as_ref().map(|m| m.revision).unwrap_or(1);
    Ok(Revision::new(rev_num))
}

pub fn seed_in_memory_db() -> Result<Connection, Box<dyn std::error::Error>> {
    let mut conn = Connection::open_in_memory()?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    apply_schema_0001(&mut conn)?;
    let seed = load_minimal_world_fixture()?;
    inject_seed_data(&mut conn, &seed)?;
    Ok(conn)
}

pub fn seed_database_at(path: &Path) -> Result<Connection, Box<dyn std::error::Error>> {
    let mut conn = Connection::open(path)?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.pragma_update(None, "synchronous", "FULL")?;
    conn.pragma_update(None, "busy_timeout", 5000)?;

    apply_schema_0001(&mut conn)?;
    let seed = load_minimal_world_fixture()?;
    inject_seed_data(&mut conn, &seed)?;
    Ok(conn)
}

pub fn build_characters_from_seed(
    seed: &MinimalWorldData,
) -> Result<BTreeMap<EntityId, Character>, DomainError> {
    let mut entities_map = BTreeMap::new();
    for ent in &seed.entities {
        entities_map.insert(ent.entity_id.clone(), ent.name.clone());
    }

    let mut stats_map = BTreeMap::new();
    for st in &seed.character_stats {
        stats_map.insert(st.character_id.clone(), st);
    }

    let mut result = BTreeMap::new();
    for ch in &seed.characters {
        let ent_id = EntityId::new(&ch.character_id)?;
        let name = entities_map
            .get(&ch.character_id)
            .cloned()
            .unwrap_or_else(|| ch.character_id.clone());

        let role = if ch.role == "player" {
            CharacterRole::Player
        } else {
            CharacterRole::Npc
        };

        let actual_life_state = match ch.actual_life_state.as_str() {
            "dead" => ActualLifeState::Dead,
            "unconscious" => ActualLifeState::Unconscious,
            _ => ActualLifeState::Alive,
        };

        let loc_id = LocationId::new(&ch.location_id)?;

        let stats = if let Some(st) = stats_map.get(&ch.character_id) {
            CharacterStats {
                hp: st.hp,
                max_hp: st.max_hp,
                qi: st.qi,
                max_qi: st.max_qi,
                stamina: st.stamina,
                max_stamina: st.max_stamina,
                attack: st.physical_atk,
                defense: st.physical_def,
                accuracy: 90,
                evasion: 10,
                cultivation_progress: 0,
                strength: 10,
                agility: 10,
                vitality: 10,
                energy: 10,
                unspent_points: 0,
            }
        } else {
            CharacterStats {
                hp: 100,
                max_hp: 100,
                qi: 50,
                max_qi: 50,
                stamina: 100,
                max_stamina: 100,
                attack: 10,
                defense: 10,
                accuracy: 90,
                evasion: 10,
                cultivation_progress: 0,
                strength: 10,
                agility: 10,
                vitality: 10,
                energy: 10,
                unspent_points: 0,
            }
        };

        let character = Character {
            id: ent_id.clone(),
            name,
            role,
            age_at_creation: Some(18),
            birth_game_time_ms: None,
            actual_life_state,
            location_id: loc_id,
            level: 1,
            cultivation: CultivationStage {
                realm_id: "qi_refinement".to_string(),
                realm_name: "Luyện Khí".to_string(),
                stage: 1,
            },
            stats,
            status_effects: BTreeMap::new(),
            is_heaven_enemy: false,
        };

        character.validate()?;
        result.insert(ent_id, character);
    }

    Ok(result)
}

/// Tiện ích builder linh hoạt nạp trực tiếp vào SQLite
#[derive(Debug, Clone)]
pub struct MinimalWorldSeed {
    pub save_id: SaveId,
    pub world_seed: u64,
    pub player_id: String,
    pub player_name: String,
    pub player_hp: u64,
    pub player_max_hp: u64,
    pub player_location: LocationId,
    pub npc_id: String,
    pub npc_location: LocationId,
    pub connect_locations: bool,
}

pub struct WorldSeedBuilder {
    seed: MinimalWorldSeed,
}

impl Default for WorldSeedBuilder {
    fn default() -> Self {
        Self {
            seed: MinimalWorldSeed {
                save_id: SaveId::new("save_test_001").unwrap(),
                world_seed: 42,
                player_id: "player_1".to_string(),
                player_name: "Lâm Phong".to_string(),
                player_hp: 90,
                player_max_hp: 100,
                player_location: LocationId::new("loc_sect_gate").unwrap(),
                npc_id: "npc_002".to_string(),
                npc_location: LocationId::new("loc_outer_courtyard").unwrap(),
                connect_locations: true,
            },
        }
    }
}

impl WorldSeedBuilder {
    pub fn with_save_id(mut self, save_id: SaveId) -> Self {
        self.seed.save_id = save_id;
        self
    }

    pub fn with_player_hp(mut self, hp: u64, max_hp: u64) -> Self {
        self.seed.player_hp = hp;
        self.seed.player_max_hp = max_hp;
        self
    }

    pub fn with_disconnected_locations(mut self) -> Self {
        self.seed.connect_locations = false;
        self
    }

    pub fn build(self) -> MinimalWorldSeed {
        self.seed
    }
}

impl MinimalWorldSeed {
    pub fn apply(&self, conn: &mut Connection) -> Result<(), Box<dyn std::error::Error>> {
        let mut data = default_minimal_world();
        if let Some(ref mut meta) = data.save_meta {
            meta.save_id = self.save_id.as_str().to_string();
            meta.lineage_root_id = self.save_id.as_str().to_string();
        }
        for st in &mut data.character_stats {
            if st.character_id == self.player_id {
                st.hp = self.player_hp;
                st.max_hp = self.player_max_hp;
            }
        }
        if !self.connect_locations {
            data.location_edges.clear();
        }
        validate_seed_invariants(&data)?;
        inject_seed_data(conn, &data)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_minimal_world_fixture_loads_and_validates() {
        let world_data =
            load_minimal_world_fixture().expect("Fixture minimal_world.json phải hợp lệ");
        assert!(world_data.save_meta.is_some());
        assert_eq!(world_data.characters.len(), 2);
        assert_eq!(world_data.locations.len(), 2);
    }

    #[test]
    fn test_validate_seed_invariants_rejects_dangling_entity() {
        let mut world_data = default_minimal_world();
        world_data.characters[0].location_id = "loc_non_existent".to_string();
        let err = validate_seed_invariants(&world_data).unwrap_err();
        assert!(matches!(err, SeedInvariantError::DanglingLocationId(_)));
    }

    #[test]
    fn test_validate_seed_invariants_rejects_invalid_stats() {
        let mut world_data = default_minimal_world();
        world_data.character_stats[0].hp = 999;
        world_data.character_stats[0].max_hp = 100;
        let err = validate_seed_invariants(&world_data).unwrap_err();
        assert!(matches!(
            err,
            SeedInvariantError::StatInvariantViolation { .. }
        ));
    }

    #[test]
    fn test_seed_in_memory_and_query() {
        let conn = seed_in_memory_db().expect("seed in-memory db thành công");
        let rev: i64 = conn
            .query_row("SELECT revision FROM save_meta LIMIT 1", [], |r| r.get(0))
            .expect("đọc revision");
        assert_eq!(rev, 1);

        let char_count: i64 = conn
            .query_row("SELECT count(*) FROM characters", [], |r| r.get(0))
            .expect("đếm characters");
        assert_eq!(char_count, 2);
    }

    #[test]
    fn test_build_characters_from_seed() {
        let world_data = default_minimal_world();
        let chars = build_characters_from_seed(&world_data).expect("build characters thành công");
        assert_eq!(chars.len(), 2);

        let player_id = EntityId::new("player_1").unwrap();
        let player = chars.get(&player_id).unwrap();
        assert_eq!(player.name, "Lâm Phong");
        assert_eq!(player.role, CharacterRole::Player);
        assert_eq!(player.stats.hp, 90);
        assert_eq!(player.location_id.as_str(), "loc_sect_gate");
    }
}
