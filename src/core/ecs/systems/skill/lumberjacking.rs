//! 伐木（Lumberjacking）樹木目標判定、資源再生與原木產出系統（`T-03-25`）
//!
//! 職責：
//! - 雙擊斧類工具時驗證玩家狀態與工具持有，並透過 `0x6C` 目標游標（[`crate::core::target_cursor`]）選取目標。
//! - 驗證目標為合法樹木（靜態地圖樹木 [`is_tree_tile`] 或 [`SpawnedResourceNode`] 樹木資源點）、玩家距離與狀態合法。
//! - 依 [`SkillId::Lumberjacking`] 進行技能檢定、扣減資源點剩餘量並將對應原木放入玩家背包（同步 `AddToContainer` 封包）。
//! - 追蹤資源耗盡狀態：靜態樹木透過 [`HarvestBank`] 註冊再生計時器，實體資源點透過 `Item.amount == 0` 交由 [`spawner_tick_system`] 排程重生。
//!
//! # `[待確認規格]` 標註項目
//! - 斧類工具白名單：[`AXE_ITEM_IDS`] 涵蓋標準 UO 斧類圖形 ID（`0x0F43..=0x0F4C`、`0x13FA..=0x13FB`、`0x1442..=0x1443`）。
//! - 最大伐木距離：[`DEFAULT_LUMBERJACK_REACH`]（`2` 格，Chebyshev 地磚距離）。
//! - 成功率公式：沿用 [`LumberjackingSkill::calculate_lumberjacking_success`]（預設樹種難度 `DEFAULT_TREE_DIFFICULTY = 0.0`）。
//! - 產出數量公式：`base_yield + floor(skill_value / yield_per_skill_step)`（預設 `1 + floor(skill / 50.0)`）。
//! - 木材種類分佈：7 種原木階級（Regular、Oak、Ash、Yew、Heartwood、Bloodwood、Frostwood）依技能門檻隨機抽選。
//! - 再生週期：靜態樹木預設沿用 [`HarvestBank`] 10～20 分鐘（`600..=1200` 秒）區塊冷卻，可透過 [`LumberjackingConfig::respawn_duration_secs`] 覆寫。

use std::time::{Duration, Instant};

use bevy_ecs::prelude::*;
use rand::Rng;
use tracing::{debug, info};

use crate::core::asset_manager::SharedAssetManager;
use crate::core::ecs::components::{Item, Player, Transform};
use crate::core::ecs::systems::harvest::{
    DEFAULT_HARVEST_RANGE, HarvestBank, HarvestKind, is_tree_item_id, is_tree_tile,
};
use crate::core::ecs::systems::inventory::{Container, Inventory};
use crate::core::ecs::systems::item::InContainer;
use crate::core::ecs::systems::skill::implementations::crafting_skills::LumberjackingSkill;
use crate::core::ecs::systems::skill::skill_learning::build_send_skills_packet;
use crate::core::ecs::systems::skill::{SkillId, SkillSet};
use crate::core::ecs::systems::spawner::SpawnedResourceNode;
use crate::core::ecs::systems::world_objects::send_sys_message;
use crate::core::entity_mapping::EntityMappingManager;
use crate::core::item_network::{
    ItemLocation, PlayerEquipment, allocate_item_serial, backpack_serial,
};
use crate::core::network_bridge::{
    EcsNetworkBridge, EcsToNetEvent, SessionId, SessionLink, action_denial_reason,
};
use crate::core::target_cursor::{
    TargetCursorFlag, TargetCursorType, TargetSelection, send_target_cursor_in_world,
};
use crate::network::codec::{ContainerItemInfo, UoPacket};

/// `[待確認規格]` UO 標準原木（Log）圖形 ID
pub const ITEM_ID_LOG: u16 = 0x1BDD;

/// `[待確認規格]` UO 斧類工具圖形 ID 白名單
pub const AXE_ITEM_IDS: &[u16] = &[
    0x0F43, // Hatchet
    0x0F44, // Hatchet (alt)
    0x0F45, // Executioner's Axe
    0x0F46, // Executioner's Axe (alt)
    0x0F47, // Battle Axe
    0x0F48, // Battle Axe (alt)
    0x0F49, // Axe
    0x0F4A, // Axe (alt)
    0x0F4B, // Double Axe
    0x0F4C, // Double Axe (alt)
    0x13FA, // Large Battle Axe (alt)
    0x13FB, // Large Battle Axe
    0x1442, // Two Handed Axe (alt)
    0x1443, // Two Handed Axe
];

/// `[待確認規格]` 伐木最大互動距離（Chebyshev 地磚距離）
pub const DEFAULT_LUMBERJACK_REACH: i32 = DEFAULT_HARVEST_RANGE;

/// `[待確認規格]` 伐木預設樹種難度參數
pub const DEFAULT_TREE_DIFFICULTY: f32 = 0.0;

/// `[待確認規格]` 伐木基礎產出數量
pub const DEFAULT_BASE_LOG_YIELD: u32 = 1;

/// `[待確認規格]` 伐木每增加一點產出的技能級距
pub const DEFAULT_YIELD_SKILL_STEP: f32 = 50.0;

/// `[待確認規格]` 單根原木單位重量
pub const DEFAULT_LOG_UNIT_WEIGHT: u16 = 2;

/// `[待確認規格]` 每次伐木嘗試之基礎技能成長量
pub const DEFAULT_LUMBERJACK_SKILL_GAIN: f32 = 0.1;

/// `[待確認規格]` 伐木音效 ID
pub const LUMBERJACK_CHOP_SOUND: u16 = 0x013E;

/// `[待確認規格]` 木材階級識別
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WoodTier {
    Regular,
    Oak,
    Ash,
    Yew,
    Heartwood,
    Bloodwood,
    Frostwood,
}

/// `[待確認規格]` 單一木材種類設定（門檻、色澤 Hue、顯示名稱）
#[derive(Debug, Clone, PartialEq)]
pub struct WoodTierSpec {
    pub tier: WoodTier,
    pub name: &'static str,
    pub required_skill: f32,
    pub hue: u16,
    pub weight: u32,
}

