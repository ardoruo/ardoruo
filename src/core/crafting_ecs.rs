//! 共用製作引擎（`T-03-03`）與 Bevy ECS 世界狀態橋接層
//!
//! 將 `CraftActorContext` 連接至：
//! - `SkillSet`：讀取製作者技能值
//! - `CombatStats`（`T-03-13`）：讀取並扣除法力值
//! - `SpellbookComponent`（`T-03-15`）：檢核製作者是否已習得指定法術
//! - `Item` / `ItemLocation` / `Tag` / `Container`：檢核工具、扣減材料並產出成品至背包

use bevy_ecs::prelude::{Entity, World};

use crate::core::asset_manager::SharedAssetManager;
use crate::core::crafting::{CraftActorContext, CraftError, CraftedItemOutput};
use crate::core::ecs::components::{Item, Tag, Transform};
use crate::core::ecs::systems::combat::CombatStats;
use crate::core::ecs::systems::harvest;
use crate::core::ecs::systems::inventory::Container;
use crate::core::ecs::systems::skill::{SkillSet, skill_id_from_name};
use crate::core::ecs::systems::spell_engine::MAGERY_SCROLL_BASE_ITEM_ID;
use crate::core::ecs::systems::spellbook::SpellbookComponent;
use crate::core::item_network::{ItemLocation, PlayerEquipment};

/// `[待確認規格]` 物品鍵對應至 UO 圖形 ID（`item_id`）的預設解析函式型別
pub type ItemIdResolver = fn(&str) -> Option<u16>;

/// `[待確認規格]` 抄寫常用資源鍵（空白捲軸、藥材、工具）對應 UO `item_id` 預設映射表
pub fn default_crafting_item_id(item_key: &str) -> Option<u16> {
    match item_key {
        "blank_scroll" => Some(0x0EF3),
        "scribes_pen" => Some(0x0FBF),
        "mortar_pestle" => Some(0x0E9B),
        "empty_bottle" => Some(0x0F0E),
        // Magery 藥材
        "black_pearl" => Some(0x0F7A),
        "blood_moss" => Some(0x0F7B),
        "garlic" => Some(0x0F84),
        "ginseng" => Some(0x0F85),
        "mandrake_root" => Some(0x0F86),
        "nightshade" => Some(0x0F88),
        "sulfurous_ash" => Some(0x0F8C),
        "spiders_silk" => Some(0x0F8D),
        // Necromancy 藥材
        "batwing" => Some(0x0F78),
        "grave_dust" => Some(0x0F8F),
        "daemon_blood" => Some(0x0F7D),
        "nox_crystal" => Some(0x0F8E),
        "pig_iron" => Some(0x0F8A),
        // SE 龍鱗甲（tiledata.mul 用戶採信）
        "dragon_scale_gloves" => Some(0x2643),
        "dragon_scale_arms" => Some(0x2657),
        "dragon_scale_legs" => Some(0x2647),
        "dragon_scale_helm" => Some(0x2645),
        // SE 弓（Cliloc 1030149，用戶 7.0.102.3 採信）
        "yumi" => Some(0x27A5),
        // SA-01 Gargish 鍛造裝備（ServUO Scripts/Items/Equipment/）
        "blood_blade" => Some(0x08FE),
        "soul_glaive" => Some(0x090A),
        "gargish_plate_chest" => Some(0x030A),
        "gargish_plate_arms" => Some(0x0308),
        "gargish_plate_legs" => Some(0x030E),
        "gargish_plate_kilt" => Some(0x030C),
        "gargish_kite_shield" => Some(0x4201),
        "gargish_chaos_shield" => Some(0x4228),
        "gargish_order_shield" => Some(0x422A),
        // SA-02 Gargish 金屬武器（ServUO Scripts/Items/Equipment/Weapons/）
        "gargish_axe" => Some(0x48B2),
        "gargish_bardiche" => Some(0x48B4),
        "gargish_battle_axe" => Some(0x48B0),
        "gargish_bone_harvester" => Some(0x48C6),
        "gargish_dagger" => Some(0x0902),
        "gargish_daisho" => Some(0x48D0),
        "gargish_katana" => Some(0x48BA),
        "gargish_kryss" => Some(0x48BC),
        "gargish_lance" => Some(0x48CA),
        "gargish_maul" => Some(0x48C2),
        "gargish_pike" => Some(0x48C8),
        "gargish_scythe" => Some(0x48C4),
        "gargish_talwar" => Some(0x0908),
        "gargish_tekagi" => Some(0x48CE),
        "gargish_tessen" => Some(0x48CC),
        "gargish_war_fork" => Some(0x48BE),
        "gargish_war_hammer" => Some(0x48C0),
        // SA-03 Gargish 皮革／布甲（ServUO Scripts/Items/Equipment/Armor/）
        "gargish_leather_arms" => Some(0x0302),
        "gargish_leather_chest" => Some(0x0304),
        "gargish_leather_legs" => Some(0x0305),
        "gargish_leather_kilt" => Some(0x0311),
        "gargish_cloth_chest" => Some(0x0406),
        "gargish_leather_wing_armor" => Some(0x457E),
        // SA-05 Gargish 雙短斧（ServUO Scripts/Items/Equipment/Weapons/DualShortAxes.cs）
        "dual_short_axes" => Some(0x08FD),
        _ => None,
    }
}

