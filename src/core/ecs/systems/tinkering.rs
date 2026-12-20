//! 修補（Tinkering）製作系統與 ECS 背包／工具整合（T-03-35）
//!
//! 職責：
//! - 將 `data/crafting/tinkering.toml` 配方表註冊至共用 Craft Gump 引擎 [`crate::core::crafting::CraftEngine`]（`T-03-03`）。
//! - 檢核修補工具（Tinker Tools）持有與耐久狀態，以及礦錠（對齊 `T-03-27` 熔煉產出）、木料與寶石等材料數量。
//! - 通過技能檢定後原子化扣減材料，並產出開鎖器（對齊 `T-03-07`）、採集／生產工具（對齊採礦／伐木等）、珠寶與機械組件放入玩家背包。
//! - 處理材質色碼／耐久繼承、高品質加成、失敗材料保留與修補工具耐久消耗。
//!
//! # `[待確認規格]` 標註項目
//! - 修補工具圖形編號：`ITEM_ID_TINKER_TOOLS`（`0x1EB8`）與 `ITEM_ID_TINKER_TOOLS_ALT`（`0x1EBC`）。
//! - 各類工具／組件／珠寶／陷阱之 UO 圖形編號與單位重量。
//! - 每次製作嘗試消耗之修補工具耐久度：`DEFAULT_TINKER_TOOL_WEAR`（`1` 點）。
//! - 失敗材料保留比例：`tinkering.toml` 之 `failure_retain_ratio`（`0.5`）。
//! - 製作成功／失敗音效 ID：`DEFAULT_TINKER_SOUND`（`0x002A`）。

use std::collections::HashSet;

use bevy_ecs::prelude::*;
use thiserror::Error;
use tracing::{debug, info};

use crate::core::crafting::{
    CraftActorContext, CraftEngine, CraftError, CraftGumpPayload, CraftGumpState, CraftOutcome,
    CraftQuality, CraftRoll, CraftedItemOutput, TINKERING_SYSTEM_KEY,
};
use crate::core::ecs::components::{Item, Player, Tag, Transform};
use crate::core::ecs::systems::inventory::{Container, Inventory};
use crate::core::ecs::systems::item::{InContainer, WeaponStats, WeaponType};
use crate::core::ecs::systems::mining::{
    ITEM_ID_INGOT, ITEM_ID_PICKAXE, ITEM_ID_SHOVEL, OreType, notify_session, player_serial_of,
    player_session_id, send_packet,
};
use crate::core::ecs::systems::skill::lockpicking::ITEM_ID_LOCKPICK;
use crate::core::ecs::systems::skill::lumberjacking::ITEM_ID_LOG;
use crate::core::ecs::systems::skill::{SkillId, SkillSet};
use crate::core::item_network::{
    ItemLocation, PlayerEquipment, consume_backpack_item_entity, stack_or_add_item_to_backpack,
};
use crate::network::codec::UoPacket;

/// `[待確認規格]` UO 標準修補工具組（Tinker's Tools）圖形編號
pub const ITEM_ID_TINKER_TOOLS: u16 = 0x1EB8;
/// `[待確認規格]` UO 修補工具組替代圖形編號
pub const ITEM_ID_TINKER_TOOLS_ALT: u16 = 0x1EBC;

/// `[待確認規格]` UO 木板（Board）圖形編號
pub const ITEM_ID_BOARD: u16 = 0x1BD7;
/// `[待確認規格]` UO 木板替代圖形編號
pub const ITEM_ID_BOARD_ALT: u16 = 0x1BD8;

/// `[待確認規格]` UO 伐木斧（Hatchet，對齊 `lumberjacking::AXE_ITEM_IDS`）
pub const ITEM_ID_HATCHET: u16 = 0x0F43;
/// `[待確認規格]` UO 剪刀（Scissors）
pub const ITEM_ID_SCISSORS: u16 = 0x0F9F;
/// `[待確認規格]` UO 縫紉工具（Sewing Kit）
pub const ITEM_ID_SEWING_KIT: u16 = 0x0F9D;
/// `[待確認規格]` UO 研缽與杵（Mortar and Pestle）
pub const ITEM_ID_MORTAR_PESTLE: u16 = 0x0E9B;
/// `[待確認規格]` UO 製弓工具（Fletcher's Tools）
pub const ITEM_ID_FLETCHER_TOOLS: u16 = 0x1022;
/// `[待確認規格]` UO 木工鋸（Saw）
pub const ITEM_ID_SAW: u16 = 0x1034;
/// `[待確認規格]` UO 鐵匠錘（Smith's Hammer）
pub const ITEM_ID_SMITH_HAMMER: u16 = 0x13E3;

/// `[待確認規格]` UO 機械組件圖形編號
pub const ITEM_ID_GEARS: u16 = 0x1053;
pub const ITEM_ID_SPRINGS: u16 = 0x105D;
pub const ITEM_ID_HINGE: u16 = 0x1055;
pub const ITEM_ID_BARREL_HOOPS: u16 = 0x1DB7;
pub const ITEM_ID_AXLE: u16 = 0x105B;
pub const ITEM_ID_CLOCK_PARTS: u16 = 0x104F;
pub const ITEM_ID_CLOCKWORK_ASSEMBLY: u16 = 0x1E83;

/// `[待確認規格]` UO 珠寶圖形編號
pub const ITEM_ID_RING: u16 = 0x108A;
pub const ITEM_ID_NECKLACE: u16 = 0x1085;
pub const ITEM_ID_BRACELET: u16 = 0x1086;
/// SA-04b 石像鬼飾品圖形編號（ServUO Jewelry/Gargish*.cs）
pub const ITEM_ID_GARGISH_NECKLACE: u16 = 0x4210;
pub const ITEM_ID_GARGISH_BRACELET: u16 = 0x4211;
pub const ITEM_ID_GARGISH_RING: u16 = 0x4212;
pub const ITEM_ID_GARGISH_EARRINGS: u16 = 0x4213;
/// SA-08 石像鬼武器圖形編號（ServUO DefTinkering / Weapons/Gargish*.cs）
pub const ITEM_ID_GARGISH_CLEAVER: u16 = 0x48AE;
pub const ITEM_ID_GARGISH_BUTCHER_KNIFE: u16 = 0x48B6;