/// `[待確認規格]` 伐木系統可設定參數資源
#[derive(Resource, Debug, Clone)]
pub struct LumberjackingConfig {
    /// `[待確認規格]` 最大伐木距離（Chebyshev 格數）
    pub max_reach: i32,
    /// `[待確認規格]` 預設樹種難度
    pub default_tree_difficulty: f32,
    /// `[待確認規格]` 基礎產出原木數量
    pub base_yield: u32,
    /// `[待確認規格]` 技能每滿此數值額外產出 1 根原木
    pub yield_per_skill_step: f32,
    /// `[待確認規格]` 單根原木重量
    pub log_unit_weight: u16,
    /// `[待確認規格]` 成功伐木消耗的工具耐久度
    pub tool_wear_on_success: u16,
    /// `[待確認規格]` 伐木失敗消耗的工具耐久度
    pub tool_wear_on_fail: u16,
    /// `[待確認規格]` 每次嘗試之技能成長量
    pub skill_gain_amount: f32,
    /// `[待確認規格]` 技能成長上限
    pub max_skill_cap: f32,
    /// `[待確認規格]` 若設定則覆寫新初始化 `HarvestBank` 區塊之再生秒數（受 `HarvestBank` 上下限約束）
    pub respawn_duration_secs: Option<u64>,
    /// `[待確認規格]` 木材種類分佈與門檻清單
    pub wood_tiers: Vec<WoodTierSpec>,
}

impl Default for LumberjackingConfig {
    fn default() -> Self {
        Self {
            max_reach: DEFAULT_LUMBERJACK_REACH,
            default_tree_difficulty: DEFAULT_TREE_DIFFICULTY,
            base_yield: DEFAULT_BASE_LOG_YIELD,
            yield_per_skill_step: DEFAULT_YIELD_SKILL_STEP,
            log_unit_weight: DEFAULT_LOG_UNIT_WEIGHT,
            tool_wear_on_success: 1,
            tool_wear_on_fail: 0,
            skill_gain_amount: DEFAULT_LUMBERJACK_SKILL_GAIN,
            max_skill_cap: 100.0,
            respawn_duration_secs: None,
            wood_tiers: default_wood_tiers(),
        }
    }
}

/// `[待確認規格]` 預設 7 種木材分佈表
pub fn default_wood_tiers() -> Vec<WoodTierSpec> {
    vec![
        WoodTierSpec {
            tier: WoodTier::Regular,
            name: "Regular Log",
            required_skill: 0.0,
            hue: 0,
            weight: 60,
        },
        WoodTierSpec {
            tier: WoodTier::Oak,
            name: "Oak Log",
            required_skill: 65.0,
            hue: 0x07DA,
            weight: 20,
        },
        WoodTierSpec {
            tier: WoodTier::Ash,
            name: "Ash Log",
            required_skill: 80.0,
            hue: 0x04A7,
            weight: 10,
        },
        WoodTierSpec {
            tier: WoodTier::Yew,
            name: "Yew Log",
            required_skill: 95.0,
            hue: 0x04A8,
            weight: 5,
        },
        WoodTierSpec {
            tier: WoodTier::Heartwood,
            name: "Heartwood Log",
            required_skill: 100.0,
            hue: 0x04A9,
            weight: 2,
        },
        WoodTierSpec {
            tier: WoodTier::Bloodwood,
            name: "Bloodwood Log",
            required_skill: 100.0,
            hue: 0x04AA,
            weight: 2,
        },
        WoodTierSpec {
            tier: WoodTier::Frostwood,
            name: "Frostwood Log",
            required_skill: 100.0,
            hue: 0x047F,
            weight: 1,
        },
    ]
}

/// 判斷物品圖形 ID 是否為斧類工具
pub fn is_axe_item_id(item_id: u16) -> bool {
    AXE_ITEM_IDS.contains(&item_id)
}

/// 伐木目標類型（支援靜態地圖樹木格點與 ECS 樹木資源點實體）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LumberjackTarget {
    /// 靜態地圖樹木座標
    Location {
        map_id: u8,
        x: i32,
        y: i32,
        z: i16,
        graphic: u16,
    },
    /// ECS 樹木資源點實體（例如 [`SpawnedResourceNode`]）
    Entity(Entity),
}

