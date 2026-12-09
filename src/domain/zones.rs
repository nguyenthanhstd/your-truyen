//! Phân loại khu vực, bảo hộ vùng an toàn và hiểm họa (`.plan/17`, T54).
//!
//! Ba loại khu vực là **thuộc tính của địa điểm**, không phải màu sống/chết của nhân
//! vật:
//!
//! - `Safe` — không sinh phục kích, không bị địch tấn công, không sát thương môi
//!   trường tự phát.
//! - `Mixed` — 50/50 theo **cơ hội khám phá** (xem [`crate::domain::encounters`]),
//!   không phải mỗi tin nhắn.
//! - `Dangerous` — có nguồn đe dọa đang tồn tại hoặc khu vực đe dọa xác định; người
//!   chơi có thể tránh, chuẩn bị, rút lui hoặc đánh, **không chết chỉ vì bước vào**.
//!
//! Module này thuần dữ liệu: không I/O, không GUI, không đọc đồng hồ hệ thống.

use serde::{Deserialize, Serialize};

use crate::domain::errors::DomainError;
use crate::domain::ids::{EntityId, LocationId, Revision, validate_control_field};

/// Ngưỡng `danger_level` từ đó một địa điểm được coi là `Dangerous`. Khớp với cảnh
/// báo điểm xuất phát nguy hiểm trong `engine::bootstrap`.
pub const DANGEROUS_LEVEL_THRESHOLD: u32 = 5;

/// `danger_level` tối đa mà một địa điểm được phép khai báo.
pub const MAX_DANGER_LEVEL: u32 = 10;

/// Phiên bản chính sách khu vực. Đổi ngưỡng/phân loại phải tăng version để snapshot
/// cũ giữ nguyên cách diễn giải.
pub const ZONE_POLICY_VERSION: &str = "zone_policy_v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DangerClass {
    Safe,
    Mixed,
    Dangerous,
}

impl DangerClass {
    /// Suy ra loại khu vực từ `locations.danger_level` (`0..=10`).
    ///
    /// `0` là an toàn, `1..=4` là hỗn hợp, `>= 5` là nguy hiểm. Giá trị vượt
    /// [`MAX_DANGER_LEVEL`] bị kẹp về `Dangerous` thay vì panic — dữ liệu đã được
    /// validate ở biên tạo thế giới.
    pub const fn from_danger_level(level: u32) -> Self {
        if level == 0 {
            Self::Safe
        } else if level < DANGEROUS_LEVEL_THRESHOLD {
            Self::Mixed
        } else {
            Self::Dangerous
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Safe => "safe",
            Self::Mixed => "mixed",
            Self::Dangerous => "dangerous",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, DomainError> {
        match raw {
            "safe" => Ok(Self::Safe),
            "mixed" => Ok(Self::Mixed),
            "dangerous" => Ok(Self::Dangerous),
            other => Err(DomainError::ValidationFailed {
                field: "danger_class",
                reason: format!("giá trị '{other}' không thuộc safe/mixed/dangerous"),
            }),
        }
    }

    /// Khu an toàn chặn mọi sinh địch tự phát.
    pub const fn allows_hostile_spawn(self) -> bool {
        !matches!(self, Self::Safe)
    }

    /// Khu an toàn chặn sát thương môi trường tự phát.
    pub const fn allows_ambient_damage(self) -> bool {
        !matches!(self, Self::Safe)
    }

    /// Khu an toàn chặn đòn đánh chủ động của địch.
    pub const fn allows_enemy_attack(self) -> bool {
        !matches!(self, Self::Safe)
    }

    /// Chỉ khu hỗn hợp mới tung roll 50/50 theo cơ hội khám phá.
    pub const fn rolls_encounter(self) -> bool {
        matches!(self, Self::Mixed)
    }

    /// Khu nguy hiểm có nguồn đe dọa thường trực (không cần roll).
    pub const fn has_standing_threat(self) -> bool {
        matches!(self, Self::Dangerous)
    }
}

/// Loại hành động thù địch cần kiểm tra trước khi cho phép xảy ra trong khu vực.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostileAction {
    /// Sinh địch/phục kích tự phát.
    HostileSpawn,
    /// Sát thương môi trường (khí độc, bẫy tự động, thiên nhiên).
    AmbientDamage,
    /// Đòn đánh chủ động của kẻ địch đang có mặt.
    EnemyAttack,
}

impl HostileAction {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::HostileSpawn => "hostile_spawn",
            Self::AmbientDamage => "ambient_damage",
            Self::EnemyAttack => "enemy_attack",
        }
    }
}

/// Bảo hộ của một khu an toàn. Được tạo từ `DangerClass::Safe` và lưu kèm revision để
/// snapshot cũ giữ nguyên chính sách đã áp.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SafeZoneProtection {
    pub location_id: LocationId,
    pub blocks_hostile_spawn: bool,
    pub blocks_ambient_damage: bool,
    pub blocks_enemy_attack: bool,
    pub policy_version: String,
}