/// `[待確認規格]` UO 寶箱陷阱組件圖形編號
pub const ITEM_ID_DART_TRAP: u16 = 0x1B00;
pub const ITEM_ID_POISON_TRAP: u16 = 0x1B01;
pub const ITEM_ID_EXPLOSION_TRAP: u16 = 0x1B02;

/// `[待確認規格]` 每次修補製作嘗試消耗之工具耐久度
pub const DEFAULT_TINKER_TOOL_WEAR: u16 = 1;
/// `[待確認規格]` 修補製作完成音效 ID
pub const DEFAULT_TINKER_SOUND: u16 = 0x002A;

/// 判斷物品圖形編號是否為修補工具組（Tinker's Tools）
pub const fn is_tinker_tools_item_id(item_id: u16) -> bool {
    matches!(item_id, ITEM_ID_TINKER_TOOLS | ITEM_ID_TINKER_TOOLS_ALT)
}

/// `[待確認規格]` 修補產出物品之實體規格定義
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TinkeringItemSpec {
    pub item_id: u16,
    pub display_name: &'static str,
    pub stackable: bool,
    pub unit_weight: u16,
    pub default_durability: u16,
    pub is_weapon: bool,
    pub weapon_type: Option<WeaponType>,
    pub min_damage: u16,
    pub max_damage: u16,
}

impl TinkeringItemSpec {
    const fn non_weapon(
        item_id: u16,
        display_name: &'static str,
        stackable: bool,
        unit_weight: u16,
        default_durability: u16,
    ) -> Self {
        Self {
            item_id,
            display_name,
            stackable,
            unit_weight,
            default_durability,
            is_weapon: false,
            weapon_type: None,
            min_damage: 0,
            max_damage: 0,
        }
    }

    const fn weapon(
        item_id: u16,
        display_name: &'static str,
        unit_weight: u16,
        default_durability: u16,
        weapon_type: WeaponType,
        min_damage: u16,
        max_damage: u16,
    ) -> Self {
        Self {
            item_id,
            display_name,
            stackable: false,
            unit_weight,
            default_durability,
            is_weapon: true,
            weapon_type: Some(weapon_type),
            min_damage,
            max_damage,
        }
    }
}

/// 依 `tinkering.toml` 之 `item_type` 查詢對應的 UO 物品模型規格
pub fn tinkering_item_spec(item_type: &str) -> Option<TinkeringItemSpec> {
    match item_type {
        "tinker_tools" => Some(TinkeringItemSpec::non_weapon(
            ITEM_ID_TINKER_TOOLS,
            "Tinker's Tools",
            false,
            2,
            50,
        )),
        "scissors" => Some(TinkeringItemSpec::non_weapon(
            ITEM_ID_SCISSORS,
            "Scissors",
            false,
            1,
            50,
        )),
        "sewing_kit" => Some(TinkeringItemSpec::non_weapon(
            ITEM_ID_SEWING_KIT,
            "Sewing Kit",
            false,
            2,
            50,
        )),
        "mortar_pestle" => Some(TinkeringItemSpec::non_weapon(
            ITEM_ID_MORTAR_PESTLE,
            "Mortar and Pestle",
            false,
            1,
            50,
        )),
        "fletcher_tools" => Some(TinkeringItemSpec::non_weapon(
            ITEM_ID_FLETCHER_TOOLS,
            "Fletcher's Tools",
            false,
            2,
            50,
        )),
        "saw" => Some(TinkeringItemSpec::non_weapon(
            ITEM_ID_SAW,
            "Saw",
            false,
            2,
            50,
        )),
        "smith_hammer" => Some(TinkeringItemSpec::non_weapon(
            ITEM_ID_SMITH_HAMMER,
            "Smith's Hammer",
            false,
            4,
            50,
        )),
        "pickaxe" => Some(TinkeringItemSpec::non_weapon(
            ITEM_ID_PICKAXE,
            "Pickaxe",
            false,
            11,
            50,
        )),
        "hatchet" => Some(TinkeringItemSpec::non_weapon(
            ITEM_ID_HATCHET,
            "Hatchet",
            false,
            4,
            50,
        )),
        "shovel" => Some(TinkeringItemSpec::non_weapon(
            ITEM_ID_SHOVEL,
            "Shovel",
            false,
            5,
            50,
        )),
        "gargish_butcher_knife" => Some(TinkeringItemSpec::weapon(
            ITEM_ID_GARGISH_BUTCHER_KNIFE,
            "Gargish Butcher Knife",
            1,
            40,
            WeaponType::Dagger,
            5,
            11,
        )),
        "gargish_cleaver" => Some(TinkeringItemSpec::weapon(
            ITEM_ID_GARGISH_CLEAVER,
            "Gargish Cleaver",
            2,
            45,
            WeaponType::Dagger,
            6,
            12,
        )),
        "gears" => Some(TinkeringItemSpec::non_weapon(
            ITEM_ID_GEARS,
            "Gears",
            true,
            1,
            30,
        )),
        "springs" => Some(TinkeringItemSpec::non_weapon(
            ITEM_ID_SPRINGS,
            "Springs",
            true,
            1,
            30,
        )),
        "hinge" => Some(TinkeringItemSpec::non_weapon(
            ITEM_ID_HINGE,
            "Hinge",
            true,
            1,
            30,
        )),
        "barrel_hoops" => Some(TinkeringItemSpec::non_weapon(
            ITEM_ID_BARREL_HOOPS,
            "Barrel Hoops",
            true,
            2,
            40,
        )),
        "lockpick" => Some(TinkeringItemSpec::non_weapon(
            ITEM_ID_LOCKPICK,
            "Lockpick",
            true,
            1,
            10,
        )),
        "axle" => Some(TinkeringItemSpec::non_weapon(
            ITEM_ID_AXLE,
            "Axle",
            true,
            1,
            30,
        )),
        "clock_parts" => Some(TinkeringItemSpec::non_weapon(
            ITEM_ID_CLOCK_PARTS,
            "Clock Parts",
            true,
            1,
            30,
        )),
        "clockwork_assembly" => Some(TinkeringItemSpec::non_weapon(
            ITEM_ID_CLOCKWORK_ASSEMBLY,
            "Clockwork Assembly",
            false,
            3,
            40,
        )),
        "ring" => Some(TinkeringItemSpec::non_weapon(
            ITEM_ID_RING,
            "Ring",
            false,
            1,
            40,
        )),
        "necklace" => Some(TinkeringItemSpec::non_weapon(
            ITEM_ID_NECKLACE,
            "Necklace",
            false,
            1,
            40,
        )),
        "bracelet" => Some(TinkeringItemSpec::non_weapon(
            ITEM_ID_BRACELET,
            "Bracelet",
            false,
            1,
            40,
        )),
        "star_sapphire_ring" => Some(TinkeringItemSpec::non_weapon(
            ITEM_ID_RING,
            "Star Sapphire Ring",
            false,
            1,
            55,
        )),
        "gargish_necklace" => Some(TinkeringItemSpec::non_weapon(
            ITEM_ID_GARGISH_NECKLACE,
            "Gargish Necklace",
            false,
            1,
            40,
        )),
        "gargish_bracelet" => Some(TinkeringItemSpec::non_weapon(
            ITEM_ID_GARGISH_BRACELET,
            "Gargish Bracelet",
            false,
            1,
            40,
        )),
        "gargish_ring" => Some(TinkeringItemSpec::non_weapon(
            ITEM_ID_GARGISH_RING,
            "Gargish Ring",
            false,
            1,
            40,
        )),
        "gargish_earrings" => Some(TinkeringItemSpec::non_weapon(
            ITEM_ID_GARGISH_EARRINGS,
            "Gargish Earrings",
            false,
            1,
            40,
        )),
        "dart_trap" => Some(TinkeringItemSpec::non_weapon(
            ITEM_ID_DART_TRAP,
            "Dart Trap",
            false,
            1,
            1,
        )),
        "poison_trap" => Some(TinkeringItemSpec::non_weapon(
            ITEM_ID_POISON_TRAP,
            "Poison Trap",
            false,
            1,
            1,
        )),
        "explosion_trap" => Some(TinkeringItemSpec::non_weapon(
            ITEM_ID_EXPLOSION_TRAP,
            "Explosion Trap",
            false,
            1,
            1,
        )),
        _ => None,
    }
}