/// 伐木請求失敗原因
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LumberjackError {
    PlayerMissing,
    InvalidPlayerState(&'static str),
    MissingAxe,
    AxeBroken,
    OutOfRange { distance: i32, max_range: i32 },
    InvalidTarget,
    TileOutOfBounds,
    NotATree,
    ResourceDepleted { cooldown_secs: u64 },
    BackpackUnavailable,
    BackpackFull,
    CursorDispatchFailed(String),
}

/// 伐木檢定結果
#[derive(Debug, Clone, PartialEq)]
pub enum LumberjackOutcome {
    Success {
        wood_tier: WoodTier,
        hue: u16,
        log_entity: Entity,
        amount: u16,
        remaining_in_node: u32,
        depleted: bool,
        cooldown_secs: u64,
        tool_durability_left: u16,
        tool_broken: bool,
        skill_gained: bool,
    },
    Failed {
        chance: f32,
        tool_durability_left: u16,
        tool_broken: bool,
        skill_gained: bool,
    },
}

/// 雙擊／使用斧類工具：檢核玩家狀態與斧頭持有後，下發 `0x6C` 目標游標等待選取樹木目標。
pub fn begin_lumberjacking(
    world: &mut World,
    player: Entity,
    axe_entity: Entity,
) -> Result<u32, LumberjackError> {
    if world.get_entity(player).is_err() {
        return Err(LumberjackError::PlayerMissing);
    }

    let session_id = player_session_id(world, player);
    if let Some(reason) = action_denial_reason(world, player) {
        notify_session(world, session_id, reason);
        return Err(LumberjackError::InvalidPlayerState(reason));
    }

    if !player_holds_axe(world, player, axe_entity) {
        notify_session(world, session_id, "你必須持有斧類工具才能伐木。");
        return Err(LumberjackError::MissingAxe);
    }

    if world.get::<Item>(axe_entity).is_some_and(Item::is_broken) {
        notify_session(world, session_id, "這把斧頭已經損壞，無法繼續使用。");
        return Err(LumberjackError::AxeBroken);
    }

    let sid = session_id
        .ok_or_else(|| LumberjackError::CursorDispatchFailed("玩家會話不可用".to_string()))?;
    let player_serial = player_serial_of(world, player, sid)
        .ok_or_else(|| LumberjackError::CursorDispatchFailed("找不到玩家序列號".to_string()))?;

    let cursor_id = send_target_cursor_in_world(
        world,
        sid,
        player_serial,
        TargetCursorType::Location,
        TargetCursorFlag::Neutral,
        Box::new(move |world, response| {
            let sid_now =
                player_session_id(world, player).unwrap_or(SessionId(response.session_id));
            match response.selection {
                TargetSelection::Cancelled => {
                    debug!("🪓 玩家 {:?} 取消伐木目標選取", player);
                }
                TargetSelection::Location { x, y, z, graphic } => {
                    let map_id = world.get::<Transform>(player).map_or(0, |t| t.map_id);
                    let target = LumberjackTarget::Location {
                        map_id,
                        x: i32::from(x),
                        y: i32::from(y),
                        z,
                        graphic,
                    };
                    if let Err(err) = attempt_lumberjack(world, player, axe_entity, target) {
                        debug!(
                            "🪓 伐木目標請求被安全拒絕：player={:?} axe={:?} err={:?}",
                            player, axe_entity, err
                        );
                    }
                }
                TargetSelection::Entity { serial, .. } => {
                    let Some(target_entity) = world
                        .get_resource::<EntityMappingManager>()
                        .and_then(|m| m.get_entity(serial))
                    else {
                        send_sys_message(world, sid_now, "目標已不存在。");
                        return;
                    };
                    if let Err(err) = attempt_lumberjack(
                        world,
                        player,
                        axe_entity,
                        LumberjackTarget::Entity(target_entity),
                    ) {
                        debug!(
                            "🪓 伐木實體目標請求被安全拒絕：player={:?} target={:?} err={:?}",
                            player, target_entity, err
                        );
                    }
                }
            }
        }),
    )
    .map_err(|err| LumberjackError::CursorDispatchFailed(err.to_string()))?;

    send_sys_message(world, sid, "請選擇要砍伐的樹木。");
    Ok(cursor_id)
}

/// 執行一次隨機伐木檢定
pub fn attempt_lumberjack(
    world: &mut World,
    player: Entity,
    axe_entity: Entity,
    target: LumberjackTarget,
) -> Result<LumberjackOutcome, LumberjackError> {
    let mut rng = rand::thread_rng();
    let success_roll: f32 = rng.gen_range(0.0..1.0);
    let tier_roll: f32 = rng.gen_range(0.0..1.0);
    attempt_lumberjack_with_rolls(
        world,
        player,
        axe_entity,
        target,
        success_roll,
        tier_roll,
        Instant::now(),
    )
}

/// 執行伐木檢定（由呼叫端提供 `success_roll`、`tier_roll` ∈ `[0.0, 1.0)` 與 `now`，便於決定性測試）
pub fn attempt_lumberjack_with_rolls(
    world: &mut World,
    player: Entity,
    axe_entity: Entity,
    target: LumberjackTarget,
    success_roll: f32,
    tier_roll: f32,
    now: Instant,
) -> Result<LumberjackOutcome, LumberjackError> {
    if world.get_entity(player).is_err() {
        return Err(LumberjackError::PlayerMissing);
    }

    let session_id = player_session_id(world, player);
    if let Some(reason) = action_denial_reason(world, player) {
        notify_session(world, session_id, reason);
        return Err(LumberjackError::InvalidPlayerState(reason));
    }

    if !player_holds_axe(world, player, axe_entity) {
        notify_session(world, session_id, "你必須持有斧類工具才能伐木。");
        return Err(LumberjackError::MissingAxe);
    }

    if world.get::<Item>(axe_entity).is_some_and(Item::is_broken) {
        notify_session(world, session_id, "這把斧頭已經損壞，無法繼續使用。");
        return Err(LumberjackError::AxeBroken);
    }

    let Some(player_tf) = world.get::<Transform>(player).cloned() else {
        return Err(LumberjackError::InvalidTarget);
    };
    let (px, py) = (
        player_tf.position.x.round() as i32,
        player_tf.position.y.round() as i32,
    );

    let config = world
        .get_resource::<LumberjackingConfig>()
        .cloned()
        .unwrap_or_default();

    let resolved = resolve_and_validate_target(
        world,
        session_id,
        player_tf.map_id,
        px,
        py,
        target,
        &config,
        now,
    )?;

    let skill_value = world
        .get::<SkillSet>(player)
        .map_or(0.0, |skills| skills.get_skill_value(SkillId::Lumberjacking));
    let chance = LumberjackingSkill::calculate_lumberjacking_success(
        skill_value,
        config.default_tree_difficulty,
    )
    .clamp(0.0, 1.0);

    if success_roll >= chance {
        let (tool_durability_left, tool_broken) =
            apply_tool_wear(world, axe_entity, config.tool_wear_on_fail);
        let skill_gained = try_gain_lumberjack_skill(
            world,
            player,
            session_id,
            skill_value,
            config.max_skill_cap,
            config.skill_gain_amount,
        );
        notify_session(world, session_id, "你砍了半天，但沒有取得任何可用的原木。");
        return Ok(LumberjackOutcome::Failed {
            chance,
            tool_durability_left,
            tool_broken,
            skill_gained,
        });
    }

    let yield_u32 = compute_yield_amount(skill_value, &config);
    let amount_u16 = u16::try_from(yield_u32).unwrap_or(u16::MAX).max(1);
    let tier_spec = select_wood_tier(skill_value, tier_roll, &config.wood_tiers);
    let total_weight = u32::from(amount_u16)
        .saturating_mul(u32::from(config.log_unit_weight.max(1)))
        .min(u32::from(u16::MAX)) as u16;

    // 扣減資源前先檢查背包是否可容納，避免資源白白流失
    let Some(inv) = world.get::<Inventory>(player) else {
        notify_session(world, session_id, "找不到玩家背包，無法存放原木。");
        return Err(LumberjackError::BackpackUnavailable);
    };
    if !inv.can_add_item(total_weight) {
        notify_session(
            world,
            session_id,
            "你的背包已滿或負重不足，無法放入更多原木。",
        );
        return Err(LumberjackError::BackpackFull);
    }

    // 扣減目標資源並註冊／推進再生冷卻
    let (remaining_in_node, depleted, cooldown_secs) =
        consume_tree_resource(world, session_id, &resolved, &config, now)?;

    let log_entity = add_logs_to_backpack(
        world,
        player,
        session_id,
        &tier_spec,
        amount_u16,
        total_weight,
    )?;

    let (tool_durability_left, tool_broken) =
        apply_tool_wear(world, axe_entity, config.tool_wear_on_success);
    let skill_gained = try_gain_lumberjack_skill(
        world,
        player,
        session_id,
        skill_value,
        config.max_skill_cap,
        config.skill_gain_amount,
    );

    play_chop_sound(world, session_id, resolved.x, resolved.y, resolved.z);
    if depleted {
        notify_session(
            world,
            session_id,
            &format!(
                "你砍下了 {} 根 {} 放入背包，此處木材已耗盡。",
                amount_u16, tier_spec.name
            ),
        );
    } else {
        notify_session(
            world,
            session_id,
            &format!("你砍下了 {} 根 {} 放入背包。", amount_u16, tier_spec.name),
        );
    }

    info!(
        "🪓 伐木成功：player={:?} wood={} x{} remaining={} depleted={}",
        player, tier_spec.name, amount_u16, remaining_in_node, depleted
    );

    Ok(LumberjackOutcome::Success {
        wood_tier: tier_spec.tier,
        hue: tier_spec.hue,
        log_entity,
        amount: amount_u16,
        remaining_in_node,
        depleted,
        cooldown_secs,
        tool_durability_left,
        tool_broken,
        skill_gained,
    })
}

#[derive(Debug, Clone, Copy)]
enum ResolvedTreeKind {
    StaticTile { map_id: u8 },
    ResourceEntity(Entity),
}

#[derive(Debug, Clone, Copy)]
struct ResolvedTreeTarget {
    kind: ResolvedTreeKind,
    x: i32,
    y: i32,
    z: i16,
}

#[allow(clippy::too_many_arguments)]
fn resolve_and_validate_target(
    world: &mut World,
    session_id: Option<SessionId>,
    player_map_id: u8,
    px: i32,
    py: i32,
    target: LumberjackTarget,
    config: &LumberjackingConfig,
    now: Instant,
) -> Result<ResolvedTreeTarget, LumberjackError> {
    let max_range = config.max_reach.max(0);
    match target {
        LumberjackTarget::Location {
            map_id,
            x,
            y,
            z,
            graphic: _,
        } => {
            if map_id != player_map_id {
                notify_session(world, session_id, "目標不在同一張地圖上。");
                return Err(LumberjackError::InvalidTarget);
            }
            let distance = (px - x).abs().max((py - y).abs());
            if distance > max_range {
                notify_session(world, session_id, "距離樹木太遠，請靠近後再砍伐。");
                return Err(LumberjackError::OutOfRange {
                    distance,
                    max_range,
                });
            }

            let in_harvest_catalog = match (u16::try_from(x), u16::try_from(y)) {
                (Ok(ux), Ok(uy)) => world
                    .get_resource::<crate::core::world_facet_loader::WorldHarvestCatalog>()
                    .is_some_and(|catalog| catalog.is_lumber_coord(map_id, ux, uy)),
                _ => false,
            };

            if !in_harvest_catalog {
                let column = world
                    .get_resource::<SharedAssetManager>()
                    .and_then(|assets| assets.0.query_tile(map_id, x, y));
                let Some(column) = column else {
                    notify_session(world, session_id, "無法砍伐該位置。");
                    return Err(LumberjackError::TileOutOfBounds);
                };
                if !is_tree_tile(&column) {
                    notify_session(world, session_id, "這不是可砍伐的樹木。");
                    return Err(LumberjackError::NotATree);
                }
            }

            // 檢查區塊資源池是否已處於耗盡冷卻中
            ensure_harvest_bank_initialized(world, map_id, x, y, config);
            let remaining = world
                .get_resource_mut::<HarvestBank>()
                .map_or(0, |mut bank| {
                    bank.remaining_at(map_id, x, y, HarvestKind::Wood, now)
                });
            if remaining == 0 {
                let outcome = world.get_resource_mut::<HarvestBank>().map(|mut bank| {
                    bank.consume_at_with_now(map_id, x, y, HarvestKind::Wood, 1, now)
                });
                let cooldown_secs = outcome.as_ref().map_or(0, |o| o.cooldown_secs);
                if let Some(o) = outcome {
                    notify_session(world, session_id, &o.message);
                }
                return Err(LumberjackError::ResourceDepleted { cooldown_secs });
            }

            Ok(ResolvedTreeTarget {
                kind: ResolvedTreeKind::StaticTile { map_id },
                x,
                y,
                z,
            })
        }
        LumberjackTarget::Entity(entity) => {
            if world.get_entity(entity).is_err() {
                notify_session(world, session_id, "目標已不存在。");
                return Err(LumberjackError::InvalidTarget);
            }

            let Some(item) = world.get::<Item>(entity).cloned() else {
                notify_session(world, session_id, "這不是可砍伐的樹木。");
                return Err(LumberjackError::NotATree);
            };

            let is_wood_node = world
                .get::<SpawnedResourceNode>(entity)
                .is_some_and(|node| is_wood_resource_kind(node.resource_kind.as_deref()));
            if !(is_wood_node || is_tree_item_id(item.item_id)) {
                notify_session(world, session_id, "這不是可砍伐的樹木。");
                return Err(LumberjackError::NotATree);
            }

            let Some(tf) = world.get::<Transform>(entity).cloned() else {
                notify_session(world, session_id, "目標位置不明。");
                return Err(LumberjackError::InvalidTarget);
            };
            if tf.map_id != player_map_id {
                notify_session(world, session_id, "目標不在同一張地圖上。");
                return Err(LumberjackError::InvalidTarget);
            }
            let tx = tf.position.x.round() as i32;
            let ty = tf.position.y.round() as i32;
            let tz = tf.position.z.round().clamp(-32768.0, 32767.0) as i16;
            let distance = (px - tx).abs().max((py - ty).abs());
            if distance > max_range {
                notify_session(world, session_id, "距離樹木太遠，請靠近後再砍伐。");
                return Err(LumberjackError::OutOfRange {
                    distance,
                    max_range,
                });
            }

            if item.amount == 0 {
                notify_session(world, session_id, "這棵樹的木材已採集殆盡，請等待再生。");
                return Err(LumberjackError::ResourceDepleted { cooldown_secs: 0 });
            }

            Ok(ResolvedTreeTarget {
                kind: ResolvedTreeKind::ResourceEntity(entity),
                x: tx,
                y: ty,
                z: tz,
            })
        }
    }
}

fn ensure_harvest_bank_initialized(
    world: &mut World,
    map_id: u8,
    x: i32,
    y: i32,
    config: &LumberjackingConfig,
) {
    if world.get_resource::<HarvestBank>().is_none() {
        world.insert_resource(HarvestBank::new());
    }
    if let Some(secs) = config.respawn_duration_secs {
        // 僅在尚未建立該區塊時設定自訂再生週期，避免重置既有剩餘量與冷卻
        let mut bank = world.resource_mut::<HarvestBank>();
        let key = crate::core::ecs::systems::harvest::HarvestBankKey::from_world_coords(
            map_id,
            x,
            y,
            HarvestKind::Wood,
        );
        // 若尚未追蹤該區塊，透過 configure_chunk 建立並套用設定的再生時間
        let prev_count = bank.tracked_chunk_count();
        let _ = bank.remaining_at(map_id, x, y, HarvestKind::Wood, Instant::now());
        if bank.tracked_chunk_count() > prev_count {
            bank.configure_chunk(
                key.map_id,
                x,
                y,
                HarvestKind::Wood,
                HarvestKind::Wood.default_capacity(),
                Duration::from_secs(secs),
            );
        }
    }
}

fn consume_tree_resource(
    world: &mut World,
    session_id: Option<SessionId>,
    resolved: &ResolvedTreeTarget,
    config: &LumberjackingConfig,
    now: Instant,
) -> Result<(u32, bool, u64), LumberjackError> {
    match resolved.kind {
        ResolvedTreeKind::StaticTile { map_id } => {
            ensure_harvest_bank_initialized(world, map_id, resolved.x, resolved.y, config);
            let outcome = world.resource_mut::<HarvestBank>().consume_at_with_now(
                map_id,
                resolved.x,
                resolved.y,
                HarvestKind::Wood,
                1,
                now,
            );
            if !outcome.ok {
                notify_session(world, session_id, &outcome.message);
                return Err(LumberjackError::ResourceDepleted {
                    cooldown_secs: outcome.cooldown_secs,
                });
            }
            Ok((outcome.remaining, outcome.depleted, outcome.cooldown_secs))
        }
        ResolvedTreeKind::ResourceEntity(entity) => {
            let Some(mut item) = world.get_mut::<Item>(entity) else {
                return Err(LumberjackError::InvalidTarget);
            };
            if item.amount == 0 {
                notify_session(world, session_id, "這棵樹的木材已採集殆盡，請等待再生。");
                return Err(LumberjackError::ResourceDepleted { cooldown_secs: 0 });
            }
            item.amount -= 1;
            let remaining = u32::from(item.amount);
            let depleted = remaining == 0;
            Ok((remaining, depleted, 0))
        }
    }
}

fn is_wood_resource_kind(raw: Option<&str>) -> bool {
    match raw {
        None => true,
        Some(kind) => matches!(
            kind.trim().to_ascii_lowercase().as_str(),
            "" | "wood" | "lumber" | "lumberjacking" | "tree"
        ),
    }
}

/// `[待確認規格]` 依伐木技能計算產出原木數量
pub fn compute_yield_amount(skill_value: f32, config: &LumberjackingConfig) -> u32 {
    let step = config.yield_per_skill_step.max(1.0);
    let bonus = (skill_value.max(0.0) / step).floor() as u32;
    config.base_yield.max(1).saturating_add(bonus)
}

/// `[待確認規格]` 依伐木技能與權重隨機骰值決定原木種類
pub fn select_wood_tier(skill_value: f32, tier_roll: f32, tiers: &[WoodTierSpec]) -> WoodTierSpec {
    let eligible: Vec<&WoodTierSpec> = tiers
        .iter()
        .filter(|spec| skill_value >= spec.required_skill)
        .collect();
    if eligible.is_empty() {
        return WoodTierSpec {
            tier: WoodTier::Regular,
            name: "Regular Log",
            required_skill: 0.0,
            hue: 0,
            weight: 1,
        };
    }

    let total_weight: u32 = eligible.iter().map(|s| s.weight.max(1)).sum();
    let clamped_roll = tier_roll.clamp(0.0, 0.999_999);
    let mut target = (clamped_roll * total_weight as f32).floor() as u32;
    for spec in &eligible {
        let w = spec.weight.max(1);
        if target < w {
            return (*spec).clone();
        }
        target -= w;
    }
    eligible[0].clone()
}

fn add_logs_to_backpack(
    world: &mut World,
    player: Entity,
    session_id: Option<SessionId>,
    tier: &WoodTierSpec,
    amount: u16,
    added_weight: u16,
) -> Result<Entity, LumberjackError> {
    // 優先嘗試堆疊至背包內既有的同色澤原木
    let existing_stack = find_stackable_log_in_backpack(world, player, tier.hue, amount);
    if let Some(stack_entity) = existing_stack {
        if let Some(mut item) = world.get_mut::<Item>(stack_entity) {
            item.amount = item.amount.saturating_add(amount);
            item.weight = item.weight.saturating_add(added_weight);
        }
        if let Some(mut inv) = world.get_mut::<Inventory>(player) {
            if inv.current_weight.checked_add(added_weight).is_none()
                || inv.current_weight + added_weight > inv.max_weight
            {
                return Err(LumberjackError::BackpackFull);
            }
            inv.current_weight += added_weight;
        }
        send_add_to_container_packet(world, player, session_id, stack_entity);
        return Ok(stack_entity);
    }

    let mut new_log = Item::new(ITEM_ID_LOG, tier.name);
    new_log.amount = amount;
    new_log.weight = added_weight;
    new_log.color = tier.hue;
    new_log.stackable = true;

    let entity = world
        .spawn((new_log, ItemLocation::Backpack { owner: player }))
        .id();

    if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>()
        && let Some(serial) = allocate_item_serial(&mapping)
    {
        let _ = mapping.register_entity_with_serial(entity, serial);
    }

    let added = world
        .get_mut::<Inventory>(player)
        .is_some_and(|mut inv| inv.add_item(entity, added_weight));
    if !added {
        if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
            mapping.unregister_entity(entity);
        }
        world.despawn(entity);
        return Err(LumberjackError::BackpackFull);
    }

    let bp_entity = world
        .get::<PlayerEquipment>(player)
        .and_then(|eq| eq.backpack_entity);
    if let Some(bp) = bp_entity
        && let Some(mut container) = world.get_mut::<Container>(bp)
    {
        container.items.push(entity);
    }

    send_add_to_container_packet(world, player, session_id, entity);
    Ok(entity)
}

