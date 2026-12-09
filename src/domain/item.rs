//! Định nghĩa vật phẩm, stack tồn kho, tài khoản tiền tệ và shop offer (`T21`).
//!
//! Logic thuần, 0 I/O. Mọi phép cộng/trừ đều trả lỗi thay vì âm thầm bão hòa, để
//! resolver phía trên có thể hủy toàn batch trước khi commit.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::domain::ids::{EntityId, ItemDefId, LocationId};

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ItemError {
    #[error("Vật phẩm '{0}' không tồn tại trong danh mục")]
    UnknownItem(ItemDefId),

    #[error("Số lượng phải lớn hơn 0 (nhận {0})")]
    ZeroQuantity(u32),

    #[error("Không đủ số lượng '{item}': cần {requested}, đang có {owned}")]
    InsufficientQuantity {
        item: ItemDefId,
        requested: u32,
        owned: u32,
    },

    #[error("Vượt giới hạn chồng tối đa ({max}) của '{item}'")]
    StackLimitExceeded { item: ItemDefId, max: u32 },

    #[error("Số dư âm không hợp lệ cho '{currency}' ({balance})")]
    NegativeBalance { currency: String, balance: i64 },

    #[error("Không đủ tiền '{currency}': cần {required}, đang có {available}")]
    InsufficientFunds {
        currency: String,
        required: i64,
        available: i64,
    },

    #[error("Offer '{0}' không tồn tại")]
    UnknownOffer(String),

    #[error("Offer '{0}' hết hàng")]
    OfferOutOfStock(String),

    #[error("Giá của offer '{offer}' không hợp lệ ({price})")]
    InvalidPrice { offer: String, price: i64 },

    #[error("Cộng dồn '{context}' bị tràn số")]
    ArithmeticOverflow { context: &'static str },
}

/// Nhóm vật phẩm để lọc UI và giới hạn logic (thuốc, vũ khí, pháp bảo, ...).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemCategory {
    Consumable,
    Weapon,
    Armor,
    Artifact,
    Material,
    Quest,
}

/// Mã tiền tệ mặc định của thế giới mẫu.
pub const DEFAULT_CURRENCY: &str = "linh_thach";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemDefinition {
    pub id: ItemDefId,
    pub name: String,
    pub description: String,
    pub category: ItemCategory,
    pub max_stack: u32,
    /// Hồi sinh lực khi dùng (0 = không có tác dụng).
    pub heal_hp: u64,
    /// Hồi linh khí khi dùng.
    pub heal_qi: u64,
    /// Linh khí tiêu hao để dùng.
    pub qi_cost: u64,
    /// Giá cơ bản để mua/bán.
    pub base_price: i64,
}

impl ItemDefinition {
    pub fn validate(&self) -> Result<(), ItemError> {
        if self.max_stack == 0 {
            // Stack 0 nghĩa là không thể cất giữ — luôn sai cấu hình.
            return Err(ItemError::StackLimitExceeded {
                item: self.id.clone(),
                max: 0,
            });
        }
        if self.base_price < 0 {
            return Err(ItemError::InvalidPrice {
                offer: self.id.as_str().to_string(),
                price: self.base_price,
            });
        }
        Ok(())
    }

    pub fn is_consumable(&self) -> bool {
        self.category == ItemCategory::Consumable
            && (self.heal_hp > 0 || self.heal_qi > 0 || self.qi_cost > 0)
    }
}

/// Danh mục vật phẩm tĩnh của một thế giới.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemCatalog {
    pub definitions: BTreeMap<ItemDefId, ItemDefinition>,
}

impl ItemCatalog {
    pub fn get(&self, id: &ItemDefId) -> Result<&ItemDefinition, ItemError> {
        self.definitions
            .get(id)
            .ok_or_else(|| ItemError::UnknownItem(id.clone()))
    }

