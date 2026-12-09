//! Luật dùng vật phẩm, mua và bán theo `ShopOffer` (`T21`).
//!
//! Mỗi resolver là **thuần**: nhận `WorldSnapshot` + đối tượng mục tiêu, trả về
//! `(CanonicalReceipt, CanonicalPatch)` hoặc `DomainError`. Resolver không tự ghi DB;
//! transaction commit mới áp patch. Batch mua/bán dùng `clone()` trên bản tạm để bảo
//! đảm "rollback toàn batch khi lỗi kỹ thuật" — nếu một dòng lỗi, không dòng nào lọt.

use crate::domain::action::{ActionResult, ActionStatus};
use crate::domain::character::{ActualLifeState, CharacterStats, StatKind};
use crate::domain::errors::DomainError;
use crate::domain::ids::{EntityId, ItemDefId, PlanNodeId, RequestId, Revision};
use crate::domain::item::{
    CurrencyAccount, DEFAULT_CURRENCY, Inventory, ItemCatalog, ItemError, ShopOffer,
};
use crate::domain::outcome::{
    CanonicalPatch, CanonicalReceipt, EffectAtom, EffectCause, ResolvedEffect,
};
use crate::domain::world::WorldSnapshot;

/// Luật chung của mọi resolver vật phẩm: actor phải sống.
fn ensure_alive(world: &WorldSnapshot, actor: &EntityId) -> Result<(), DomainError> {
    let character = world
        .get_character(actor)
        .ok_or_else(|| DomainError::ActionBlocked {
            reason: format!("Nhân vật '{actor}' không tồn tại trong thế giới"),
        })?;
    if character.actual_life_state != ActualLifeState::Alive {
        return Err(DomainError::ActionBlocked {
            reason: format!(
                "Nhân vật đang ở trạng thái {:?}, không thể thực hiện hành động này",
                character.actual_life_state
            ),
        });
    }
    Ok(())
}

fn item_error(e: ItemError) -> DomainError {
    DomainError::ActionBlocked {
        reason: e.to_string(),
    }
}

/// Chạy một chuỗi hiệu lực trên bản tạm: nếu bất kỳ bước nào lỗi, bản gốc giữ nguyên.
/// Trả về danh sách `ResolvedEffect` đã gắn `ordinal` tăng dần.
struct EffectBuilder {
    cause: EffectCause,
    effects: Vec<ResolvedEffect>,
}

impl EffectBuilder {
    fn new(node: PlanNodeId) -> Self {
        Self {
            cause: EffectCause::PlanNode(node),
            effects: Vec::new(),
        }
    }

    fn push(&mut self, atom: EffectAtom) {
        let ordinal = self.effects.len() as u32;
        self.effects.push(ResolvedEffect {
            cause: self.cause.clone(),
            ordinal,
            atom,
        });
    }

    fn finish(self) -> Vec<ResolvedEffect> {
        self.effects
    }
}

/// Kết quả trạng thái sau resolve (để transaction so sánh / ghi).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InventoryOutcome {
    pub inventory: Inventory,
    pub wallet: CurrencyAccount,
    pub stats: CharacterStats,
    pub effects: Vec<ResolvedEffect>,
    pub summary: String,
}

/// Ngữ cảnh chung cho mọi resolver vật phẩm: người chơi, node kế hoạch, yêu cầu, revision gốc.
pub struct ResolveContext<'a> {
    pub actor: &'a EntityId,
    pub node_id: PlanNodeId,
    pub request_id: &'a RequestId,
    pub base_revision: Revision,
}

fn build_receipt(
    request_id: &RequestId,
    base_revision: Revision,
    elapsed_game_ms: u64,
    summary: String,
    effects: Vec<ResolvedEffect>,
) -> Result<CanonicalReceipt, DomainError> {
    Ok(CanonicalReceipt {
        request_id: request_id.clone(),
        base_revision,
        new_revision: base_revision.checked_next()?,
        elapsed_game_ms,
        action_result: ActionResult {
            status: ActionStatus::Success,
            summary,
        },
        effects,
        locked_plan_hash: None,
        rules_version: "rules_m3_v1".to_string(),
    })
}