fn find_stackable_log_in_backpack(
    world: &World,
    player: Entity,
    hue: u16,
    add_amount: u16,
) -> Option<Entity> {
    let inv = world.get::<Inventory>(player)?;
    for &item_entity in &inv.items {
        let Some(item) = world.get::<Item>(item_entity) else {
            continue;
        };
        if item.item_id == ITEM_ID_LOG
            && item.color == hue
            && item.stackable
            && item.amount.checked_add(add_amount).is_some()
        {
            return Some(item_entity);
        }
    }
    None
}

fn send_add_to_container_packet(
    world: &mut World,
    player: Entity,
    session_id: Option<SessionId>,
    item_entity: Entity,
) {
    let Some(sid) = session_id else {
        return;
    };
    let Some(serial) = world
        .get_resource::<EntityMappingManager>()
        .and_then(|m| m.get_serial(item_entity))
    else {
        return;
    };
    let Some(item) = world.get::<Item>(item_entity) else {
        return;
    };
    let player_serial = player_serial_of(world, player, sid).unwrap_or(0);
    let container_serial = world
        .get::<PlayerEquipment>(player)
        .map(|eq| eq.backpack_serial)
        .filter(|&s| s != 0)
        .unwrap_or_else(|| backpack_serial(player_serial));
    let index = world
        .get::<Inventory>(player)
        .map_or(0, |inv| inv.items.len().saturating_sub(1));

    let packet = UoPacket::AddToContainer(ContainerItemInfo {
        serial,
        item_id: item.item_id,
        amount: item.amount,
        x: (index % 8 * 20 + 20) as u16,
        y: (index / 8 * 20 + 20) as u16,
        container: container_serial,
        hue: item.color,
    });
    if let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>() {
        let _ = bridge.send_event(sid, EcsToNetEvent::SendPacket(packet));
    }
}