impl SafeZoneProtection {
    /// Bảo hộ mặc định của khu an toàn: chặn cả ba loại hành động thù địch.
    pub fn for_safe_zone(location_id: LocationId) -> Self {
        Self {
            location_id,
            blocks_hostile_spawn: true,
            blocks_ambient_damage: true,
            blocks_enemy_attack: true,
            policy_version: ZONE_POLICY_VERSION.to_string(),
        }
    }

    pub fn validate(&self) -> Result<(), DomainError> {
        validate_control_field("safe_zone_protection.policy_version", &self.policy_version)?;
        if self.policy_version.trim().is_empty() {
            return Err(DomainError::ValidationFailed {
                field: "safe_zone_protection.policy_version",
                reason: "không được rỗng".to_string(),
            });
        }
        Ok(())
    }

    /// `true` khi hành động thù địch bị bảo hộ chặn tại khu vực này.
    pub fn blocks(&self, action: HostileAction) -> bool {
        match action {
            HostileAction::HostileSpawn => self.blocks_hostile_spawn,
            HostileAction::AmbientDamage => self.blocks_ambient_damage,
            HostileAction::EnemyAttack => self.blocks_enemy_attack,
        }
    }
}

/// Cách một hiểm họa được kích hoạt. Mỗi hiểm họa phải có dấu hiệu quan sát được để
/// người chơi có căn cứ phòng tránh (`.plan/17 §3`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HazardTriggerKind {
    /// Đến gần quá ngưỡng (boss ngủ, bẫy áp lực).
    Proximity,
    /// Gây tiếng động vượt ngưỡng.
    Noise,
    /// Bẫy kích hoạt khi bước vào ô/khu vực.
    Trap,
    /// Hết thời gian đếm ngược theo giờ game.
    Timed,
}

impl HazardTriggerKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Proximity => "proximity",
            Self::Noise => "noise",
            Self::Trap => "trap",
            Self::Timed => "timed",
        }
    }
}

/// Một hiểm họa có trigger, ngưỡng, dấu hiệu quan sát được và hậu quả xác định.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HazardTrigger {
    pub hazard_id: String,
    pub location_id: LocationId,
    pub trigger_kind: HazardTriggerKind,
    /// Ngưỡng kích hoạt theo đơn vị của `trigger_kind` (khoảng cách, độ ồn, mili-giây).
    pub threshold: u32,
    /// Dấu hiệu người chơi quan sát được trước khi kích hoạt.
    pub observable_sign: String,
    /// Sát thương cơ bản khi kích hoạt; `0` nghĩa là hiểm họa không gây sát thương trực tiếp.
    pub damage: u64,
    pub policy_version: String,
}

impl HazardTrigger {
    pub fn validate(&self) -> Result<(), DomainError> {
        validate_control_field("hazard_trigger.hazard_id", &self.hazard_id)?;
        validate_control_field("hazard_trigger.observable_sign", &self.observable_sign)?;
        validate_control_field("hazard_trigger.policy_version", &self.policy_version)?;
        if self.hazard_id.trim().is_empty() {
            return Err(DomainError::ValidationFailed {
                field: "hazard_trigger.hazard_id",
                reason: "không được rỗng".to_string(),
            });
        }
        if self.observable_sign.trim().is_empty() {
            return Err(DomainError::ValidationFailed {
                field: "hazard_trigger.observable_sign",
                reason: "hiểm họa phải có dấu hiệu quan sát được".to_string(),
            });
        }
        if self.policy_version.trim().is_empty() {
            return Err(DomainError::ValidationFailed {
                field: "hazard_trigger.policy_version",
                reason: "không được rỗng".to_string(),
            });
        }
        Ok(())
    }

    /// Hiểm họa có kích hoạt với `observed` (khoảng cách/độ ồn/giờ game) hay không.
    /// `Timed` kích hoạt khi `observed >= threshold`; các loại khác kích hoạt khi
    /// `observed <= threshold` (càng gần/càng ồn càng nguy hiểm).
    pub fn is_triggered(&self, observed: u32) -> bool {
        match self.trigger_kind {
            HazardTriggerKind::Timed => observed >= self.threshold,
            HazardTriggerKind::Proximity | HazardTriggerKind::Noise | HazardTriggerKind::Trap => {
                observed <= self.threshold
            }
        }
    }
}

/// Một nguồn đe dọa đang tồn tại trong khu vực. Không có threat mới **không** xóa
/// threat cũ (`.plan/17 §3`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreatInstance {
    pub threat_id: String,
    pub location_id: LocationId,
    pub source_entity_id: EntityId,
    pub power_level: u32,
    pub is_active: bool,
    /// Revision mà threat xuất hiện; dùng để đọc lại đúng nhánh lịch sử.
    pub spawned_at_revision: Revision,
}