fn patch_of(elapsed_game_ms: u64, effects: Vec<ResolvedEffect>) -> CanonicalPatch {
    CanonicalPatch {
        effects,
        elapsed_game_ms,
        system_blocks: Vec::new(),
    }
}

/// Dùng vật phẩm: kiểm tồn kho, tiêu hao linh khí (nếu có), áp hồi phục có clamp.
/// Thứ tự hiệu lực luôn là `ConsumeItem` → `StatDelta` để verifier và UI đọc đúng.
pub fn resolve_use_item(
    world: &WorldSnapshot,
    catalog: &ItemCatalog,
    ctx: &ResolveContext<'_>,
    item: &ItemDefId,
) -> Result<(CanonicalReceipt, CanonicalPatch, InventoryOutcome), DomainError> {
    let actor = ctx.actor;
    let node_id = ctx.node_id.clone();
    let request_id = ctx.request_id;
    let base_revision = ctx.base_revision;
    ensure_alive(world, actor)?;
    let definition = catalog.get(item).map_err(item_error)?;
    if !definition.is_consumable() {
        return Err(DomainError::ActionBlocked {
            reason: format!("'{}' không phải vật phẩm có thể sử dụng", definition.name),
        });
    }

    // Bản tạm — không đụng snapshot gốc.
    let mut inventory = Inventory {
        owner: Some(actor.clone()),
        stacks: world.inventory.clone(),
    };
    let wallet = CurrencyAccount {
        owner: Some(actor.clone()),
        balances: world.wallet.clone(),
    };
    let player = world
        .get_character(actor)
        .ok_or_else(|| DomainError::ActionBlocked {
            reason: format!("Nhân vật '{actor}' không tồn tại trong thế giới"),
        })?;
    let mut stats = player.stats.clone();

    inventory.consume(item, 1).map_err(item_error)?;

    let mut builder = EffectBuilder::new(node_id);
    builder.push(EffectAtom::ConsumeItem {
        owner: actor.clone(),
        item_def: item.clone(),
        qty: 1,
    });

    // Linh khí tiêu hao: chặn trước khi áp, không cho âm (GL08).
    if definition.qi_cost > 0 {
        let cost = i64::try_from(definition.qi_cost).map_err(|_| DomainError::ActionBlocked {
            reason: format!(
                "Chi phí linh khí của '{}' vượt giới hạn biểu diễn",
                definition.name
            ),
        })?;
        let delta = stats
            .apply_bounded_delta(actor.clone(), StatKind::Qi, -cost)
            .map_err(|e| DomainError::ActionBlocked {
                reason: format!("Không đủ linh khí để dùng vật phẩm: {e}"),
            })?;
        if delta.applied_delta != -cost {
            return Err(DomainError::ActionBlocked {
                reason: format!(
                    "Không đủ linh khí để dùng '{}': cần {} nhưng chỉ còn {}",
                    definition.name,
                    definition.qi_cost,
                    stats.qi as i64 - delta.applied_delta
                ),
            });
        }
        builder.push(EffectAtom::StatDelta(delta));
    }

    for (kind, amount) in [
        (StatKind::Hp, definition.heal_hp),
        (StatKind::Qi, definition.heal_qi),
    ] {
        if amount > 0 {
            let gain = i64::try_from(amount).map_err(|_| DomainError::ActionBlocked {
                reason: format!(
                    "Lượng hồi phục của '{}' vượt giới hạn biểu diễn",
                    definition.name
                ),
            })?;
            let delta = stats
                .apply_bounded_delta(actor.clone(), kind, gain)
                .map_err(|e| DomainError::ActionBlocked {
                    reason: e.to_string(),
                })?;
            builder.push(EffectAtom::StatDelta(delta));
        }
    }

    let effects = builder.finish();
    let summary = format!("Sử dụng {}", definition.name);
    let receipt = build_receipt(
        request_id,
        base_revision,
        0,
        summary.clone(),
        effects.clone(),
    )?;
    let patch = patch_of(0, effects.clone());
    Ok((
        receipt,
        patch,
        InventoryOutcome {
            inventory,
            wallet,
            stats,
            effects,
            summary,
        },
    ))
}