/// 檢查玩家是否持有有效斧類工具（背包、隨身容器、手部裝備或持有列表）
pub fn player_holds_axe(world: &World, player: Entity, axe_entity: Entity) -> bool {
    let Some(item) = world.get::<Item>(axe_entity) else {
        return false;
    };
    if !is_axe_item_id(item.item_id) || item.amount == 0 {
        return false;
    }

    if world
        .get::<Inventory>(player)
        .is_some_and(|inv| inv.contains(axe_entity))
    {
        return true;
    }

    if matches!(
        world.get::<ItemLocation>(axe_entity).copied(),
        Some(ItemLocation::Backpack { owner })
            | Some(ItemLocation::Carried { by: owner })
            | Some(ItemLocation::Equipped { owner, .. })
            if owner == player
    ) {
        return true;
    }

    if world
        .get::<PlayerEquipment>(player)
        .is_some_and(|eq| eq.layers.iter().any(|&(_, e)| e == axe_entity))
    {
        return true;
    }

    if let Some(root_bp) = world
        .get::<PlayerEquipment>(player)
        .and_then(|eq| eq.backpack_entity)
        && container_contains_recursive(world, root_bp, axe_entity)
    {
        return true;
    }

    false
}

fn container_contains_recursive(world: &World, root: Entity, target: Entity) -> bool {
    let mut stack = vec![root];
    let mut visited = vec![root];
    while let Some(current) = stack.pop() {
        let Some(container) = world.get::<Container>(current) else {
            continue;
        };
        for &child in &container.items {
            if child == target {
                return true;
            }
            if !visited.contains(&child) {
                visited.push(child);
                if world.get::<Container>(child).is_some() {
                    stack.push(child);
                }
            }
        }
        if world
            .get::<InContainer>(target)
            .is_some_and(|in_c| in_c.container == current)
        {
            return true;
        }
    }
    false
}

