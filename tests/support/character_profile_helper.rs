#![allow(dead_code)]

use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use thiserror::Error;

use your_truyen::domain::ids::{AbilityId, EntityId, Revision, validate_control_field};

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ProfileError {
    #[error("Validation failed for field '{0}': {1}")]
    ValidationFailed(String, String),

    #[error("Parse error for measurement '{0}': {1}")]
    ParseError(String, String),

    #[error("Control character detected in field '{0}': {1}")]
    ControlCharacter(String, String),

    #[error("Extreme measurement out of reasonable bounds: {0} = {1}")]
    MeasurementOutOfBounds(String, String),
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum AbilityError {
    #[error("Ability '{0}' is not learned by this character")]
    AbilityNotLearned(String),

    #[error("Active ability slot {0} is empty")]
    EmptyAbilitySlot(usize),

    #[error(
        "Ability '{ability_id}' is currently on cooldown until {cooldown_until_ms}ms (current time: {current_time_ms}ms)"
    )]
    AbilityOnCooldown {
        ability_id: String,
        cooldown_until_ms: u64,
        current_time_ms: u64,
    },

    #[error(
        "Insufficient resource to execute ability '{ability_id}': requires {required} {resource}, but character only has {available}"
    )]
    InsufficientResource {
        ability_id: String,
        resource: &'static str,
        required: u64,
        available: u64,
    },

    #[error("Character is under Sealed status condition and cannot execute abilities")]
    CharacterSealed,

    #[error("Slot index {0} out of bounds (allowed: 1..=4)")]
    InvalidSlotIndex(usize),
}