/// Mua một dòng offer với số lượng `qty`. Áp trên bản tạm rồi mới trả kết quả, nên
/// lỗi ở bất kỳ bước nào không để lại thay đổi rác.
pub fn resolve_buy(
    world: &WorldSnapshot,
    catalog: &ItemCatalog,
    offers: &[ShopOffer],
    ctx: &ResolveContext<'_>,
    offer_id: &str,
    qty: u32,
    currency: &str,
) -> Result<(CanonicalReceipt, CanonicalPatch, InventoryOutcome), DomainError> {
    let actor = ctx.actor;
    let node_id = ctx.node_id.clone();
    let request_id = ctx.request_id;
    let base_revision = ctx.base_revision;
    let node_id = node_id.clone();
    ensure_alive(world, actor)?;
    if qty == 0 {
        return Err(DomainError::ActionBlocked {
            reason: "Số lượng mua phải lớn hơn 0".to_string(),
        });
    }
    let offer = offers
        .iter()
        .find(|o| o.offer_id == offer_id)
        .ok_or_else(|| DomainError::ActionBlocked {
            reason: format!("Offer '{offer_id}' không tồn tại tại địa điểm này"),
        })?;
    if !offer.is_sell_to_player {
        return Err(DomainError::ActionBlocked {
            reason: "Offer này là thu mua, không phải bán ra".to_string(),
        });
    }
    // Chốt chặn tầng resolver: model có thể bịa `offer_id` của cửa hàng ở địa điểm khác.
    let actor_location = world
        .get_character(actor)
        .map(|c| c.location_id.clone())
        .ok_or_else(|| DomainError::ActionBlocked {
            reason: format!("Nhân vật '{actor}' không tồn tại trong thế giới"),
        })?;
    if offer.location_id != actor_location {
        return Err(DomainError::ActionBlocked {
            reason: format!(
                "Cửa hàng của offer '{offer_id}' không ở địa điểm hiện tại của nhân vật"
            ),
        });
    }
    let definition = catalog.get(&offer.item_def_id).map_err(item_error)?;
    if offer.stock < qty {
        return Err(DomainError::ActionBlocked {
            reason: format!(
                "Cửa hàng không đủ hàng: còn {} '{}', cần {qty}",
                offer.stock, definition.name
            ),
        });
    }

    let mut inventory = Inventory {
        owner: Some(actor.clone()),
        stacks: world.inventory.clone(),
    };
    let mut wallet = CurrencyAccount {
        owner: Some(actor.clone()),
        balances: world.wallet.clone(),
    };
    let player = world
        .get_character(actor)
        .ok_or_else(|| DomainError::ActionBlocked {
            reason: format!("Nhân vật '{actor}' không tồn tại trong thế giới"),
        })?;
    let stats = player.stats.clone();

    let total_cost = offer
        .unit_price
        .checked_mul(i64::from(qty))
        .ok_or_else(|| DomainError::ActionBlocked {
            reason: "Giá trị giao dịch vượt giới hạn".to_string(),
        })?;
    wallet.debit(currency, total_cost).map_err(item_error)?;
    inventory
        .grant(catalog, &offer.item_def_id, qty)
        .map_err(item_error)?;

    let mut builder = EffectBuilder::new(node_id);
    builder.push(EffectAtom::TransferCurrency {
        from: actor.clone(),
        to: offer.seller_id.clone(),
        currency: currency.to_string(),
        amount: total_cost,
    });
    builder.push(EffectAtom::GrantItem {
        owner: actor.clone(),
        item_def: offer.item_def_id.clone(),
        qty,
    });
    // Tồn kho cửa hàng là hữu hạn (plan 05): trừ đúng số lượng đã mua.
    builder.push(EffectAtom::ShopStockDelta {
        offer_id: offer.offer_id.clone(),
        delta: -i64::from(qty),
    });

    let effects = builder.finish();
    let summary = format!("Mua {qty} {} với {total_cost} {currency}", definition.name);
    let receipt = build_receipt(
        request_id,
        base_revision,
        0,
        summary.clone(),
        effects.clone(),
    )?;
    let patch = patch_of(0, effects.clone());
    Ok((
        receipt,
        patch,
        InventoryOutcome {
            inventory,
            wallet,
            stats,
            effects,
            summary,
        },
    ))
}