/// 依 `CraftRecipeDef` 與 `SpellRegistry` 推導法術捲軸的預設 UO `item_id`（擴充點）。
///
/// Magery 1..=64 對應 `MAGERY_SCROLL_BASE_ITEM_ID + (spell_id - 1)`，
/// 其餘法系或未登錄捲軸暫用 `0x0EF3` 作為基底圖形並搭配 `Tag(item_type)` 識別。
pub fn default_scroll_item_id(spell_id: Option<u32>) -> u16 {
    match spell_id {
        Some(id @ 1..=64) => MAGERY_SCROLL_BASE_ITEM_ID + (id as u16 - 1),
        _ => 0x0EF3,
    }
}

/// 連接 Bevy ECS `World` 與 `CraftEngine` 的製作上下文橋接器
pub struct EcsCraftActorContext<'w> {
    world: &'w mut World,
    crafter: Entity,
    item_id_resolver: ItemIdResolver,
    /// 本次製作中 `grant_item` 實際 spawn 出的 entity（供抄寫等需要後處理成品的技能取用）
    granted: Vec<Entity>,
}

impl<'w> EcsCraftActorContext<'w> {
    /// 建立預設的 ECS 製作上下文
    pub fn new(world: &'w mut World, crafter: Entity) -> Self {
        Self {
            world,
            crafter,
            item_id_resolver: default_crafting_item_id,
            granted: Vec::new(),
        }
    }

    /// 最近一次 `grant_item` 產出的 entity（尚未產出則為 `None`）
    pub fn last_granted(&self) -> Option<Entity> {
        self.granted.last().copied()
    }

    /// 指定自訂物品鍵至 UO `item_id` 的解析器（保留擴充點）
    pub fn with_item_id_resolver(mut self, resolver: ItemIdResolver) -> Self {
        self.item_id_resolver = resolver;
        self
    }

    fn matches_key(&self, item: &Item, tag: Option<&Tag>, item_key: &str) -> bool {
        if let Some(t) = tag {
            return t.0 == item_key;
        }
        (self.item_id_resolver)(item_key)
            .map(|id| item.item_id == id)
            .unwrap_or(false)
    }

    fn is_owned_in_backpack(&self, loc: Option<&ItemLocation>) -> bool {
        match loc {
            Some(ItemLocation::Backpack { owner }) => *owner == self.crafter,
            // 若物品已收錄於玩家背包的 Container::items，即使未額外掛載 ItemLocation 亦視為背包物品
            None => true,
            _ => false,
        }
    }

    fn backpack_items(&self) -> &[Entity] {
        self.world
            .get::<PlayerEquipment>(self.crafter)
            .and_then(|eq| eq.backpack_entity)
            .and_then(|bp| self.world.get::<Container>(bp))
            .map(|c| c.items.as_slice())
            .unwrap_or(&[])
    }