fn apply_tool_wear(world: &mut World, axe_entity: Entity, wear: u16) -> (u16, bool) {
    let Some(mut item) = world.get_mut::<Item>(axe_entity) else {
        return (0, true);
    };
    if wear > 0 {
        item.durability = item.durability.saturating_sub(wear);
    }
    (item.durability, item.is_broken())
}

fn try_gain_lumberjack_skill(
    world: &mut World,
    player: Entity,
    session_id: Option<SessionId>,
    current_skill: f32,
    max_skill: f32,
    gain_amount: f32,
) -> bool {
    if gain_amount <= 0.0 || current_skill >= max_skill {
        return false;
    }

    let gained = world
        .get_mut::<SkillSet>(player)
        .is_some_and(|mut skills| skills.gain_skill(SkillId::Lumberjacking, gain_amount));

    if gained
        && let Some(sid) = session_id
        && let Some(packet) = world.get::<SkillSet>(player).map(build_send_skills_packet)
        && let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>()
    {
        let _ = bridge.send_event(sid, EcsToNetEvent::SendPacket(packet));
    }

    gained
}

fn play_chop_sound(world: &mut World, session_id: Option<SessionId>, x: i32, y: i32, z: i16) {
    let Some(sid) = session_id else {
        return;
    };
    let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>() else {
        return;
    };
    let _ = bridge.send_event(
        sid,
        EcsToNetEvent::SendPacket(UoPacket::Sound {
            serial: 0,
            sound_id: LUMBERJACK_CHOP_SOUND,
            x: x.clamp(0, i32::from(u16::MAX)) as u16,
            y: y.clamp(0, i32::from(u16::MAX)) as u16,
            z: z.clamp(i16::from(i8::MIN), i16::from(i8::MAX)) as i8,
        }),
    );
}

fn player_session_id(world: &World, player: Entity) -> Option<SessionId> {
    world.get::<SessionLink>(player).map(|link| link.session_id)
}

fn player_serial_of(world: &World, player: Entity, session_id: SessionId) -> Option<u32> {
    world
        .get_resource::<EcsNetworkBridge>()
        .and_then(|bridge| bridge.session_entry(session_id))
        .and_then(|entry| entry.player_serial)
        .or_else(|| {
            world
                .get_resource::<EntityMappingManager>()
                .and_then(|m| m.get_serial(player))
        })
        .or_else(|| world.get::<Player>(player).map(|p| p.player_id))
}