/// Bán vật phẩm cho cửa hàng theo giá offer mua vào (`is_sell_to_player == false`).
pub fn resolve_sell(
    world: &WorldSnapshot,
    catalog: &ItemCatalog,
    offers: &[ShopOffer],
    ctx: &ResolveContext<'_>,
    item: &ItemDefId,
    qty: u32,
    currency: &str,
) -> Result<(CanonicalReceipt, CanonicalPatch, InventoryOutcome), DomainError> {
    let actor = ctx.actor;
    let node_id = ctx.node_id.clone();
    let request_id = ctx.request_id;
    let base_revision = ctx.base_revision;
    let node_id = node_id.clone();
    ensure_alive(world, actor)?;
    if qty == 0 {
        return Err(DomainError::ActionBlocked {
            reason: "Số lượng bán phải lớn hơn 0".to_string(),
        });
    }
    let offer = offers
        .iter()
        .find(|o| &o.item_def_id == item && !o.is_sell_to_player)
        .ok_or_else(|| DomainError::ActionBlocked {
            reason: format!("Cửa hàng tại đây không thu mua '{}'", item),
        })?;
    // Chốt chặn tầng resolver: chỉ thu mua được ở đúng địa điểm của cửa hàng.
    let actor_location = world
        .get_character(actor)
        .map(|c| c.location_id.clone())
        .ok_or_else(|| DomainError::ActionBlocked {
            reason: format!("Nhân vật '{actor}' không tồn tại trong thế giới"),
        })?;
    if offer.location_id != actor_location {
        return Err(DomainError::ActionBlocked {
            reason: format!(
                "Cửa hàng thu mua '{}' không ở địa điểm hiện tại của nhân vật",
                item
            ),
        });
    }
    let definition = catalog.get(item).map_err(item_error)?;

    let mut inventory = Inventory {
        owner: Some(actor.clone()),
        stacks: world.inventory.clone(),
    };
    let mut wallet = CurrencyAccount {
        owner: Some(actor.clone()),
        balances: world.wallet.clone(),
    };
    let player = world
        .get_character(actor)
        .ok_or_else(|| DomainError::ActionBlocked {
            reason: format!("Nhân vật '{actor}' không tồn tại trong thế giới"),
        })?;
    let stats = player.stats.clone();

    inventory.consume(item, qty).map_err(item_error)?;
    let total = offer
        .unit_price
        .checked_mul(i64::from(qty))
        .ok_or_else(|| DomainError::ActionBlocked {
            reason: "Giá trị giao dịch vượt giới hạn".to_string(),
        })?;
    wallet.credit(currency, total).map_err(item_error)?;

    let mut builder = EffectBuilder::new(node_id);
    builder.push(EffectAtom::ConsumeItem {
        owner: actor.clone(),
        item_def: item.clone(),
        qty,
    });
    builder.push(EffectAtom::TransferCurrency {
        from: offer.seller_id.clone(),
        to: actor.clone(),
        currency: currency.to_string(),
        amount: total,
    });
    // Hàng người chơi bán lại nhập kho cửa hàng.
    builder.push(EffectAtom::ShopStockDelta {
        offer_id: offer.offer_id.clone(),
        delta: i64::from(qty),
    });

    let effects = builder.finish();
    let summary = format!("Bán {qty} {} được {total} {currency}", definition.name);
    let receipt = build_receipt(
        request_id,
        base_revision,
        0,
        summary.clone(),
        effects.clone(),
    )?;
    let patch = patch_of(0, effects.clone());
    Ok((
        receipt,
        patch,
        InventoryOutcome {
            inventory,
            wallet,
            stats,
            effects,
            summary,
        },
    ))
}