/// 建立並註冊修補配方表（`data/crafting/tinkering.toml`）的共用 [`CraftEngine`]
pub fn tinkering_craft_engine() -> Result<CraftEngine, CraftError> {
    let mut engine = CraftEngine::new();
    engine.register_tinkering()?;
    Ok(engine)
}

/// 產生修補共用製作選單（Craft Gump）介面資料
pub fn build_tinker_craft_gump(
    state: &CraftGumpState,
    player_skill: f32,
) -> Result<CraftGumpPayload, TinkerCraftError> {
    let engine = tinkering_craft_engine()?;
    Ok(engine.build_craft_gump(state, player_skill)?)
}

/// 修補製作流程錯誤
#[derive(Debug, Error, Clone, PartialEq)]
pub enum TinkerCraftError {
    #[error("找不到玩家實體")]
    PlayerMissing,
    #[error("玩家沒有可用的背包")]
    BackpackUnavailable,
    #[error("未持有可用的修補工具（Tinker's Tools）")]
    MissingTinkerTools,
    #[error("製作引擎錯誤：{0}")]
    Engine(#[from] CraftError),
    #[error("未知的修補產出物品類型：{0}")]
    UnknownItemType(String),
    #[error("產出物品放入背包失敗：{0}")]
    BackpackAddFailed(String),
}

/// 修補製作執行結果
#[derive(Debug, Clone, PartialEq)]
pub struct TinkerCraftResult {
    pub outcome: CraftOutcome,
    pub spawned_entity: Option<Entity>,
    pub tool_entity: Entity,
    pub tool_broken: bool,
}

/// 透過共用 Craft Gump 按鈕回應觸發修補動作
pub fn handle_tinker_gump_button(
    world: &mut World,
    player: Entity,
    state: &mut CraftGumpState,
    button_id: u32,
    roll: CraftRoll,
) -> Result<Option<TinkerCraftResult>, TinkerCraftError> {
    let engine = tinkering_craft_engine()?;
    let action = CraftEngine::decode_button(button_id);
    match action {
        crate::core::crafting::CraftGumpAction::Close => Ok(None),
        crate::core::crafting::CraftGumpAction::SelectCategory(cat_idx) => {
            let sys = engine
                .get_system(&state.system_key)
                .ok_or_else(|| CraftError::SystemNotFound(state.system_key.clone()))?;
            if cat_idx >= sys.categories.len() {
                return Err(CraftError::CategoryNotFound(cat_idx).into());
            }
            state.selected_category = cat_idx;
            Ok(None)
        }
        crate::core::crafting::CraftGumpAction::SelectMaterial(mat_idx) => {
            state.selected_material = mat_idx;
            Ok(None)
        }
        crate::core::crafting::CraftGumpAction::CraftRecipe(recipe_idx) => {
            let sys = engine
                .get_system(&state.system_key)
                .ok_or_else(|| CraftError::SystemNotFound(state.system_key.clone()))?;
            let category = sys
                .categories
                .get(state.selected_category)
                .ok_or(CraftError::CategoryNotFound(state.selected_category))?;
            let recipe = category
                .recipes
                .get(recipe_idx)
                .ok_or_else(|| CraftError::RecipeNotFound(format!("index:{recipe_idx}")))?;
            let recipe_id = recipe.id.clone();
            let res =
                attempt_tinker_craft(world, player, &recipe_id, state.selected_material, roll)?;
            state.last_recipe_id = Some(recipe_id);
            Ok(Some(res))
        }
        crate::core::crafting::CraftGumpAction::MakeLast => {
            let last_id = state
                .last_recipe_id
                .clone()
                .ok_or(CraftError::NoLastRecipe)?;
            let res = attempt_tinker_craft(world, player, &last_id, state.selected_material, roll)?;
            Ok(Some(res))
        }
        crate::core::crafting::CraftGumpAction::Unknown(_) => Ok(None),
    }
}

/// 執行修補（Tinkering）配方製作：檢核工具、技能與材料，扣料並產出道具放入背包
pub fn attempt_tinker_craft(
    world: &mut World,
    player: Entity,
    recipe_id: &str,
    material_index: usize,
    roll: CraftRoll,
) -> Result<TinkerCraftResult, TinkerCraftError> {
    if world.get::<Player>(player).is_none() {
        return Err(TinkerCraftError::PlayerMissing);
    }
    if world.get::<Inventory>(player).is_none() {
        return Err(TinkerCraftError::BackpackUnavailable);
    }

    let session_id = player_session_id(world, player);
    let Some(tool_entity) = find_usable_tinker_tools(world, player) else {
        notify_session(
            world,
            session_id,
            "You must have tinker's tools in your backpack to craft that.",
        );
        return Err(TinkerCraftError::MissingTinkerTools);
    };

    let engine = tinkering_craft_engine()?;
    let mut state = CraftGumpState::new(TINKERING_SYSTEM_KEY);
    state.selected_material = material_index;

    let backpack_entities = collect_player_backpack_entities(world, player);
    let mut ctx = EcsTinkerContext {
        world,
        player,
        has_tinker_tools: true,
        backpack_entities,
        spawned_entity: None,
    };

    let outcome = engine.craft_by_recipe_id(&mut state, &mut ctx, recipe_id, roll)?;
    let spawned_entity = ctx.spawned_entity;

    let tool_broken = apply_tinker_tool_wear(world, player, tool_entity, DEFAULT_TINKER_TOOL_WEAR);
    play_tinker_sound(world, player, session_id);

    match &outcome {
        CraftOutcome::Success { item, .. } => {
            let quality_label = match item.quality {
                CraftQuality::Exceptional => "exceptional ",
                CraftQuality::Normal => "",
            };
            notify_session(
                world,
                session_id,
                &format!(
                    "You create {quality_label}{} and put it in your backpack.",
                    item.recipe_id
                ),
            );
            info!(
                "🔧 修補製作成功：player={:?} recipe={} amount={} quality={:?} entity={:?}",
                player, item.recipe_id, item.amount, item.quality, spawned_entity
            );
        }
        CraftOutcome::Failed {
            recipe_id,
            consumed,
            retained,
            ..
        } => {
            notify_session(
                world,
                session_id,
                "You fail to create the item, and some of your materials are lost.",
            );
            debug!(
                "🔧 修補製作失敗：player={:?} recipe={} consumed={:?} retained={:?}",
                player, recipe_id, consumed, retained
            );
        }
    }

    if tool_broken {
        notify_session(world, session_id, "You have worn out your tinker's tools!");
    }

    Ok(TinkerCraftResult {
        outcome,
        spawned_entity,
        tool_entity,
        tool_broken,
    })
}

struct EcsTinkerContext<'a> {
    world: &'a mut World,
    player: Entity,
    has_tinker_tools: bool,
    backpack_entities: Vec<Entity>,
    spawned_entity: Option<Entity>,
}