/// Parses decimal numbers supporting both comma (Vietnamese standard e.g. "175,5") and dot ("175.5").
pub fn parse_vietnamese_decimal(input: &str) -> Result<f64, ProfileError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(ProfileError::ParseError(
            "measurement".to_string(),
            "Empty string cannot be parsed as decimal".to_string(),
        ));
    }

    let normalized = trimmed.replace(',', ".");
    let val: f64 = normalized.parse().map_err(|e| {
        ProfileError::ParseError(
            "measurement".to_string(),
            format!("Cannot parse '{}': {}", trimmed, e),
        )
    })?;

    if val.is_nan() || val.is_infinite() {
        return Err(ProfileError::ParseError(
            "measurement".to_string(),
            "Parsed value is NaN or Infinite".to_string(),
        ));
    }

    Ok(val)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PhysicalMeasurements {
    pub height_cm: Option<f64>,
    pub weight_kg: Option<f64>,
    pub physique: Option<String>,
    pub personality: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CharacterProfile {
    pub character_id: EntityId,
    pub name: String,
    pub measurements: PhysicalMeasurements,
    pub background: String,
}

impl CharacterProfile {
    pub fn new(character_id: EntityId, name: impl Into<String>) -> Self {
        Self {
            character_id,
            name: name.into(),
            measurements: PhysicalMeasurements {
                height_cm: None,
                weight_kg: None,
                physique: None,
                personality: None,
            },
            background: String::new(),
        }
    }

    pub fn validate(&self) -> Result<(), ProfileError> {
        if let Err(e) = validate_control_field("name", &self.name) {
            return Err(ProfileError::ControlCharacter(
                "name".to_string(),
                e.to_string(),
            ));
        }

        if let Some(height) = self.measurements.height_cm
            && (height <= 0.0 || height > 500.0)
        {
            return Err(ProfileError::MeasurementOutOfBounds(
                "height_cm".to_string(),
                format!("{} cm", height),
            ));
        }

        if let Some(weight) = self.measurements.weight_kg
            && (weight <= 0.0 || weight > 1000.0)
        {
            return Err(ProfileError::MeasurementOutOfBounds(
                "weight_kg".to_string(),
                format!("{} kg", weight),
            ));
        }

        if let Some(ref p) = self.measurements.personality
            && let Err(e) = validate_control_field("personality", p)
        {
            return Err(ProfileError::ControlCharacter(
                "personality".to_string(),
                e.to_string(),
            ));
        }

        if let Some(ref ph) = self.measurements.physique
            && let Err(e) = validate_control_field("physique", ph)
        {
            return Err(ProfileError::ControlCharacter(
                "physique".to_string(),
                e.to_string(),
            ));
        }

        Ok(())
    }
}

/// Applies a profile update management transaction in the database, bumping revision.
pub fn update_character_profile_in_db(
    conn: &mut Connection,
    profile: &CharacterProfile,
    summary: &str,
) -> Result<Revision, Box<dyn std::error::Error>> {
    profile.validate()?;

    let tx = conn.transaction()?;

    let current_rev: i64 =
        tx.query_row("SELECT revision FROM save_meta LIMIT 1", [], |r| r.get(0))?;
    let new_rev = current_rev + 1;

    // Update character entity name if changed
    tx.execute(
        "UPDATE entities SET name = ?1 WHERE entity_id = ?2",
        params![profile.name, profile.character_id.as_str()],
    )?;

    // Bump save_meta revision
    tx.execute(
        "UPDATE save_meta SET revision = ?1, updated_at = '2026-01-01T00:00:00Z'",
        params![new_rev],
    )?;

    // Record revision entry
    tx.execute(
        "INSERT INTO save_revisions (revision, committed_at, summary)
         VALUES (?1, '2026-01-01T00:00:00Z', ?2)",
        params![new_rev, summary],
    )?;

    tx.commit()?;
    Ok(Revision::new(new_rev as u64))
}

/// Feature 44: Ability Progression and Slot Execution
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LearnedAbility {
    pub ability_id: AbilityId,
    pub name: String,
    pub level: u32,
    pub proficiency: u32,
    pub qi_cost: u64,
    pub stamina_cost: u64,
    pub cooldown_ms: u64,
    pub base_damage: u64,
}

#[derive(Debug, Clone, Default)]
pub struct CharacterAbilityManager {
    pub learned: BTreeMap<AbilityId, LearnedAbility>,
    pub active_slots: [Option<AbilityId>; 4],
    pub cooldowns: BTreeMap<AbilityId, u64>, // expires_at_game_time_ms
    pub is_sealed: bool,
}

impl CharacterAbilityManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn learn_ability(&mut self, ability: LearnedAbility) {
        self.learned.insert(ability.ability_id.clone(), ability);
    }

    pub fn equip_slot(
        &mut self,
        slot_1_to_4: usize,
        ability_id: &AbilityId,
    ) -> Result<(), AbilityError> {
        if slot_1_to_4 == 0 || slot_1_to_4 > 4 {
            return Err(AbilityError::InvalidSlotIndex(slot_1_to_4));
        }
        if !self.learned.contains_key(ability_id) {
            return Err(AbilityError::AbilityNotLearned(
                ability_id.as_str().to_string(),
            ));
        }
        self.active_slots[slot_1_to_4 - 1] = Some(ability_id.clone());
        Ok(())
    }

    pub fn unequip_slot(&mut self, slot_1_to_4: usize) -> Result<(), AbilityError> {
        if slot_1_to_4 == 0 || slot_1_to_4 > 4 {
            return Err(AbilityError::InvalidSlotIndex(slot_1_to_4));
        }
        self.active_slots[slot_1_to_4 - 1] = None;
        Ok(())
    }

    pub fn level_up_ability(&mut self, ability_id: &AbilityId) -> Result<u32, AbilityError> {
        let ability = self
            .learned
            .get_mut(ability_id)
            .ok_or_else(|| AbilityError::AbilityNotLearned(ability_id.as_str().to_string()))?;

        ability.level += 1;
        ability.base_damage = (ability.base_damage as f32 * 1.2) as u64;
        Ok(ability.level)
    }

    /// Verifies prerequisites and executes an ability in slot 1..=4.
    /// Deducts Qi and Stamina, puts ability on cooldown, and returns calculated damage.
    pub fn execute_slot(
        &mut self,
        slot_1_to_4: usize,
        current_qi: &mut u64,
        current_stamina: &mut u64,
        current_game_time_ms: u64,
    ) -> Result<u64, AbilityError> {
        if self.is_sealed {
            return Err(AbilityError::CharacterSealed);
        }

        if slot_1_to_4 == 0 || slot_1_to_4 > 4 {
            return Err(AbilityError::InvalidSlotIndex(slot_1_to_4));
        }

        let ability_id = self.active_slots[slot_1_to_4 - 1]
            .as_ref()
            .ok_or(AbilityError::EmptyAbilitySlot(slot_1_to_4))?;

        let ability = self
            .learned
            .get(ability_id)
            .ok_or_else(|| AbilityError::AbilityNotLearned(ability_id.as_str().to_string()))?
            .clone();

        // Check cooldown
        if let Some(&expires_at) = self.cooldowns.get(&ability.ability_id)
            && current_game_time_ms < expires_at
        {
            return Err(AbilityError::AbilityOnCooldown {
                ability_id: ability.ability_id.as_str().to_string(),
                cooldown_until_ms: expires_at,
                current_time_ms: current_game_time_ms,
            });
        }

        // Check resources
        if *current_qi < ability.qi_cost {
            return Err(AbilityError::InsufficientResource {
                ability_id: ability.ability_id.as_str().to_string(),
                resource: "Qi",
                required: ability.qi_cost,
                available: *current_qi,
            });
        }

        if *current_stamina < ability.stamina_cost {
            return Err(AbilityError::InsufficientResource {
                ability_id: ability.ability_id.as_str().to_string(),
                resource: "Stamina",
                required: ability.stamina_cost,
                available: *current_stamina,
            });
        }

        // Deduct
        *current_qi -= ability.qi_cost;
        *current_stamina -= ability.stamina_cost;

        // Set cooldown
        let cooldown_until = current_game_time_ms + ability.cooldown_ms;
        self.cooldowns
            .insert(ability.ability_id.clone(), cooldown_until);

        Ok(ability.base_damage)
    }
}