/// Kết hợp `resolve_buy` + `resolve_use_item` theo đúng thứ tự "mua rồi dùng" trên cùng
/// bản tạm. Nếu `use_item` lỗi (ví dụ học sai giá trị), toàn bộ batch bị hủy.
pub fn resolve_buy_then_use(
    world: &WorldSnapshot,
    catalog: &ItemCatalog,
    offers: &[ShopOffer],
    ctx: &ResolveContext<'_>,
    offer_id: &str,
    qty: u32,
    currency: &str,
) -> Result<(CanonicalReceipt, CanonicalPatch, InventoryOutcome), DomainError> {
    let actor = ctx.actor;
    let request_id = ctx.request_id;
    let base_revision = ctx.base_revision;
    let (_, _, bought) = resolve_buy(world, catalog, offers, ctx, offer_id, qty, currency)?;
    // Snapshot tạm phản ánh trạng thái sau khi mua để bước dùng đọc đúng tồn kho.
    let mut after_buy = world.clone();
    after_buy.inventory = bought.inventory.stacks.clone();
    after_buy.wallet = bought.wallet.balances.clone();
    if let Some(character) = after_buy.characters.get_mut(actor) {
        character.stats = bought.stats.clone();
    }
    let offer = offers
        .iter()
        .find(|o| o.offer_id == offer_id)
        .ok_or_else(|| DomainError::ActionBlocked {
            reason: format!("Offer '{offer_id}' không tồn tại tại địa điểm này"),
        })?;
    let (use_receipt, use_patch, used) =
        resolve_use_item(&after_buy, catalog, ctx, &offer.item_def_id)?;
    // Ghép hiệu lực: mua trước (ordinal 0..), dùng sau (ordinal tiếp nối).
    let mut effects = bought.effects.clone();
    let base_ordinal = effects.len() as u32;
    for effect in &use_patch.effects {
        effects.push(ResolvedEffect {
            ordinal: base_ordinal + effect.ordinal,
            cause: effect.cause.clone(),
            atom: effect.atom.clone(),
        });
    }
    let summary = format!("{}; {}", bought.summary, used.summary);
    let receipt = build_receipt(
        request_id,
        base_revision,
        use_receipt.elapsed_game_ms,
        summary.clone(),
        effects.clone(),
    )?;
    let patch = patch_of(use_patch.elapsed_game_ms, effects.clone());
    Ok((
        receipt,
        patch,
        InventoryOutcome {
            inventory: used.inventory,
            wallet: used.wallet,
            stats: used.stats,
            effects,
            summary,
        },
    ))
}