impl CraftActorContext for EcsTinkerContext<'_> {
    fn skill_value(&self, skill_name: &str) -> f32 {
        let Some(skills) = self.world.get::<SkillSet>(self.player) else {
            return 0.0;
        };
        let skill_id = match skill_name {
            "Tinkering" => SkillId::Tinkering,
            _ => return 0.0,
        };
        skills.get_skill(skill_id).map(|s| s.value).unwrap_or(0.0)
    }

    fn item_count(&self, item_key: &str) -> u32 {
        count_material_in_entities(self.world, &self.backpack_entities, item_key)
    }

    fn consume_item(&mut self, item_key: &str, amount: u32) -> Result<(), CraftError> {
        consume_backpack_material(self.world, self.player, item_key, amount)
            .map_err(CraftError::InventoryFailure)?;
        self.backpack_entities = collect_player_backpack_entities(self.world, self.player);
        Ok(())
    }

    fn grant_item(&mut self, output: CraftedItemOutput) -> Result<(), CraftError> {
        let spec = tinkering_item_spec(&output.item_type).ok_or_else(|| {
            CraftError::InventoryFailure(format!("未知產出類型：{}", output.item_type))
        })?;

        let amount = u16::try_from(output.amount.max(1)).unwrap_or(u16::MAX);
        let mut item = Item::new(spec.item_id, spec.display_name);
        item.amount = amount;
        item.stackable = spec.stackable;
        item.movable = true;
        item.color = output.hue;
        item.weight = spec.unit_weight.saturating_mul(amount);

        let dur = output
            .durability
            .and_then(|d| u16::try_from(d).ok())
            .unwrap_or(spec.default_durability);
        item.durability = dur;
        item.max_durability = dur;
        item.quality = match output.quality {
            CraftQuality::Normal => 0,
            CraftQuality::Exceptional => 1,
        };
        if let Some(mark) = &output.maker_mark {
            item.name = format!("{mark} {}", spec.display_name);
        }

        let entity = stack_or_add_item_to_backpack(self.world, self.player, item)
            .map_err(|e| CraftError::InventoryFailure(format!("{e:?}")))?;
        crate::core::item_network::sync_item_entity_defaults(self.world, entity, None);
        if spec.is_weapon {
            if let Some(weapon_type) = spec.weapon_type {
                let max_damage = if output.damage_bonus > 0 {
                    output.damage_bonus.min(i32::from(u16::MAX)) as u16
                } else {
                    spec.max_damage.max(1)
                };
                let min_damage = spec.min_damage.max(1).min(max_damage);
                self.world.entity_mut(entity).insert(WeaponStats {
                    min_damage,
                    max_damage,
                    attack_speed: 1.0,
                    weapon_type,
                    range: 1,
                    damage_bonus: 0,
                    hit_chance_bonus: 0,
                });
            }
        }
        self.spawned_entity = Some(entity);
        Ok(())
    }

    fn has_tool(&self, tool_tag: &str) -> bool {
        if tool_tag == "tinker_tools" {
            self.has_tinker_tools
        } else {
            true
        }
    }

    fn crafter_name(&self) -> Option<&str> {
        self.world
            .get::<Player>(self.player)
            .map(|p| p.character_name.as_str())
    }
}