impl ThreatInstance {
    pub fn validate(&self) -> Result<(), DomainError> {
        validate_control_field("threat_instance.threat_id", &self.threat_id)?;
        if self.threat_id.trim().is_empty() {
            return Err(DomainError::ValidationFailed {
                field: "threat_instance.threat_id",
                reason: "không được rỗng".to_string(),
            });
        }
        Ok(())
    }

    /// Threat còn hiệu lực tại `revision` đang đọc.
    pub fn is_present_at(&self, revision: Revision) -> bool {
        self.is_active && self.spawned_at_revision <= revision
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn loc(id: &str) -> LocationId {
        LocationId::new(id).unwrap()
    }

    #[test]
    fn danger_class_maps_from_danger_level() {
        assert_eq!(DangerClass::from_danger_level(0), DangerClass::Safe);
        assert_eq!(DangerClass::from_danger_level(1), DangerClass::Mixed);
        assert_eq!(DangerClass::from_danger_level(4), DangerClass::Mixed);
        assert_eq!(DangerClass::from_danger_level(5), DangerClass::Dangerous);
        assert_eq!(DangerClass::from_danger_level(10), DangerClass::Dangerous);
        // Giá trị vượt biên bị kẹp về Dangerous thay vì panic.
        assert_eq!(DangerClass::from_danger_level(99), DangerClass::Dangerous);
    }

    #[test]
    fn danger_class_round_trips_through_str() {
        for class in [
            DangerClass::Safe,
            DangerClass::Mixed,
            DangerClass::Dangerous,
        ] {
            assert_eq!(DangerClass::parse(class.as_str()).unwrap(), class);
        }
        assert!(DangerClass::parse("hostile").is_err());
    }

    #[test]
    fn safe_zone_blocks_all_hostile_actions() {
        let class = DangerClass::from_danger_level(0);
        assert!(!class.allows_hostile_spawn());
        assert!(!class.allows_ambient_damage());
        assert!(!class.allows_enemy_attack());
        assert!(!class.rolls_encounter());
        assert!(!class.has_standing_threat());

        let protection = SafeZoneProtection::for_safe_zone(loc("loc_sect_gate"));
        for action in [
            HostileAction::HostileSpawn,
            HostileAction::AmbientDamage,
            HostileAction::EnemyAttack,
        ] {
            assert!(protection.blocks(action), "phải chặn {}", action.as_str());
        }
        protection.validate().unwrap();
    }

    #[test]
    fn mixed_zone_rolls_but_has_no_standing_threat() {
        let class = DangerClass::from_danger_level(2);
        assert!(class.allows_hostile_spawn());
        assert!(class.rolls_encounter());
        assert!(!class.has_standing_threat());
    }

    #[test]
    fn dangerous_zone_has_standing_threat_and_never_auto_kills() {
        let class = DangerClass::from_danger_level(7);
        assert!(class.has_standing_threat());
        assert!(!class.rolls_encounter());
        // Vào vùng nguy hiểm không tự trừ HP: chỉ có threat, không có sát thương tự phát.
        let threat = ThreatInstance {
            threat_id: "threat_boss_01".to_string(),
            location_id: loc("loc_dragon_abyss"),
            source_entity_id: EntityId::new("npc_boss").unwrap(),
            power_level: 9,
            is_active: true,
            spawned_at_revision: Revision::new(3),
        };
        threat.validate().unwrap();
        assert!(threat.is_present_at(Revision::new(3)));
        assert!(!threat.is_present_at(Revision::new(2)));
    }

    #[test]
    fn hazard_requires_observable_sign() {
        let mut hazard = HazardTrigger {
            hazard_id: "hazard_poison_mist".to_string(),
            location_id: loc("loc_toxic_swamp"),
            trigger_kind: HazardTriggerKind::Proximity,
            threshold: 3,
            observable_sign: "Khí độc bốc lên ngùn ngụt.".to_string(),
            damage: 5,
            policy_version: ZONE_POLICY_VERSION.to_string(),
        };
        hazard.validate().unwrap();

        hazard.observable_sign = "   ".to_string();
        assert!(hazard.validate().is_err());
    }

    #[test]
    fn hazard_trigger_thresholds_are_direction_aware() {
        let proximity = HazardTrigger {
            hazard_id: "hazard_trap_01".to_string(),
            location_id: loc("loc_ruins"),
            trigger_kind: HazardTriggerKind::Proximity,
            threshold: 3,
            observable_sign: "Sàn đá có vết nứt.".to_string(),
            damage: 8,
            policy_version: ZONE_POLICY_VERSION.to_string(),
        };
        assert!(proximity.is_triggered(3));
        assert!(proximity.is_triggered(1));
        assert!(!proximity.is_triggered(4));

        let timed = HazardTrigger {
            trigger_kind: HazardTriggerKind::Timed,
            ..proximity
        };
        assert!(timed.is_triggered(3));
        assert!(timed.is_triggered(9));
        assert!(!timed.is_triggered(2));
    }
}