    /// Danh mục mẫu cho thế giới tu tiên cơ bản (dùng cho seed T10 mở rộng ở T21).
    pub fn tu_tien_default() -> Self {
        let mut definitions = BTreeMap::new();
        for (id, name, desc, category, max_stack, heal_hp, heal_qi, qi_cost, price) in [
            (
                "item_hoi_linh_dan",
                "Hồi Linh Đan",
                "Đan dược hồi phục mười điểm sinh lực.",
                ItemCategory::Consumable,
                20,
                10,
                0,
                0,
                20,
            ),
            (
                "item_tu_khi_dan",
                "Tụ Khí Đan",
                "Đan dược hồi phục mười lăm điểm linh khí.",
                ItemCategory::Consumable,
                20,
                0,
                15,
                0,
                25,
            ),
            (
                "item_thanh_phong_kiem",
                "Thanh Phong Kiếm",
                "Phàm kiếm luyện từ thép lạnh, cộng dương lực tấn công.",
                ItemCategory::Weapon,
                1,
                0,
                0,
                0,
                120,
            ),
            (
                "item_huyen_thiet_kiem",
                "Huyền Thiết Kiếm",
                "Bảo kiếm rèn từ huyền thiết, sắc bén phi phàm.",
                ItemCategory::Weapon,
                1,
                0,
                0,
                0,
                480,
            ),
            (
                "item_linh_thao",
                "Linh Thảo",
                "Dược thảo sơ cấp hái trong rừng.",
                ItemCategory::Material,
                99,
                0,
                0,
                0,
                5,
            ),
        ] {
            let def_id = ItemDefId::new(id).expect("static item id is valid");
            definitions.insert(
                def_id.clone(),
                ItemDefinition {
                    id: def_id,
                    name: name.to_string(),
                    description: desc.to_string(),
                    category,
                    max_stack,
                    heal_hp,
                    heal_qi,
                    qi_cost,
                    base_price: price,
                },
            );
        }
        Self { definitions }
    }
}

/// Tồn kho của một chủ thể (người chơi hoặc NPC).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Inventory {
    pub owner: Option<EntityId>,
    pub stacks: BTreeMap<ItemDefId, u32>,
}

impl Inventory {
    pub fn quantity(&self, item: &ItemDefId) -> u32 {
        self.stacks.get(item).copied().unwrap_or(0)
    }

    pub fn grant(
        &mut self,
        catalog: &ItemCatalog,
        item: &ItemDefId,
        qty: u32,
    ) -> Result<u32, ItemError> {
        if qty == 0 {
            return Err(ItemError::ZeroQuantity(qty));
        }
        let def = catalog.get(item)?;
        let new_qty =
            self.quantity(item)
                .checked_add(qty)
                .ok_or(ItemError::ArithmeticOverflow {
                    context: "inventory_stack",
                })?;
        if new_qty > def.max_stack {
            return Err(ItemError::StackLimitExceeded {
                item: item.clone(),
                max: def.max_stack,
            });
        }
        self.stacks.insert(item.clone(), new_qty);
        Ok(qty)
    }

    pub fn consume(&mut self, item: &ItemDefId, qty: u32) -> Result<(), ItemError> {
        if qty == 0 {
            return Err(ItemError::ZeroQuantity(qty));
        }
        let owned = self.quantity(item);
        if owned < qty {
            return Err(ItemError::InsufficientQuantity {
                item: item.clone(),
                requested: qty,
                owned,
            });
        }
        let remaining = owned - qty;
        if remaining == 0 {
            self.stacks.remove(item);
        } else {
            self.stacks.insert(item.clone(), remaining);
        }
        Ok(())
    }
}

/// Sổ tiền tệ của một chủ thể.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CurrencyAccount {
    pub owner: Option<EntityId>,
    pub balances: BTreeMap<String, i64>,
}

impl CurrencyAccount {
    pub fn balance(&self, currency: &str) -> i64 {
        self.balances.get(currency).copied().unwrap_or(0)
    }

    pub fn debit(&mut self, currency: &str, amount: i64) -> Result<(), ItemError> {
        if amount < 0 {
            return Err(ItemError::NegativeBalance {
                currency: currency.to_string(),
                balance: amount,
            });
        }
        let available = self.balance(currency);
        if available < amount {
            return Err(ItemError::InsufficientFunds {
                currency: currency.to_string(),
                required: amount,
                available,
            });
        }
        self.balances
            .insert(currency.to_string(), available - amount);
        Ok(())
    }