fn find_usable_tinker_tools(world: &mut World, player: Entity) -> Option<Entity> {
    for entity in collect_player_backpack_entities(world, player) {
        if let Some(item) = world.get::<Item>(entity)
            && is_tinker_tools_item_id(item.item_id)
            && item.amount > 0
            && item.durability > 0
        {
            return Some(entity);
        }
    }
    if let Some(eq) = world.get::<PlayerEquipment>(player) {
        for &(_, entity) in &eq.layers {
            if let Some(item) = world.get::<Item>(entity)
                && is_tinker_tools_item_id(item.item_id)
                && item.amount > 0
                && item.durability > 0
            {
                return Some(entity);
            }
        }
    }
    None
}

fn collect_player_backpack_entities(world: &mut World, player: Entity) -> Vec<Entity> {
    let mut entities = Vec::new();
    let mut visited = HashSet::new();

    if let Some(inv) = world.get::<Inventory>(player) {
        for &entity in &inv.items {
            if visited.insert(entity) {
                entities.push(entity);
            }
        }
    }

    {
        let mut query = world.query::<(Entity, &ItemLocation)>();
        for (entity, loc) in query.iter(world) {
            if matches!(loc, ItemLocation::Backpack { owner } if *owner == player)
                && visited.insert(entity)
            {
                entities.push(entity);
            }
        }
    }

    let mut idx = 0;
    while idx < entities.len() {
        let parent = entities[idx];
        idx += 1;
        if world.get::<Container>(parent).is_some() {
            let mut query = world.query::<(Entity, &InContainer)>();
            for (child, in_cont) in query.iter(world) {
                if in_cont.container == parent && visited.insert(child) {
                    entities.push(child);
                }
            }
        }
    }

    entities
}

fn normalize_item_key(raw: &str) -> String {
    raw.trim()
        .to_ascii_lowercase()
        .replace([' ', '-', '\''], "_")
}

fn item_matches_material_key(world: &World, entity: Entity, item: &Item, key: &str) -> bool {
    if item.amount == 0 {
        return false;
    }

    if key.ends_with("_ingot") {
        if item.item_id == ITEM_ID_INGOT {
            let resolved = OreType::from_name_or_hue(&item.name, item.color)
                .unwrap_or(OreType::Iron)
                .ingot_key();
            return resolved == key;
        }
        return false;
    }

    match key {
        "board" => {
            matches!(item.item_id, ITEM_ID_BOARD | ITEM_ID_BOARD_ALT)
                || normalize_item_key(&item.name) == "board"
        }
        "log" => item.item_id == ITEM_ID_LOG || normalize_item_key(&item.name) == "log",
        _ => {
            if normalize_item_key(&item.name) == key {
                return true;
            }
            if let Some(tag) = world.get::<Tag>(entity) {
                return normalize_item_key(&tag.0) == key;
            }
            false
        }
    }
}

fn count_material_in_entities(world: &World, entities: &[Entity], item_key: &str) -> u32 {
    let mut total = 0u32;
    for &entity in entities {
        if let Some(item) = world.get::<Item>(entity)
            && item_matches_material_key(world, entity, item, item_key)
        {
            total = total.saturating_add(u32::from(item.amount));
        }
    }
    total
}

#[cfg(test)]
fn count_backpack_material(world: &mut World, player: Entity, item_key: &str) -> u32 {
    let entities = collect_player_backpack_entities(world, player);
    count_material_in_entities(world, &entities, item_key)
}

fn consume_backpack_material(
    world: &mut World,
    player: Entity,
    item_key: &str,
    amount: u32,
) -> Result<(), String> {
    if amount == 0 {
        return Ok(());
    }

    let mut remaining = amount;
    let candidates: Vec<(Entity, u16)> = collect_player_backpack_entities(world, player)
        .into_iter()
        .filter_map(|entity| {
            let item = world.get::<Item>(entity)?;
            if item_matches_material_key(world, entity, item, item_key) {
                Some((entity, item.amount))
            } else {
                None
            }
        })
        .collect();

    let total_available: u32 = candidates.iter().map(|&(_, amt)| u32::from(amt)).sum();
    if total_available < amount {
        return Err(format!(
            "材料 {item_key} 不足：需要 {amount}，目前僅有 {total_available}"
        ));
    }

    for (entity, stack_amt) in candidates {
        if remaining == 0 {
            break;
        }
        let take = remaining.min(u32::from(stack_amt)) as u16;
        consume_backpack_item_entity(world, player, entity, take)?;
        remaining -= u32::from(take);
    }

    Ok(())
}

fn apply_tinker_tool_wear(
    world: &mut World,
    player: Entity,
    tool_entity: Entity,
    wear: u16,
) -> bool {
    if wear == 0 {
        return false;
    }

    let broken = {
        let Some(mut item) = world.get_mut::<Item>(tool_entity) else {
            return false;
        };
        item.durability = item.durability.saturating_sub(wear);
        item.is_broken()
    };

    if broken {
        if let Some(mut eq) = world.get_mut::<PlayerEquipment>(player) {
            eq.layers.retain(|&(_, e)| e != tool_entity);
        }
        let _ = consume_backpack_item_entity(world, player, tool_entity, 1);
    }

    broken
}