fn notify_session(world: &mut World, session_id: Option<SessionId>, text: &str) {
    if let Some(sid) = session_id {
        send_sys_message(world, sid, text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    use glam::Vec3;
    use tokio::sync::mpsc;

    use crate::core::asset_manager::{
        AssetManager, LandTileSample, MemoryTerrain, StaticTileSample, tile_flags,
    };
    use crate::core::ecs::systems::combat::CombatStats;
    use crate::core::ecs::systems::harvest::MIN_RESPAWN_SECS;
    use crate::core::ecs::systems::skill::Skill;
    use crate::core::ecs::systems::spawner::{SpawnEntry, SpawnerComponent, spawner_tick_at};
    use crate::core::item_network::handle_use_item;
    use crate::core::network_bridge::create_network_bridge;
    use crate::core::target_cursor::{
        RawTargetResponse, TargetCursorRegistry, dispatch_target_response_in_world,
    };

    const TREE_X: i32 = 101;
    const TREE_Y: i32 = 100;
    const GRASS_X: i32 = 102;
    const GRASS_Y: i32 = 100;

    fn build_tree_column() -> crate::core::asset_manager::TileColumn {
        crate::core::asset_manager::TileColumn {
            land: LandTileSample {
                terrain_id: 0x0003,
                z: 0,
                flags: 0,
            },
            statics: vec![StaticTileSample {
                item_id: 0x0CCD,
                z: 0,
                height: 20,
                hue: 0,
                flags: tile_flags::IMPASSABLE,
            }],
        }
    }

    fn build_grass_column() -> crate::core::asset_manager::TileColumn {
        crate::core::asset_manager::TileColumn {
            land: LandTileSample {
                terrain_id: 0x0003,
                z: 0,
                flags: 0,
            },
            statics: vec![],
        }
    }

    fn setup_lumberjack_world(
        skill_level: f32,
    ) -> (
        World,
        Entity,
        Entity,
        SessionId,
        u32,
        mpsc::Receiver<EcsToNetEvent>,
    ) {
        let mut world = World::new();
        let terrain = MemoryTerrain::new()
            .with_flat_map(0, 512, 512, 0)
            .with_tile(0, TREE_X as u16, TREE_Y as u16, build_tree_column())
            .with_tile(0, GRASS_X as u16, GRASS_Y as u16, build_grass_column());
        let assets = AssetManager::from_memory_terrain(terrain);

        let (_sender, mut bridge) = create_network_bridge(16, 32);
        let (tx, rx) = mpsc::channel(32);
        let session_id = SessionId(77);
        let player_serial = 0x0001_0077;
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 2593);
        bridge.register_session(session_id, addr, tx);

        world.insert_resource(SharedAssetManager(assets));
        world.insert_resource(HarvestBank::new());
        world.insert_resource(TargetCursorRegistry::new());
        world.insert_resource(bridge);

        let mut mapping = EntityMappingManager::new();
        let bp_entity = world.spawn(Container::default()).id();
        let bp_serial = backpack_serial(player_serial);
        let _ = mapping.register_entity_with_serial(bp_entity, bp_serial);

        let mut skills = SkillSet::new();
        let mut lj = Skill::new(SkillId::Lumberjacking, "Lumberjacking");
        lj.value = skill_level;
        skills.add_skill(lj);

        let player = world
            .spawn((
                Player {
                    character_name: "Timber".to_string(),
                    player_id: player_serial,
                    hit_points: 100,
                    max_hit_points: 100,
                    ..Default::default()
                },
                Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
                CombatStats::default(),
                skills,
                Inventory::new(125, 400),
                PlayerEquipment {
                    backpack_entity: Some(bp_entity),
                    backpack_serial: bp_serial,
                    layers: Vec::new(),
                },
                SessionLink {
                    session_id,
                    player_serial,
                    persistent_entity_id: u64::from(player_serial),
                },
            ))
            .id();
        let _ = mapping.register_entity_with_serial(player, player_serial);

        world.resource_mut::<EcsNetworkBridge>().bind_player_entity(
            session_id,
            player,
            "lumberjack".to_string(),
            "Timber".to_string(),
            player_serial,
            u64::from(player_serial),
        );

        let mut axe = Item::new(0x0F43, "Hatchet");
        axe.durability = 20;
        axe.max_durability = 20;
        let axe_entity = world
            .spawn((axe, ItemLocation::Backpack { owner: player }))
            .id();
        let axe_serial = 0x4000_0077;
        let _ = mapping.register_entity_with_serial(axe_entity, axe_serial);

        world
            .get_mut::<Inventory>(player)
            .unwrap()
            .add_item(axe_entity, 4);
        world
            .get_mut::<Container>(bp_entity)
            .unwrap()
            .items
            .push(axe_entity);
        world.insert_resource(mapping);

        (world, player, axe_entity, session_id, player_serial, rx)
    }

    fn drain_packets(rx: &mut mpsc::Receiver<EcsToNetEvent>) -> Vec<UoPacket> {
        let mut packets = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            if let EcsToNetEvent::SendPacket(pkt) = ev {
                packets.push(pkt);
            }
        }
        packets
    }

    #[test]
    fn double_click_axe_and_0x6c_target_chops_tree_and_adds_logs_to_backpack() {
        let (mut world, player, axe_entity, session_id, player_serial, mut rx) =
            setup_lumberjack_world(100.0);
        let axe_serial = world
            .resource::<EntityMappingManager>()
            .get_serial(axe_entity)
            .unwrap();

        // 1. 雙擊斧頭應透過 0x6C 下發目標游標
        handle_use_item(&mut world, session_id, player_serial, axe_serial);
        let packets = drain_packets(&mut rx);
        let cursor_id = packets
            .iter()
            .find_map(|pkt| match pkt {
                UoPacket::TargetRequest { cursor_id, .. } => Some(*cursor_id),
                _ => None,
            })
            .expect("雙擊斧頭應下發 0x6C TargetRequest 封包");

        // 2. 回傳樹木座標，應扣減資源、產出原木並發送 AddToContainer 放入背包
        let handled = dispatch_target_response_in_world(
            &mut world,
            session_id,
            player_serial,
            RawTargetResponse {
                cursor_target: TargetCursorType::Location as u8,
                cursor_id,
                cursor_flags: 0,
                target_serial: 0,
                x: TREE_X as u16,
                y: TREE_Y as u16,
                z: 0,
                graphic: 0x0CCD,
            },
        );
        assert!(handled, "0x6C 回呼應被 TargetCursorRegistry 受理");

        let inv = world.get::<Inventory>(player).unwrap();
        let logs: Vec<&Item> = inv
            .items
            .iter()
            .filter_map(|&e| world.get::<Item>(e))
            .filter(|i| i.item_id == ITEM_ID_LOG)
            .collect();
        assert_eq!(logs.len(), 1, "背包中應產出一組原木");
        // skill=100.0 -> 1 + floor(100/50) = 3 根
        assert_eq!(logs[0].amount, 3);

        let post_packets = drain_packets(&mut rx);
        assert!(
            post_packets.iter().any(|pkt| matches!(
                pkt,
                UoPacket::AddToContainer(info) if info.item_id == ITEM_ID_LOG && info.amount == 3
            )),
            "應向客戶端發送原木 AddToContainer 封包"
        );
    }

    #[test]
    fn depleted_tree_chunk_rejects_until_respawn_completes() {
        let (mut world, player, axe_entity, _, _, _) = setup_lumberjack_world(90.0);
        let t0 = Instant::now();
        world.resource_mut::<HarvestBank>().configure_chunk(
            0,
            TREE_X,
            TREE_Y,
            HarvestKind::Wood,
            2,
            Duration::from_secs(MIN_RESPAWN_SECS),
        );

        let target = LumberjackTarget::Location {
            map_id: 0,
            x: TREE_X,
            y: TREE_Y,
            z: 0,
            graphic: 0x0CCD,
        };

        // 第 1 次與第 2 次採集耗盡林木儲量
        let first =
            attempt_lumberjack_with_rolls(&mut world, player, axe_entity, target, 0.0, 0.0, t0)
                .expect("第一次伐木應成功");
        assert!(matches!(
            first,
            LumberjackOutcome::Success {
                remaining_in_node: 1,
                depleted: false,
                ..
            }
        ));

        let second =
            attempt_lumberjack_with_rolls(&mut world, player, axe_entity, target, 0.0, 0.0, t0)
                .expect("第二次伐木應成功並耗盡");
        assert!(matches!(
            second,
            LumberjackOutcome::Success {
                remaining_in_node: 0,
                depleted: true,
                cooldown_secs: MIN_RESPAWN_SECS,
                ..
            }
        ));

        // 冷卻期間應拒絕採集
        let mid = t0 + Duration::from_secs(300);
        let blocked =
            attempt_lumberjack_with_rolls(&mut world, player, axe_entity, target, 0.0, 0.0, mid);
        assert!(matches!(
            blocked,
            Err(LumberjackError::ResourceDepleted { .. })
        ));

        // 到達再生週期後應恢復可採集量並再次成功
        let ready = t0 + Duration::from_secs(MIN_RESPAWN_SECS);
        let recovered =
            attempt_lumberjack_with_rolls(&mut world, player, axe_entity, target, 0.0, 0.0, ready)
                .expect("再生完成後應可再次伐木");
        assert!(matches!(
            recovered,
            LumberjackOutcome::Success {
                remaining_in_node: 1,
                depleted: false,
                ..
            }
        ));
    }

    #[test]
    fn non_tree_and_out_of_range_targets_are_rejected_safely() {
        let (mut world, player, axe_entity, _, _, _) = setup_lumberjack_world(80.0);
        let t0 = Instant::now();

        // 非樹木平地應安全拒絕，不扣斧頭耐久
        let grass_target = LumberjackTarget::Location {
            map_id: 0,
            x: GRASS_X,
            y: GRASS_Y,
            z: 0,
            graphic: 0,
        };
        let not_tree = attempt_lumberjack_with_rolls(
            &mut world,
            player,
            axe_entity,
            grass_target,
            0.0,
            0.0,
            t0,
        );
        assert_eq!(not_tree, Err(LumberjackError::NotATree));
        assert_eq!(world.get::<Item>(axe_entity).unwrap().durability, 20);

        // 超出距離（> 2 格）應安全拒絕
        let far_target = LumberjackTarget::Location {
            map_id: 0,
            x: 105,
            y: 100,
            z: 0,
            graphic: 0x0CCD,
        };
        let too_far =
            attempt_lumberjack_with_rolls(&mut world, player, axe_entity, far_target, 0.0, 0.0, t0);
        assert_eq!(
            too_far,
            Err(LumberjackError::OutOfRange {
                distance: 5,
                max_range: 2
            })
        );
        assert_eq!(world.get::<Item>(axe_entity).unwrap().durability, 20);
    }

    #[test]
    fn spawned_wood_resource_node_depletes_and_respawns_via_spawner() {
        let (mut world, player, axe_entity, _, _, _) = setup_lumberjack_world(50.0);

        let spawner = world
            .spawn((
                Transform::new(Vec3::new(101.0, 100.0, 0.0), 0, 0),
                SpawnerComponent::new(
                    "forest_tree_node",
                    vec![SpawnEntry::resource_node(
                        0x0CCD,
                        "Oak Tree Node",
                        1,
                        Some("wood".to_string()),
                    )],
                    1,
                    0,
                    10,
                    10,
                ),
            ))
            .id();

        let t0 = Instant::now();
        spawner_tick_at(&mut world, t0);

        let node_entity = world
            .get::<SpawnerComponent>(spawner)
            .unwrap()
            .active_entities[0]
            .entity
            .unwrap();

        // 伐木耗盡該 SpawnedResourceNode
        let res = attempt_lumberjack_with_rolls(
            &mut world,
            player,
            axe_entity,
            LumberjackTarget::Entity(node_entity),
            0.0,
            0.0,
            t0,
        )
        .expect("資源點實體應可伐木成功");
        assert!(matches!(
            res,
            LumberjackOutcome::Success {
                remaining_in_node: 0,
                depleted: true,
                ..
            }
        ));

        // 耗盡後立即再砍應被拒絕
        let depleted = attempt_lumberjack_with_rolls(
            &mut world,
            player,
            axe_entity,
            LumberjackTarget::Entity(node_entity),
            0.0,
            0.0,
            t0,
        );
        assert_eq!(
            depleted,
            Err(LumberjackError::ResourceDepleted { cooldown_secs: 0 })
        );

        // 推進 spawner 清理耗盡節點並於 10 秒後再生新節點
        spawner_tick_at(&mut world, t0 + Duration::from_secs(1));
        assert!(
            world
                .get::<SpawnerComponent>(spawner)
                .unwrap()
                .active_entities[0]
                .entity
                .is_none()
        );

        spawner_tick_at(&mut world, t0 + Duration::from_secs(12));
        let respawned_entity = world
            .get::<SpawnerComponent>(spawner)
            .unwrap()
            .active_entities[0]
            .entity
            .expect("冷卻到期後 Spawner 應重新生成樹木資源點");
        assert_eq!(world.get::<Item>(respawned_entity).unwrap().amount, 1);
    }
}