/// Dựng `ResolvedStatDelta` được dùng ở verifier: hằng số tiền tệ mặc định.
pub fn default_currency() -> &'static str {
    DEFAULT_CURRENCY
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::character::{Character, CharacterRole, CultivationStage};
    use crate::domain::ids::{LocationId, SaveId};
    use crate::domain::world::{Location, LocationEdge};
    use std::collections::BTreeMap;

    fn world_with_player(hp: u64, qi: u64, inventory: &[(&str, u32)], money: i64) -> WorldSnapshot {
        let player = EntityId::new("player_1").unwrap();
        let loc = LocationId::new("loc_shop").unwrap();
        let mut characters = BTreeMap::new();
        characters.insert(
            player.clone(),
            Character {
                id: player.clone(),
                name: "Lâm Phong".to_string(),
                role: CharacterRole::Player,
                age_at_creation: Some(18),
                birth_game_time_ms: Some(0),
                actual_life_state: ActualLifeState::Alive,
                location_id: loc.clone(),
                level: 1,
                cultivation: CultivationStage {
                    realm_id: "qi_refinement".to_string(),
                    realm_name: "Luyện Khí".to_string(),
                    stage: 1,
                },
                stats: CharacterStats {
                    hp,
                    max_hp: 100,
                    qi,
                    max_qi: 50,
                    stamina: 100,
                    max_stamina: 100,
                    attack: 10,
                    defense: 5,
                    accuracy: 90,
                    evasion: 10,
                    cultivation_progress: 0,
                    strength: 0,
                    agility: 0,
                    vitality: 0,
                    energy: 0,
                    unspent_points: 0,
                },
                status_effects: BTreeMap::new(),
                is_heaven_enemy: false,
            },
        );
        let mut locations = BTreeMap::new();
        locations.insert(
            loc.clone(),
            Location {
                id: loc.clone(),
                name: "Tiệm Thuốc".to_string(),
                description: "Quầy thuốc.".to_string(),
                danger_level: 0,
            },
        );
        let mut inventory_map = BTreeMap::new();
        for (id, qty) in inventory {
            inventory_map.insert(ItemDefId::new(*id).unwrap(), *qty);
        }
        let mut wallet = BTreeMap::new();
        wallet.insert(DEFAULT_CURRENCY.to_string(), money);
        let relationships = Vec::new();
        let quests = Vec::new();
        WorldSnapshot {
            save_id: SaveId::new("save_test").unwrap(),
            revision: Revision::new(3),
            requested_revision: Revision::new(3),
            turn_counter: 3,
            game_time_ms: 5000,
            world_seed: 0,
            player_character_id: player,
            characters,
            locations,
            edges: Vec::<LocationEdge>::new(),
            documents: BTreeMap::new(),
            inventory: inventory_map,
            wallet,
            relationships,
            quests,
        }
    }

    fn offers() -> Vec<ShopOffer> {
        vec![
            ShopOffer {
                offer_id: "offer_pill".to_string(),
                location_id: LocationId::new("loc_shop").unwrap(),
                seller_id: EntityId::new("npc_shop").unwrap(),
                item_def_id: ItemDefId::new("item_hoi_linh_dan").unwrap(),
                unit_price: 20,
                stock: 10,
                is_sell_to_player: true,
            },
            ShopOffer {
                offer_id: "offer_buy_herb".to_string(),
                location_id: LocationId::new("loc_shop").unwrap(),
                seller_id: EntityId::new("npc_shop").unwrap(),
                item_def_id: ItemDefId::new("item_linh_thao").unwrap(),
                unit_price: 3,
                stock: 999,
                is_sell_to_player: false,
            },
        ]
    }

    fn req() -> RequestId {
        RequestId::new("req_item").unwrap()
    }

    fn ctx<'a>(world: &'a WorldSnapshot, r: &'a RequestId) -> ResolveContext<'a> {
        ResolveContext {
            actor: &world.player_character_id,
            node_id: node(),
            request_id: r,
            base_revision: world.revision,
        }
    }

    fn node() -> PlanNodeId {
        PlanNodeId::new("n1").unwrap()
    }

    #[test]
    fn use_item_clamps_heal_and_records_applied_delta() {
        let world = world_with_player(90, 10, &[("item_hoi_linh_dan", 2)], 0);
        let catalog = ItemCatalog::tu_tien_default();
        let (receipt, _patch, outcome) = resolve_use_item(
            &world,
            &catalog,
            &ctx(&world, &req()),
            &ItemDefId::new("item_hoi_linh_dan").unwrap(),
        )
        .unwrap();
        assert_eq!(outcome.stats.hp, 100);
        assert_eq!(
            outcome
                .inventory
                .quantity(&ItemDefId::new("item_hoi_linh_dan").unwrap()),
            1
        );
        let delta = receipt
            .effects
            .iter()
            .find_map(|e| match &e.atom {
                EffectAtom::StatDelta(d) => Some(d.clone()),
                _ => None,
            })
            .expect("stat delta present");
        assert_eq!(delta.requested_delta, 10);
        assert_eq!(delta.applied_delta, 10);
        assert!(delta.clamp_reason.is_none());
        assert_eq!(
            receipt.effects[0].atom,
            EffectAtom::ConsumeItem {
                owner: world.player_character_id.clone(),
                item_def: ItemDefId::new("item_hoi_linh_dan").unwrap(),
                qty: 1,
            }
        );
    }

    #[test]
    fn use_item_fails_when_not_owned_and_leaves_state_untouched() {
        let world = world_with_player(50, 10, &[], 0);
        let catalog = ItemCatalog::tu_tien_default();
        let err = resolve_use_item(
            &world,
            &catalog,
            &ctx(&world, &req()),
            &ItemDefId::new("item_hoi_linh_dan").unwrap(),
        )
        .unwrap_err();
        assert!(matches!(err, DomainError::ActionBlocked { .. }));
        // Snapshot gốc không đổi.
        assert_eq!(world.inventory.len(), 0);
        assert_eq!(world.characters[&world.player_character_id].stats.hp, 50);
    }

    #[test]
    fn buy_rejects_insufficient_funds_without_partial_effect() {
        let world = world_with_player(50, 10, &[], 30);
        let catalog = ItemCatalog::tu_tien_default();
        let err = resolve_buy(
            &world,
            &catalog,
            &offers(),
            &ctx(&world, &req()),
            "offer_pill",
            2,
            DEFAULT_CURRENCY,
        )
        .unwrap_err();
        assert!(matches!(err, DomainError::ActionBlocked { .. }));
        assert!(world.inventory.is_empty());
        assert_eq!(world.wallet[DEFAULT_CURRENCY], 30);
    }

    #[test]
    fn buy_then_use_applies_in_order_and_keeps_money_consistent() {
        let world = world_with_player(50, 10, &[], 100);
        let catalog = ItemCatalog::tu_tien_default();
        let (_receipt, _patch, outcome) = resolve_buy_then_use(
            &world,
            &catalog,
            &offers(),
            &ctx(&world, &req()),
            "offer_pill",
            2,
            DEFAULT_CURRENCY,
        )
        .unwrap();
        assert_eq!(outcome.wallet.balance(DEFAULT_CURRENCY), 60);
        assert_eq!(outcome.stats.hp, 60);
        assert_eq!(
            outcome
                .inventory
                .quantity(&ItemDefId::new("item_hoi_linh_dan").unwrap()),
            1
        );
        // Thứ tự hiệu lực: TransferCurrency, GrantItem, ShopStockDelta, ConsumeItem, StatDelta.
        let atoms: Vec<&EffectAtom> = outcome.effects.iter().map(|e| &e.atom).collect();
        assert!(matches!(atoms[0], EffectAtom::TransferCurrency { .. }));
        assert!(matches!(atoms[1], EffectAtom::GrantItem { .. }));
        assert!(matches!(
            atoms[2],
            EffectAtom::ShopStockDelta { delta: -2, .. }
        ));
        assert!(matches!(atoms[3], EffectAtom::ConsumeItem { .. }));
        assert!(matches!(atoms[4], EffectAtom::StatDelta(_)));
    }

    #[test]
    fn sell_credits_wallet_and_reduces_inventory() {
        let world = world_with_player(50, 10, &[("item_linh_thao", 4)], 0);
        let catalog = ItemCatalog::tu_tien_default();
        let (_r, _p, outcome) = resolve_sell(
            &world,
            &catalog,
            &offers(),
            &ctx(&world, &req()),
            &ItemDefId::new("item_linh_thao").unwrap(),
            3,
            DEFAULT_CURRENCY,
        )
        .unwrap();
        assert_eq!(outcome.wallet.balance(DEFAULT_CURRENCY), 9);
        assert_eq!(
            outcome
                .inventory
                .quantity(&ItemDefId::new("item_linh_thao").unwrap()),
            1
        );
    }

    #[test]
    fn grant_over_stack_limit_is_rejected() {
        let world = world_with_player(50, 10, &[("item_thanh_phong_kiem", 1)], 1000);
        let catalog = ItemCatalog::tu_tien_default();
        let mut inventory = Inventory {
            owner: Some(world.player_character_id.clone()),
            stacks: world.inventory.clone(),
        };
        let err = inventory
            .grant(
                &catalog,
                &ItemDefId::new("item_thanh_phong_kiem").unwrap(),
                1,
            )
            .unwrap_err();
        assert!(matches!(err, ItemError::StackLimitExceeded { .. }));
        assert_eq!(
            inventory.quantity(&ItemDefId::new("item_thanh_phong_kiem").unwrap()),
            1
        );
    }

    #[test]
    fn spend_qi_item_blocks_when_qi_insufficient() {
        let mut catalog = ItemCatalog::tu_tien_default();
        let heavy = ItemDefId::new("item_linh_thao").unwrap();
        catalog.definitions.get_mut(&heavy).unwrap().qi_cost = 40;
        catalog.definitions.get_mut(&heavy).unwrap().heal_hp = 5;
        let world = world_with_player(10, 5, &[("item_linh_thao", 1)], 0);
        let err = resolve_use_item(&world, &catalog, &ctx(&world, &req()), &heavy).unwrap_err();
        assert!(matches!(err, DomainError::ActionBlocked { .. }));
    }
}