    pub fn credit(&mut self, currency: &str, amount: i64) -> Result<(), ItemError> {
        if amount < 0 {
            return Err(ItemError::NegativeBalance {
                currency: currency.to_string(),
                balance: amount,
            });
        }
        let next =
            self.balance(currency)
                .checked_add(amount)
                .ok_or(ItemError::ArithmeticOverflow {
                    context: "currency_balance",
                })?;
        self.balances.insert(currency.to_string(), next);
        Ok(())
    }
}

/// Offer bán/mua tại một địa điểm.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShopOffer {
    pub offer_id: String,
    pub location_id: LocationId,
    pub seller_id: EntityId,
    pub item_def_id: ItemDefId,
    pub unit_price: i64,
    pub stock: u32,
    /// `true` = cửa hàng bán cho người chơi; `false` = cửa hàng thu mua.
    pub is_sell_to_player: bool,
}

impl ShopOffer {
    pub fn validate(&self) -> Result<(), ItemError> {
        if self.unit_price < 0 {
            return Err(ItemError::InvalidPrice {
                offer: self.offer_id.clone(),
                price: self.unit_price,
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog() -> ItemCatalog {
        ItemCatalog::tu_tien_default()
    }

    fn item(id: &str) -> ItemDefId {
        ItemDefId::new(id).expect("valid item id")
    }

    #[test]
    fn grant_reports_overflow_instead_of_silently_capping() {
        let mut inv = Inventory::default();
        let id = item("item_linh_thao");
        inv.stacks.insert(id.clone(), u32::MAX);
        let err = inv.grant(&catalog(), &id, 1).unwrap_err();
        assert_eq!(
            err,
            ItemError::ArithmeticOverflow {
                context: "inventory_stack"
            }
        );
    }

    #[test]
    fn grant_rejects_quantity_above_max_stack() {
        let mut inv = Inventory::default();
        let id = item("item_thanh_phong_kiem");
        let err = inv.grant(&catalog(), &id, 2).unwrap_err();
        assert_eq!(err, ItemError::StackLimitExceeded { item: id, max: 1 });
    }

    #[test]
    fn credit_reports_overflow_instead_of_silently_capping() {
        let mut account = CurrencyAccount::default();
        account
            .balances
            .insert(DEFAULT_CURRENCY.to_string(), i64::MAX);
        let err = account.credit(DEFAULT_CURRENCY, 1).unwrap_err();
        assert_eq!(
            err,
            ItemError::ArithmeticOverflow {
                context: "currency_balance"
            }
        );
    }

    #[test]
    fn credit_and_debit_round_trip() {
        let mut account = CurrencyAccount::default();
        account.credit(DEFAULT_CURRENCY, 100).unwrap();
        account.debit(DEFAULT_CURRENCY, 30).unwrap();
        assert_eq!(account.balance(DEFAULT_CURRENCY), 70);
        assert!(account.debit(DEFAULT_CURRENCY, 71).is_err());
    }

    #[test]
    fn shop_offer_validate_reports_invalid_price_variant() {
        let offer = ShopOffer {
            offer_id: "offer_x".to_string(),
            location_id: LocationId::new("loc_x").expect("valid location id"),
            seller_id: EntityId::new("entity_x").expect("valid entity id"),
            item_def_id: item("item_hoi_linh_dan"),
            unit_price: -5,
            stock: 1,
            is_sell_to_player: true,
        };
        assert_eq!(
            offer.validate().unwrap_err(),
            ItemError::InvalidPrice {
                offer: "offer_x".to_string(),
                price: -5
            }
        );
    }

    #[test]
    fn item_definition_validate_rejects_negative_base_price() {
        let mut def = catalog()
            .get(&item("item_hoi_linh_dan"))
            .expect("seeded item")
            .clone();
        def.base_price = -1;
        assert!(matches!(
            def.validate().unwrap_err(),
            ItemError::InvalidPrice { .. }
        ));
    }
}