fn play_tinker_sound(
    world: &mut World,
    player: Entity,
    session_id: Option<crate::core::network_bridge::SessionId>,
) {
    let Some(sid) = session_id else {
        return;
    };
    let Some(transform) = world.get::<Transform>(player).cloned() else {
        return;
    };
    let serial = player_serial_of(world, player, sid).unwrap_or(0);
    send_packet(
        world,
        sid,
        UoPacket::Sound {
            serial,
            sound_id: DEFAULT_TINKER_SOUND,
            x: transform.position.x.round().clamp(0.0, f32::from(u16::MAX)) as u16,
            y: transform.position.y.round().clamp(0.0, f32::from(u16::MAX)) as u16,
            z: transform
                .position
                .z
                .round()
                .clamp(f32::from(i8::MIN), f32::from(i8::MAX)) as i8,
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ecs::systems::mining::is_mining_tool_item_id;
    use crate::core::ecs::systems::skill::Skill;
    use crate::core::ecs::systems::skill::lockpicking::{
        LockDifficulty, attempt_lockpick_with_rolls, is_lockpick_item_id,
    };
    use crate::core::ecs::systems::skill::lumberjacking::is_axe_item_id;
    use crate::core::ecs::systems::world_objects::DoorComponent;
    use crate::core::entity_mapping::EntityMappingManager;
    use crate::core::network_bridge::create_network_bridge;
    use glam::Vec3;

    fn setup_tinker_world() -> (World, Entity) {
        let mut world = World::new();
        let (_net_rx, net_bridge) = create_network_bridge(32, 32);
        world.insert_resource(net_bridge);
        world.init_resource::<EntityMappingManager>();

        let mut skills = SkillSet::new();
        let mut tink = Skill::new(SkillId::Tinkering, "Tinkering");
        tink.value = 80.0;
        skills.add_skill(tink);

        let mut lockpick_skill = Skill::new(SkillId::Lockpicking, "Lockpicking");
        lockpick_skill.value = 80.0;
        skills.add_skill(lockpick_skill);

        let player = world
            .spawn((
                Player::new("acc_tinker", "TinkerTester", 0x0001_0001),
                Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
                Inventory::new(125, 400),
                PlayerEquipment::default(),
                skills,
            ))
            .id();

        (world, player)
    }

    fn give_backpack_item(world: &mut World, player: Entity, mut item: Item) -> Entity {
        stack_or_add_item_to_backpack(world, player, {
            item.movable = true;
            item
        })
        .expect("應可將測試物品放入背包")
    }

    fn give_tinker_tools(world: &mut World, player: Entity, durability: u16) -> Entity {
        let mut tools = Item::new(ITEM_ID_TINKER_TOOLS, "Tinker's Tools");
        tools.durability = durability;
        tools.max_durability = 50;
        tools.weight = 2;
        give_backpack_item(world, player, tools)
    }

    fn give_ingots(world: &mut World, player: Entity, ore: OreType, amount: u16) -> Entity {
        let mut ingot = Item::new(ITEM_ID_INGOT, ore.ingot_name());
        ingot.amount = amount;
        ingot.color = ore.hue();
        ingot.stackable = true;
        ingot.weight = amount;
        give_backpack_item(world, player, ingot)
    }

    fn give_boards(world: &mut World, player: Entity, amount: u16) -> Entity {
        let mut board = Item::new(ITEM_ID_BOARD, "Board");
        board.amount = amount;
        board.stackable = true;
        board.weight = amount;
        give_backpack_item(world, player, board)
    }

    fn give_star_sapphire(world: &mut World, player: Entity, amount: u16) -> Entity {
        let mut gem = Item::new(0x0F21, "star_sapphire");
        gem.amount = amount;
        gem.stackable = true;
        gem.weight = amount;
        give_backpack_item(world, player, gem)
    }

    #[test]
    fn tinkering_toml_registers_into_craft_engine_and_builds_gump() {
        let engine = tinkering_craft_engine().expect("tinkering.toml 應可成功註冊至 CraftEngine");
        let sys = engine
            .get_system(TINKERING_SYSTEM_KEY)
            .expect("應存在 tinkering 製作系統");
        assert_eq!(sys.tool_tag.as_deref(), Some("tinker_tools"));
        assert!(!sys.requires_anvil_and_forge);

        let state = CraftGumpState::new(TINKERING_SYSTEM_KEY);
        let payload = build_tinker_craft_gump(&state, 80.0).expect("應可產生修補 Gump");
        assert!(payload.texts.iter().any(|t| t.contains("Tinkering")));
        assert!(payload.texts.iter().any(|t| t.contains("Tinker Tools")));
    }

    #[test]
    fn reject_when_missing_tinker_tools_without_consuming_materials() {
        let (mut world, player) = setup_tinker_world();
        give_ingots(&mut world, player, OreType::Iron, 10);

        let err = attempt_tinker_craft(&mut world, player, "lockpick", 0, CraftRoll::new(0.0, 0.5))
            .expect_err("未持有修補工具時應拒絕製作");
        assert_eq!(err, TinkerCraftError::MissingTinkerTools);
        assert_eq!(
            count_backpack_material(&mut world, player, "iron_ingot"),
            10,
            "拒絕製作時不應誤扣鐵錠"
        );
    }

    #[test]
    fn reject_when_materials_insufficient_without_consuming() {
        let (mut world, player) = setup_tinker_world();
        let tool = give_tinker_tools(&mut world, player, 10);
        give_ingots(&mut world, player, OreType::Iron, 1);

        // clockwork_assembly 需要 2 iron_ingot + 2 board
        let err = attempt_tinker_craft(
            &mut world,
            player,
            "clockwork_assembly",
            0,
            CraftRoll::new(0.0, 0.5),
        )
        .expect_err("材料不足時應拒絕製作");

        assert!(matches!(
            err,
            TinkerCraftError::Engine(CraftError::InsufficientMaterials { .. })
        ));
        assert_eq!(
            count_backpack_material(&mut world, player, "iron_ingot"),
            1,
            "材料不足時不應誤扣現有鐵錠"
        );
        assert_eq!(
            world.get::<Item>(tool).map(|i| i.durability),
            Some(10),
            "材料不足拒絕製作時不應消耗工具耐久"
        );
    }

    #[test]
    fn craft_lockpick_consumes_ingot_and_works_with_lockpicking_system() {
        let (mut world, player) = setup_tinker_world();
        give_tinker_tools(&mut world, player, 10);
        give_ingots(&mut world, player, OreType::Iron, 5);

        let result =
            attempt_tinker_craft(&mut world, player, "lockpick", 0, CraftRoll::new(0.0, 0.9))
                .expect("材料與技能充足時應成功製作開鎖器");

        assert!(matches!(result.outcome, CraftOutcome::Success { .. }));
        assert_eq!(count_backpack_material(&mut world, player, "iron_ingot"), 4);

        let lockpick_entity = result.spawned_entity.expect("應產出開鎖器實體");
        let lockpick_item = world.get::<Item>(lockpick_entity).expect("開鎖器應存在");
        assert!(is_lockpick_item_id(lockpick_item.item_id));
        assert_eq!(lockpick_item.amount, 1);

        // 驗證產出的開鎖器可直接供 T-03-07 開鎖系統使用
        let door = world
            .spawn((
                DoorComponent {
                    closed_id: 0x06A5,
                    open_id: 0x06A6,
                    open_offset_dx: 1,
                    open_offset_dy: -1,
                    is_open: false,
                    locked: true,
                    lock_id: 1001,
                    key_id: 0,
                    auto_close_at: None,
                },
                LockDifficulty::new(0.2, 0.0, 100.0),
                Transform::new(Vec3::new(101.0, 100.0, 0.0), 0, 0),
            ))
            .id();

        let lock_res =
            attempt_lockpick_with_rolls(&mut world, player, lockpick_entity, door, 0.0, 0.9)
                .expect("修補產出之開鎖器應可正常解鎖門扇");

        assert!(matches!(
            lock_res,
            crate::core::ecs::systems::skill::lockpicking::LockpickOutcome::Unlocked { .. }
        ));
    }

    #[test]
    fn craft_harvest_tools_and_components_with_material_inheritance() {
        let (mut world, player) = setup_tinker_world();
        give_tinker_tools(&mut world, player, 10);
        give_ingots(&mut world, player, OreType::DullCopper, 16);
        give_ingots(&mut world, player, OreType::Iron, 4);
        give_boards(&mut world, player, 4);
        give_star_sapphire(&mut world, player, 1);

        // 1. 產出 Dull Copper 礦鎬（material_index = 1）
        let pickaxe_res =
            attempt_tinker_craft(&mut world, player, "pickaxe", 1, CraftRoll::new(0.0, 0.0))
                .expect("應可製作暗銅礦鎬");
        let pickaxe_entity = pickaxe_res.spawned_entity.expect("應產出礦鎬實體");
        let pickaxe_item = world.get::<Item>(pickaxe_entity).expect("礦鎬應存在");
        assert!(is_mining_tool_item_id(pickaxe_item.item_id));
        assert_eq!(pickaxe_item.color, OreType::DullCopper.hue());
        assert_eq!(pickaxe_item.quality, 1, "exceptional_roll=0.0 應為高品質");

        // 2. 產出礦鏟（material_index = 1）
        let shovel_res =
            attempt_tinker_craft(&mut world, player, "shovel", 1, CraftRoll::new(0.0, 0.9))
                .expect("應可製作礦鏟");
        let shovel_item = world
            .get::<Item>(shovel_res.spawned_entity.expect("應產出礦鏟"))
            .expect("礦鏟應存在");
        assert!(is_mining_tool_item_id(shovel_item.item_id));

        // 3. 產出伐木斧（material_index = 0 鐵錠）
        let hatchet_res =
            attempt_tinker_craft(&mut world, player, "hatchet", 0, CraftRoll::new(0.0, 0.9))
                .expect("應可製作伐木斧");
        let hatchet_item = world
            .get::<Item>(hatchet_res.spawned_entity.expect("應產出伐木斧"))
            .expect("伐木斧應存在");
        assert!(is_axe_item_id(hatchet_item.item_id));

        // 4. 產出木料＋礦錠複合機械組件 clockwork_assembly
        let cw_res = attempt_tinker_craft(
            &mut world,
            player,
            "clockwork_assembly",
            1,
            CraftRoll::new(0.0, 0.9),
        )
        .expect("應可製作發條機械組件");
        assert!(cw_res.spawned_entity.is_some());
        assert_eq!(count_backpack_material(&mut world, player, "board"), 2);

        // 5. 產出珠寶 star_sapphire_ring
        let ring_res = attempt_tinker_craft(
            &mut world,
            player,
            "star_sapphire_ring",
            1,
            CraftRoll::new(0.0, 0.9),
        )
        .expect("應可製作星辰藍寶石戒");
        assert!(ring_res.spawned_entity.is_some());
        assert_eq!(
            count_backpack_material(&mut world, player, "star_sapphire"),
            0
        );
    }

    #[test]
    fn craft_failure_retains_partial_materials_and_wears_tool() {
        let (mut world, player) = setup_tinker_world();
        let tool = give_tinker_tools(&mut world, player, 1);
        give_ingots(&mut world, player, OreType::Iron, 4);

        let res =
            attempt_tinker_craft(&mut world, player, "pickaxe", 0, CraftRoll::new(0.99, 0.99))
                .expect("失敗嘗試應回傳 Failed Outcome");

        assert!(matches!(res.outcome, CraftOutcome::Failed { .. }));
        assert!(res.spawned_entity.is_none());
        assert!(res.tool_broken, "最後 1 點耐久消耗後應損毀");
        // pickaxe 需 4 鐵錠，failure_retain_ratio = 0.5 -> 保留 2、消耗 2 -> 剩 2
        assert_eq!(count_backpack_material(&mut world, player, "iron_ingot"), 2);
        assert!(world.get::<Item>(tool).is_none(), "損毀的工具應被移除");
    }

    #[test]
    fn vendor_spawned_carpentry_and_tinker_tools_are_usable() {
        let (mut world, player) = setup_tinker_world();

        let saw = Item {
            item_id: 0x1028,
            name: "item_0x1028".to_string(),
            durability: 100,
            max_durability: 100,
            ..Item::default()
        };
        assert!(crate::core::ecs::systems::carpentry::is_carpentry_tool_item_id(saw.item_id));
        assert!(saw.durability > 0);
        let saw_entity = give_backpack_item(&mut world, player, saw);
        assert_eq!(
            crate::core::ecs::systems::carpentry::find_usable_carpentry_tool(&mut world, player),
            Some(saw_entity),
            "商店顯式設定耐久的木工鋸應可被木工系統判定為可用工具"
        );

        let tinker = Item {
            item_id: ITEM_ID_TINKER_TOOLS_ALT,
            name: "item_0x1EBC".to_string(),
            durability: 100,
            max_durability: 100,
            ..Item::default()
        };
        assert!(is_tinker_tools_item_id(tinker.item_id));
        assert!(tinker.durability > 0);
        let tinker_entity = give_backpack_item(&mut world, player, tinker);
        assert_eq!(
            find_usable_tinker_tools(&mut world, player),
            Some(tinker_entity),
            "商店顯式設定耐久的修補工具應可被修補系統判定為可用工具"
        );
    }

    #[test]
    fn zero_max_durability_tool_is_not_broken_on_wear() {
        let (mut world, player) = setup_tinker_world();
        let mut legacy_tool = Item::new(ITEM_ID_TINKER_TOOLS, "Legacy Tinker's Tools");
        legacy_tool.durability = 0;
        legacy_tool.max_durability = 0;
        assert!(
            !legacy_tool.is_broken(),
            "max_durability=0 且 durability=0 的工具 is_broken() 應為 false"
        );

        let tool_entity = give_backpack_item(&mut world, player, legacy_tool);
        let broken = apply_tinker_tool_wear(&mut world, player, tool_entity, 1);
        assert!(!broken, "無最大耐久上限的工具首次 wear 不應判壞刪除");
        assert!(
            world.get::<Item>(tool_entity).is_some(),
            "無最大耐久上限的工具應保留於背包中"
        );
    }

    #[test]
    fn sa04b_gargish_jewelry_specs_and_crafting_succeed() {
        let expected = [
            ("gargish_necklace", 0x4210_u16, "Gargish Necklace"),
            ("gargish_bracelet", 0x4211_u16, "Gargish Bracelet"),
            ("gargish_ring", 0x4212_u16, "Gargish Ring"),
            ("gargish_earrings", 0x4213_u16, "Gargish Earrings"),
        ];

        for (key, item_id, display_name) in expected {
            let spec = tinkering_item_spec(key)
                .unwrap_or_else(|| panic!("應可查詢石像鬼飾品規格: {key}"));
            assert_eq!(spec.item_id, item_id);
            assert_eq!(spec.display_name, display_name);
            assert!(!spec.stackable);
            assert_eq!(spec.unit_weight, 1);
            assert_eq!(spec.default_durability, 40);
        }

        let (mut world, player) = setup_tinker_world();
        give_tinker_tools(&mut world, player, 50);
        give_ingots(&mut world, player, OreType::Iron, 8);

        for (key, expected_item_id, _) in expected {
            let result =
                attempt_tinker_craft(&mut world, player, key, 0, CraftRoll::new(0.0, 0.9))
                    .unwrap_or_else(|e| panic!("製作 {key} 不應失敗: {e}"));
            assert!(matches!(result.outcome, CraftOutcome::Success { .. }));
            let crafted_entity = result.spawned_entity.expect("應產出石像鬼飾品實體");
            let item = world
                .get::<Item>(crafted_entity)
                .expect("產出實體應具備 Item 組件");
            assert_eq!(item.item_id, expected_item_id);
        }

        assert_eq!(count_backpack_material(&mut world, player, "iron_ingot"), 0);
    }

    #[test]
    fn sa08_gargish_weapons_specs_and_weapon_stats_succeed() {
        assert!(
            tinkering_item_spec("unknown_tinkering_weapon_key").is_none(),
            "未知 key 應回傳 None"
        );

        let ring_spec = tinkering_item_spec("gargish_ring").expect("gargish_ring 應存在");
        assert!(!ring_spec.is_weapon);
        assert_eq!(ring_spec.weapon_type, None);

        let expected = [
            (
                "gargish_butcher_knife",
                ITEM_ID_GARGISH_BUTCHER_KNIFE,
                "Gargish Butcher Knife",
                1_u16,
                40_u16,
                5_u16,
                11_u16,
            ),
            (
                "gargish_cleaver",
                ITEM_ID_GARGISH_CLEAVER,
                "Gargish Cleaver",
                2_u16,
                45_u16,
                6_u16,
                12_u16,
            ),
        ];

        for (key, item_id, display_name, weight, durability, min_dmg, max_dmg) in expected {
            let spec = tinkering_item_spec(key)
                .unwrap_or_else(|| panic!("應可查詢石像鬼武器規格: {key}"));
            assert_eq!(spec.item_id, item_id);
            assert_eq!(spec.display_name, display_name);
            assert!(!spec.stackable);
            assert_eq!(spec.unit_weight, weight);
            assert_eq!(spec.default_durability, durability);
            assert!(spec.is_weapon);
            assert_eq!(spec.weapon_type, Some(WeaponType::Dagger));
            assert_eq!(spec.min_damage, min_dmg);
            assert_eq!(spec.max_damage, max_dmg);
        }

        let (mut world, player) = setup_tinker_world();
        give_tinker_tools(&mut world, player, 50);
        give_ingots(&mut world, player, OreType::Iron, 7);

        for (key, expected_item_id, _, _, _, min_dmg, max_dmg) in expected {
            let result =
                attempt_tinker_craft(&mut world, player, key, 0, CraftRoll::new(0.0, 0.9))
                    .unwrap_or_else(|e| panic!("製作 {key} 不應失敗: {e}"));
            assert!(matches!(result.outcome, CraftOutcome::Success { .. }));
            let crafted_entity = result.spawned_entity.expect("應產出石像鬼武器實體");
            let item = world
                .get::<Item>(crafted_entity)
                .expect("產出實體應具備 Item 組件");
            assert_eq!(item.item_id, expected_item_id);

            let ws = world
                .get::<WeaponStats>(crafted_entity)
                .expect("細工武器產出物應插入 WeaponStats 組件");
            assert_eq!(ws.weapon_type, WeaponType::Dagger);
            assert_eq!(ws.min_damage, min_dmg);
            assert_eq!(ws.max_damage, max_dmg);
            assert_eq!(ws.range, 1);
        }

        let non_weapon = attempt_tinker_craft(
            &mut world,
            player,
            "gargish_ring",
            0,
            CraftRoll::new(0.0, 0.9),
        )
        .expect("製作 gargish_ring 不應失敗");
        let ring_entity = non_weapon.spawned_entity.expect("應產出 gargish_ring 實體");
        assert!(
            world.get::<WeaponStats>(ring_entity).is_none(),
            "非武器產出物不應插入 WeaponStats"
        );
        assert_eq!(count_backpack_material(&mut world, player, "iron_ingot"), 0);
    }
}