    fn equipped_entities(&self) -> impl Iterator<Item = Entity> + '_ {
        self.world
            .get::<PlayerEquipment>(self.crafter)
            .into_iter()
            .flat_map(|eq| eq.layers.iter().map(|(_, ent)| *ent))
    }

    fn has_nearby_environment(&self, keywords: &[&str]) -> bool {
        const ENV_SCAN_RANGE: f32 = 6.0;
        let Some(crafter_tf) = self.world.get::<Transform>(self.crafter) else {
            return false;
        };
        let Some(tf_id) = self.world.components().component_id::<Transform>() else {
            return false;
        };
        let (cx, cy) = crafter_tf.position_2d();
        let map_id = crafter_tf.map_id;

        for archetype in self.world.archetypes().iter() {
            if !archetype.contains(tf_id) {
                continue;
            }
            for arch_entity in archetype.entities() {
                let ent = arch_entity.id();
                if ent == self.crafter {
                    continue;
                }
                let Some(tf) = self.world.get::<Transform>(ent) else {
                    continue;
                };
                if tf.map_id != map_id {
                    continue;
                }
                let (ex, ey) = tf.position_2d();
                if (ex - cx).abs().max((ey - cy).abs()) > ENV_SCAN_RANGE {
                    continue;
                }
                if let Some(tag) = self.world.get::<Tag>(ent) {
                    let tag_lower = tag.0.to_lowercase();
                    if keywords.iter().any(|kw| tag_lower.contains(kw)) {
                        return true;
                    }
                }
                if let Some(item) = self.world.get::<Item>(ent) {
                    let name_lower = item.name.to_lowercase();
                    if keywords.iter().any(|kw| name_lower.contains(kw)) {
                        return true;
                    }
                }
            }
        }
        false
    }

    fn has_nearby_water_tile(&self) -> bool {
        const WATER_TILE_SCAN_RANGE: i32 = 6;
        let Some(assets) = self.world.get_resource::<SharedAssetManager>() else {
            return false;
        };
        let Some(crafter_tf) = self.world.get::<Transform>(self.crafter) else {
            return false;
        };
        let (cx, cy) = crafter_tf.position_2d();
        if !cx.is_finite() || !cy.is_finite() {
            return false;
        }
        let fx = f64::from(cx).floor();
        let fy = f64::from(cy).floor();
        if fx < f64::from(i32::MIN)
            || fx > f64::from(i32::MAX)
            || fy < f64::from(i32::MIN)
            || fy > f64::from(i32::MAX)
        {
            return false;
        }
        let base_x = fx as i32;
        let base_y = fy as i32;
        let map_id = crafter_tf.map_id;

        for dx in -WATER_TILE_SCAN_RANGE..=WATER_TILE_SCAN_RANGE {
            let Some(tx) = base_x.checked_add(dx) else {
                continue;
            };
            for dy in -WATER_TILE_SCAN_RANGE..=WATER_TILE_SCAN_RANGE {
                let Some(ty) = base_y.checked_add(dy) else {
                    continue;
                };
                if let Some(column) = assets.query_tile(map_id, tx, ty)
                    && harvest::is_water_tile(&column)
                {
                    return true;
                }
            }
        }
        false
    }
}

impl CraftActorContext for EcsCraftActorContext<'_> {
    fn skill_value(&self, skill_name: &str) -> f32 {
        let Some(skill_id) = skill_id_from_name(skill_name) else {
            return 0.0;
        };
        self.world
            .get::<SkillSet>(self.crafter)
            .map(|skills| skills.get_skill_value(skill_id))
            .unwrap_or(0.0)
    }

    fn item_count(&self, item_key: &str) -> u32 {
        let mut total = 0u32;
        for &ent in self.backpack_items() {
            if !self.is_owned_in_backpack(self.world.get::<ItemLocation>(ent)) {
                continue;
            }
            let Some(item) = self.world.get::<Item>(ent) else {
                continue;
            };
            if self.matches_key(item, self.world.get::<Tag>(ent), item_key) {
                total = total.saturating_add(u32::from(item.amount));
            }
        }
        total
    }

    fn consume_item(&mut self, item_key: &str, mut amount: u32) -> Result<(), CraftError> {
        if amount == 0 {
            return Ok(());
        }
        if self.item_count(item_key) < amount {
            return Err(CraftError::InventoryFailure(format!(
                "背包材料不足：{item_key}"
            )));
        }

        let matching_entities: Vec<Entity> = self
            .backpack_items()
            .iter()
            .copied()
            .filter(|&ent| {
                self.is_owned_in_backpack(self.world.get::<ItemLocation>(ent))
                    && self.world.get::<Item>(ent).is_some_and(|item| {
                        self.matches_key(item, self.world.get::<Tag>(ent), item_key)
                    })
            })
            .collect();

        let backpack_entity = self
            .world
            .get::<PlayerEquipment>(self.crafter)
            .and_then(|eq| eq.backpack_entity);

        for item_ent in matching_entities {
            if amount == 0 {
                break;
            }
            let mut despawn = false;
            if let Some(mut item) = self.world.get_mut::<Item>(item_ent) {
                let take = u32::from(item.amount).min(amount);
                item.amount -= take as u16;
                amount -= take;
                if item.amount == 0 {
                    despawn = true;
                }
            }
            if despawn {
                self.world.entity_mut(item_ent).despawn();
                if let Some(bp) = backpack_entity
                    && let Some(mut container) = self.world.get_mut::<Container>(bp)
                {
                    container.items.retain(|&e| e != item_ent);
                }
            }
        }

        if amount > 0 {
            return Err(CraftError::InventoryFailure(format!(
                "扣減材料未完成：{item_key}"
            )));
        }
        Ok(())
    }

    fn grant_item(&mut self, crafted: CraftedItemOutput) -> Result<(), CraftError> {
        let item_id = (self.item_id_resolver)(&crafted.item_type)
            .unwrap_or_else(|| default_scroll_item_id(None));
        let amount = u16::try_from(crafted.amount)
            .map_err(|_| CraftError::InventoryFailure("產出數量超過 u16 上限".to_string()))?;

        let new_entity = self
            .world
            .spawn((
                Item {
                    item_id,
                    amount,
                    name: crafted.item_type.clone(),
                    color: crafted.hue,
                    durability: crafted.durability.unwrap_or(0) as u16,
                    max_durability: crafted.durability.unwrap_or(0) as u16,
                    stackable: true,
                    ..Item::default()
                },
                Tag::new(&crafted.item_type),
                ItemLocation::Backpack {
                    owner: self.crafter,
                },
            ))
            .id();
        // 配方效果/冷卻尚未接至 ConsumableStats，需規格確認
        crate::core::item_network::sync_item_entity_defaults(self.world, new_entity, None);
        self.granted.push(new_entity);

        if let Some(bp) = self
            .world
            .get::<PlayerEquipment>(self.crafter)
            .and_then(|eq| eq.backpack_entity)
            && let Some(mut container) = self.world.get_mut::<Container>(bp)
        {
            container.items.push(new_entity);
        }

        Ok(())
    }

    fn has_tool(&self, tool_tag: &str) -> bool {
        let candidates = self
            .backpack_items()
            .iter()
            .copied()
            .chain(self.equipped_entities());
        for ent in candidates {
            if let Some(tag) = self.world.get::<Tag>(ent)
                && tag.0 == tool_tag
            {
                return true;
            }
            if let Some(item) = self.world.get::<Item>(ent)
                && (self.item_id_resolver)(tool_tag) == Some(item.item_id)
            {
                return true;
            }
        }
        false
    }

    fn has_heat_source(&self) -> bool {
        const HEAT_KEYWORDS: &[&str] =
            &["campfire", "forge", "fire", "brazier", "營火", "熔爐", "火"];
        self.has_nearby_environment(HEAT_KEYWORDS)
    }

    fn has_oven(&self) -> bool {
        const OVEN_KEYWORDS: &[&str] = &["oven", "stove", "kiln", "烤爐", "烤箱", "爐灶"];
        self.has_nearby_environment(OVEN_KEYWORDS)
    }

    fn has_water_source(&self) -> bool {
        const WATER_KEYWORDS: &[&str] = &["water", "well", "fountain", "tub", "水", "井", "噴泉"];
        self.has_nearby_water_tile() || self.has_nearby_environment(WATER_KEYWORDS)
    }

    fn mana(&self) -> u32 {
        self.world
            .get::<CombatStats>(self.crafter)
            .map(|stats| u32::from(stats.mana))
            .unwrap_or(0)
    }

    fn consume_mana(&mut self, amount: u32) -> Result<(), CraftError> {
        let cost = u16::try_from(amount).unwrap_or(u16::MAX);
        let Some(mut stats) = self.world.get_mut::<CombatStats>(self.crafter) else {
            return Err(CraftError::InsufficientMana {
                required: amount,
                actual: 0,
            });
        };
        let actual = u32::from(stats.mana);
        if !stats.use_mana(cost) {
            return Err(CraftError::InsufficientMana {
                required: amount,
                actual,
            });
        }
        Ok(())
    }

    fn has_spell(&self, spell_id: u32) -> bool {
        let Ok(spell_id_u16) = u16::try_from(spell_id) else {
            return false;
        };
        let candidates = std::iter::once(self.crafter)
            .chain(self.backpack_items().iter().copied())
            .chain(self.equipped_entities());
        for ent in candidates {
            if let Some(book) = self.world.get::<SpellbookComponent>(ent)
                && book.has_spell(spell_id_u16)
            {
                return true;
            }
        }
        false
    }

    fn crafter_name(&self) -> Option<&str> {
        self.world
            .get::<crate::core::ecs::components::Player>(self.crafter)
            .map(|p| p.character_name.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::crafting::{
        CraftEngine, CraftGumpState, CraftOutcome, CraftRoll, INSCRIPTION_SYSTEM_KEY,
        INSCRIPTION_TOOL_TAG,
    };
    use crate::core::ecs::components::Player;
    use crate::core::ecs::systems::skill::{Skill, SkillId};
    use crate::core::ecs::systems::spell_engine::SpellRegistry;
    use crate::core::ecs::systems::spellbook::SpellbookType;

    fn spawn_scribe_with_backpack(
        world: &mut World,
        inscription_skill: f32,
        mana: u16,
    ) -> (Entity, Entity) {
        let mut skills = SkillSet::new();
        let mut ins = Skill::new(SkillId::Inscription, "Inscription");
        ins.value = inscription_skill;
        skills.add_skill(ins);

        let backpack = world.spawn(Container::default()).id();
        let mut equipment = PlayerEquipment::default();
        equipment.backpack_entity = Some(backpack);

        let player = world
            .spawn((
                Player::new("acc_scribe", "ArdorScribe", 0x1001),
                CombatStats {
                    mana,
                    max_mana: mana.max(100),
                    ..Default::default()
                },
                skills,
                equipment,
            ))
            .id();

        // 放置書寫筆至背包
        let pen = world
            .spawn((
                Item {
                    item_id: 0x0FBF,
                    amount: 1,
                    name: "Scribe's Pen".to_string(),
                    ..Item::default()
                },
                Tag::new(INSCRIPTION_TOOL_TAG),
                ItemLocation::Backpack { owner: player },
            ))
            .id();
        world
            .get_mut::<Container>(backpack)
            .expect("背包容器應存在")
            .items
            .push(pen);

        (player, backpack)
    }

    fn add_backpack_item(
        world: &mut World,
        owner: Entity,
        backpack: Entity,
        key: &str,
        amount: u16,
    ) {
        let item_id = default_crafting_item_id(key).unwrap_or(0x0EF3);
        let ent = world
            .spawn((
                Item {
                    item_id,
                    amount,
                    name: key.to_string(),
                    stackable: true,
                    ..Item::default()
                },
                Tag::new(key),
                ItemLocation::Backpack { owner },
            ))
            .id();
        world
            .get_mut::<Container>(backpack)
            .expect("背包容器應存在")
            .items
            .push(ent);
    }

    fn give_spellbook(
        world: &mut World,
        owner: Entity,
        backpack: Entity,
        book_type: SpellbookType,
        unlocked: &[u16],
    ) {
        let mut book = SpellbookComponent::new(book_type);
        for &id in unlocked {
            book.unlock_spell(id);
        }
        let ent = world
            .spawn((
                Item {
                    item_id: book_type.item_id(),
                    amount: 1,
                    name: format!("{book_type:?} Spellbook"),
                    ..Item::default()
                },
                book,
                ItemLocation::Backpack { owner },
            ))
            .id();
        world
            .get_mut::<Container>(backpack)
            .expect("背包容器應存在")
            .items
            .push(ent);
    }

    #[test]
    fn inscription_rejects_when_spell_not_owned_without_consuming_resources() {
        let mut engine = CraftEngine::new();
        engine
            .register_inscription()
            .expect("應可載入 inscription.toml");

        let mut world = World::new();
        let (player, backpack) = spawn_scribe_with_backpack(&mut world, 100.0, 50);
        // 給予法術書，但只解鎖 1 號法術，未解鎖 5 號（Magic Arrow）
        give_spellbook(&mut world, player, backpack, SpellbookType::Magery, &[1]);
        add_backpack_item(&mut world, player, backpack, "blank_scroll", 3);
        add_backpack_item(&mut world, player, backpack, "sulfurous_ash", 3);

        let mut state = CraftGumpState::new(INSCRIPTION_SYSTEM_KEY);
        let mut ctx = EcsCraftActorContext::new(&mut world, player);
        let err = engine
            .craft_by_recipe_id(
                &mut state,
                &mut ctx,
                "magic_arrow_scroll",
                CraftRoll::new(0.0, 0.9),
            )
            .expect_err("未習得對應法術時應拒絕抄寫");

        assert_eq!(err, CraftError::MissingSpell(5));
        assert_eq!(ctx.mana(), 50, "拒絕抄寫不應扣除法力");
        assert_eq!(
            ctx.item_count("blank_scroll"),
            3,
            "拒絕抄寫不應扣除空白捲軸"
        );
        assert_eq!(ctx.item_count("sulfurous_ash"), 3, "拒絕抄寫不應扣除藥材");
        assert_eq!(ctx.item_count("magic_arrow_scroll"), 0);
    }

    #[test]
    fn inscription_rejects_when_mana_or_materials_insufficient() {
        let mut engine = CraftEngine::new();
        engine
            .register_inscription()
            .expect("應可載入 inscription.toml");

        let mut world = World::new();
        let (player, backpack) = spawn_scribe_with_backpack(&mut world, 100.0, 3);
        give_spellbook(&mut world, player, backpack, SpellbookType::Magery, &[5]);
        add_backpack_item(&mut world, player, backpack, "blank_scroll", 2);
        add_backpack_item(&mut world, player, backpack, "sulfurous_ash", 2);

        let mut state = CraftGumpState::new(INSCRIPTION_SYSTEM_KEY);
        {
            let mut ctx = EcsCraftActorContext::new(&mut world, player);
            let err_mana = engine
                .craft_by_recipe_id(
                    &mut state,
                    &mut ctx,
                    "magic_arrow_scroll",
                    CraftRoll::new(0.0, 0.9),
                )
                .expect_err("法力不足應阻擋製作");
            assert_eq!(
                err_mana,
                CraftError::InsufficientMana {
                    required: 4,
                    actual: 3
                }
            );
            assert_eq!(ctx.item_count("blank_scroll"), 2);
            assert_eq!(ctx.item_count("sulfurous_ash"), 2);
        }

        // 補足法力但移除空白捲軸
        world
            .get_mut::<CombatStats>(player)
            .expect("CombatStats 應存在")
            .mana = 20;
        {
            let mut ctx = EcsCraftActorContext::new(&mut world, player);
            ctx.consume_item("blank_scroll", 2)
                .expect("測試前清空空白捲軸");
            let err_mat = engine
                .craft_by_recipe_id(
                    &mut state,
                    &mut ctx,
                    "magic_arrow_scroll",
                    CraftRoll::new(0.0, 0.9),
                )
                .expect_err("缺少空白捲軸應阻擋製作");
            assert!(matches!(err_mat, CraftError::InsufficientMaterials { .. }));
            assert_eq!(ctx.mana(), 20, "材料不足不應扣除法力");
            assert_eq!(ctx.item_count("sulfurous_ash"), 2, "材料不足不應扣除藥材");
        }
    }

    #[test]
    fn inscription_succeeds_and_consumes_mana_scroll_and_reagents() {
        let mut engine = CraftEngine::new();
        engine
            .register_inscription()
            .expect("應可載入 inscription.toml");
        if let Ok(registry) =
            SpellRegistry::from_toml(include_str!("../../data/spells_registry.toml"))
        {
            let synced = engine.sync_inscription_mana_from_registry(&registry);
            assert!(synced >= 64, "應至少同步 64 條 Magery 法術法力");
        }

        let mut world = World::new();
        let (player, backpack) = spawn_scribe_with_backpack(&mut world, 100.0, 40);
        // 解鎖 Recall (32)
        give_spellbook(&mut world, player, backpack, SpellbookType::Magery, &[32]);
        add_backpack_item(&mut world, player, backpack, "blank_scroll", 2);
        add_backpack_item(&mut world, player, backpack, "black_pearl", 2);
        add_backpack_item(&mut world, player, backpack, "blood_moss", 2);
        add_backpack_item(&mut world, player, backpack, "mandrake_root", 2);

        let mut state = CraftGumpState::new(INSCRIPTION_SYSTEM_KEY);
        let mut ctx = EcsCraftActorContext::new(&mut world, player);
        let outcome = engine
            .craft_by_recipe_id(
                &mut state,
                &mut ctx,
                "recall_scroll",
                CraftRoll::new(0.05, 0.99),
            )
            .expect("條件滿足應成功抄寫 Recall 捲軸");

        match outcome {
            CraftOutcome::Success { item, .. } => {
                assert_eq!(item.item_type, "recall_scroll");
                assert_eq!(item.amount, 1);
            }
            other => panic!("預期抄寫成功，實際：{other:?}"),
        }

        assert_eq!(ctx.mana(), 29, "Recall 應消耗 11 點法力 (40 - 11)");
        assert_eq!(ctx.item_count("blank_scroll"), 1);
        assert_eq!(ctx.item_count("black_pearl"), 1);
        assert_eq!(ctx.item_count("blood_moss"), 1);
        assert_eq!(ctx.item_count("mandrake_root"), 1);
        assert_eq!(
            ctx.item_count("recall_scroll"),
            1,
            "背包應產出 1 張 recall_scroll"
        );
    }

    #[test]
    fn inscription_failure_retains_blank_scroll_when_configured() {
        let mut engine = CraftEngine::new();
        engine
            .register_inscription()
            .expect("應可載入 inscription.toml");

        let mut world = World::new();
        let (player, backpack) = spawn_scribe_with_backpack(&mut world, 20.0, 40);
        give_spellbook(&mut world, player, backpack, SpellbookType::Magery, &[5]);
        add_backpack_item(&mut world, player, backpack, "blank_scroll", 2);
        add_backpack_item(&mut world, player, backpack, "sulfurous_ash", 2);

        let mut state = CraftGumpState::new(INSCRIPTION_SYSTEM_KEY);
        let mut ctx = EcsCraftActorContext::new(&mut world, player);
        let outcome = engine
            .craft_by_recipe_id(
                &mut state,
                &mut ctx,
                "magic_arrow_scroll",
                CraftRoll::new(0.99, 0.99),
            )
            .expect("失敗檢定應回傳 CraftOutcome::Failed");

        assert!(matches!(outcome, CraftOutcome::Failed { .. }));
        assert_eq!(ctx.mana(), 36, "失敗仍會消耗法力（[待確認規格]）");
        assert_eq!(ctx.item_count("blank_scroll"), 2, "失敗應保留空白捲軸");
        assert_eq!(ctx.item_count("sulfurous_ash"), 1, "失敗應消耗藥材");
        assert_eq!(ctx.item_count("magic_arrow_scroll"), 0);
    }

    #[test]
    fn default_crafting_item_id_maps_dragon_scale_four_pieces_and_rejects_unknown() {
        assert_eq!(default_crafting_item_id("dragon_scale_gloves"), Some(0x2643));
        assert_eq!(default_crafting_item_id("dragon_scale_arms"), Some(0x2657));
        assert_eq!(default_crafting_item_id("dragon_scale_legs"), Some(0x2647));
        assert_eq!(default_crafting_item_id("dragon_scale_helm"), Some(0x2645));
        assert_eq!(default_crafting_item_id("unknown_crafting_item_key"), None);
    }

    #[test]
    fn default_crafting_item_id_maps_yumi() {
        assert_eq!(default_crafting_item_id("yumi"), Some(0x27A5));
    }

    #[test]
    fn default_crafting_item_id_maps_sa01_gargish_nine_items_and_rejects_unknown() {
        assert_eq!(default_crafting_item_id("blood_blade"), Some(0x08FE));
        assert_eq!(default_crafting_item_id("soul_glaive"), Some(0x090A));
        assert_eq!(default_crafting_item_id("gargish_plate_chest"), Some(0x030A));
        assert_eq!(default_crafting_item_id("gargish_plate_arms"), Some(0x0308));
        assert_eq!(default_crafting_item_id("gargish_plate_legs"), Some(0x030E));
        assert_eq!(default_crafting_item_id("gargish_plate_kilt"), Some(0x030C));
        assert_eq!(default_crafting_item_id("gargish_kite_shield"), Some(0x4201));
        assert_eq!(default_crafting_item_id("gargish_chaos_shield"), Some(0x4228));
        assert_eq!(default_crafting_item_id("gargish_order_shield"), Some(0x422A));
        assert_eq!(default_crafting_item_id("unknown_sa01_gargish_key"), None);
    }

    #[test]
    fn default_crafting_item_id_maps_sa02_gargish_twenty_weapons_and_rejects_unknown() {
        let cases = [
            ("gargish_axe", 0x48B2),
            ("gargish_bardiche", 0x48B4),
            ("gargish_battle_axe", 0x48B0),
            ("gargish_bone_harvester", 0x48C6),
            ("gargish_dagger", 0x0902),
            ("gargish_daisho", 0x48D0),
            ("gargish_katana", 0x48BA),
            ("gargish_kryss", 0x48BC),
            ("gargish_lance", 0x48CA),
            ("gargish_maul", 0x48C2),
            ("gargish_pike", 0x48C8),
            ("gargish_scythe", 0x48C4),
            ("gargish_talwar", 0x0908),
            ("gargish_tekagi", 0x48CE),
            ("gargish_tessen", 0x48CC),
            ("gargish_war_fork", 0x48BE),
            ("gargish_war_hammer", 0x48C0),
        ];
        for (key, expected_id) in cases {
            assert_eq!(
                default_crafting_item_id(key),
                Some(expected_id),
                "{key} item_id mismatch"
            );
        }
        assert_eq!(default_crafting_item_id("unknown_sa02_gargish_key"), None);
    }

    #[test]
    fn default_crafting_item_id_maps_sa03_gargish_six_armor_items_and_rejects_unknown() {
        let cases = [
            ("gargish_leather_arms", 0x0302),
            ("gargish_leather_chest", 0x0304),
            ("gargish_leather_legs", 0x0305),
            ("gargish_leather_kilt", 0x0311),
            ("gargish_cloth_chest", 0x0406),
            ("gargish_leather_wing_armor", 0x457E),
        ];
        for (key, expected_id) in cases {
            assert_eq!(
                default_crafting_item_id(key),
                Some(expected_id),
                "{key} item_id mismatch"
            );
        }
        assert_eq!(default_crafting_item_id("unknown_sa03_gargish_key"), None);
    }

    #[test]
    fn default_crafting_item_id_maps_sa05_dual_short_axes_and_rejects_unknown() {
        assert_eq!(default_crafting_item_id("dual_short_axes"), Some(0x08FD));
        assert_eq!(default_crafting_item_id("unknown_sa05_gargish_key"), None);
    }
}
