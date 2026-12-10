//! 釣魚（Fishing）水域檢核、延遲結算與漁獲產出系統（`T-03-28`）
//!
//! 職責：
//! - 雙擊釣竿時驗證玩家狀態與釣竿持有，並透過 `0x6C` 目標游標（[`crate::core::target_cursor`]）選取目標水域座標。
//! - 驗證目標座標為合法可釣魚水域（[`is_water_tile`]）、拋竿距離在允許範圍內且玩家未處於釣魚讀條中；非水域或超距時安全拒絕。
//! - 啟動 [`ActiveFishing`] 延遲計時器；讀條期間持續檢查移動、失能、釣竿遺失與超距等打斷條件並安全清理。
//! - 延遲結束後依 [`SkillId::Fishing`] 進行技能檢定，成功時依漁獲表產出魚類或特殊戰利品放入玩家背包（同步 `AddToContainer` 封包）。
//!
//! # `[待確認規格]` 標註項目
//! - 釣竿白名單：[`FISHING_POLE_ITEM_IDS`] 涵蓋標準 UO 釣竿圖形 ID（`0x0DBF`、`0x0DC0`）。
//! - 水域 Tile 判定：複用 [`crate::core::ecs::systems::harvest::is_water_tile`]（`WET` 旗標、水域地表 ID `0x00A8..=0x00AB | 0x0136..=0x0137` 及水域靜態 ID）。
//! - 最大拋竿距離：[`DEFAULT_FISHING_REACH`]（`4` 格，Chebyshev 地磚距離），可由 [`FishingConfig::max_reach`] 覆寫。
//! - 拋竿延遲秒數：[`DEFAULT_FISHING_CAST_SECS`]（`3` 秒），可由 [`FishingConfig::cast_duration`] 覆寫。
//! - 打斷條件：玩家移動／切換地圖（`cancel_on_player_move`）、玩家失能（死亡／麻痺等）、釣竿遺失／損壞或目標超距。
//! - 成功率公式：沿用 [`FishingSkill::calculate_fishing_success`]（預設 `water_type = 0.0`、`weather = 0.0`）。
//! - 漁獲與特殊戰利品表：[`default_fishing_loot_table`]（生魚、稀有大魚與特殊戰利品），可由 [`FishingConfig::loot_table`] 覆寫。

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

use bevy_ecs::prelude::*;
use tracing::{debug, info};

use crate::core::asset_manager::SharedAssetManager;
use crate::core::ecs::components::{Item, Player, Transform};
use crate::core::ecs::systems::harvest::{HarvestBank, HarvestKind, is_water_tile};
use crate::core::ecs::systems::inventory::{Container, Inventory};
use crate::core::ecs::systems::item::InContainer;
use crate::core::ecs::systems::skill::implementations::crafting_skills::FishingSkill;
use crate::core::ecs::systems::skill::skill_learning::build_send_skills_packet;
use crate::core::ecs::systems::skill::{SkillId, SkillSet};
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

/// `[待確認規格]` UO 釣竿（Fishing Pole）圖形 ID 白名單
pub const FISHING_POLE_ITEM_IDS: &[u16] = &[0x0DBF, 0x0DC0];

/// `[待確認規格]` 最大拋竿距離（Chebyshev 地磚距離）
pub const DEFAULT_FISHING_REACH: i32 = 4;

/// `[待確認規格]` 拋竿延遲秒數
pub const DEFAULT_FISHING_CAST_SECS: u64 = 3;

/// `[待確認規格]` 預設水域難度參數
pub const DEFAULT_FISHING_WATER_TYPE: f32 = 0.0;

/// `[待確認規格]` 預設天候修正參數
pub const DEFAULT_FISHING_WEATHER: f32 = 0.0;

/// `[待確認規格]` 每次釣魚結算之基礎技能成長量
pub const DEFAULT_FISHING_SKILL_GAIN: f32 = 0.1;

/// `[待確認規格]` 拋竿落水音效 ID
pub const FISHING_SPLASH_SOUND: u16 = 0x0026;

/// `[待確認規格]` 漁獲與特殊戰利品規格定義
#[derive(Debug, Clone, PartialEq)]
pub struct FishingLootSpec {
    pub key: &'static str,
    pub name: &'static str,
    pub item_id: u16,
    pub hue: u16,
    pub required_skill: f32,
    pub weight: u32,
    pub unit_weight: u16,
    pub stackable: bool,
    pub is_treasure: bool,
}

/// `[待確認規格]` 釣魚系統可設定參數資源
#[derive(Resource, Debug, Clone)]
pub struct FishingConfig {
    /// `[待確認規格]` 最大拋竿距離（Chebyshev 格數）
    pub max_reach: i32,
    /// `[待確認規格]` 拋竿延遲秒數
    pub cast_duration: Duration,
    /// `[待確認規格]` 讀條期間玩家移動或切換地圖是否立即中斷釣魚
    pub cancel_on_player_move: bool,
    /// `[待確認規格]` 預設水域修正參數
    pub default_water_type: f32,
    /// `[待確認規格]` 預設天候修正參數
    pub default_weather: f32,
    /// `[待確認規格]` 成功釣起漁獲時消耗的釣竿耐久度
    pub tool_wear_on_success: u16,
    /// `[待確認規格]` 釣魚失敗時消耗的釣竿耐久度
    pub tool_wear_on_fail: u16,
    /// `[待確認規格]` 每次結算之技能成長量
    pub skill_gain_amount: f32,
    /// `[待確認規格]` 技能成長上限
    pub max_skill_cap: f32,
    /// `[待確認規格]` 是否連動 `HarvestBank` 消耗並限制區域魚群數量（預設關閉保留擴充點）
    pub use_harvest_bank: bool,
    /// `[待確認規格]` 漁獲與特殊戰利品掉落表
    pub loot_table: Vec<FishingLootSpec>,
}

impl Default for FishingConfig {
    fn default() -> Self {
        Self {
            max_reach: DEFAULT_FISHING_REACH,
            cast_duration: Duration::from_secs(DEFAULT_FISHING_CAST_SECS),
            cancel_on_player_move: true,
            default_water_type: DEFAULT_FISHING_WATER_TYPE,
            default_weather: DEFAULT_FISHING_WEATHER,
            tool_wear_on_success: 1,
            tool_wear_on_fail: 0,
            skill_gain_amount: DEFAULT_FISHING_SKILL_GAIN,
            max_skill_cap: 100.0,
            use_harvest_bank: false,
            loot_table: default_fishing_loot_table(),
        }
    }
}

/// `[待確認規格]` 預設漁獲與特殊戰利品掉落表
pub fn default_fishing_loot_table() -> Vec<FishingLootSpec> {
    vec![
        FishingLootSpec {
            key: "fish",
            name: "Fish",
            item_id: 0x09CC,
            hue: 0,
            required_skill: 0.0,
            weight: 45,
            unit_weight: 1,
            stackable: true,
            is_treasure: false,
        },
        FishingLootSpec {
            key: "red_herring",
            name: "Red Herring",
            item_id: 0x09CD,
            hue: 0x0026,
            required_skill: 20.0,
            weight: 25,
            unit_weight: 1,
            stackable: true,
            is_treasure: false,
        },
        FishingLootSpec {
            key: "salmon",
            name: "Salmon",
            item_id: 0x09CE,
            hue: 0,
            required_skill: 40.0,
            weight: 20,
            unit_weight: 2,
            stackable: true,
            is_treasure: false,
        },
        FishingLootSpec {
            key: "tuna",
            name: "Tuna",
            item_id: 0x09CF,
            hue: 0,
            required_skill: 60.0,
            weight: 15,
            unit_weight: 3,
            stackable: true,
            is_treasure: false,
        },
        FishingLootSpec {
            key: "big_fish",
            name: "Big Fish",
            item_id: 0x09CC,
            hue: 0x0482,
            required_skill: 80.0,
            weight: 8,
            unit_weight: 5,
            stackable: false,
            is_treasure: true,
        },
        FishingLootSpec {
            key: "old_boots",
            name: "Old Boots",
            item_id: 0x170B,
            hue: 0,
            required_skill: 0.0,
            weight: 6,
            unit_weight: 3,
            stackable: false,
            is_treasure: true,
        },
        FishingLootSpec {
            key: "seashell",
            name: "Seashell",
            item_id: 0x0FC4,
            hue: 0,
            required_skill: 25.0,
            weight: 6,
            unit_weight: 1,
            stackable: false,
            is_treasure: true,
        },
        FishingLootSpec {
            key: "message_in_a_bottle",
            name: "Message in a Bottle",
            item_id: 0x099F,
            hue: 0,
            required_skill: 75.0,
            weight: 4,
            unit_weight: 1,
            stackable: false,
            is_treasure: true,
        },
    ]
}

/// 判斷物品圖形 ID 是否為釣竿
pub fn is_fishing_pole_item_id(item_id: u16) -> bool {
    FISHING_POLE_ITEM_IDS.contains(&item_id)
}

/// 掛載於玩家實體上的釣魚讀條狀態組件（防止重複同時釣魚並支援中斷清理）
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActiveFishing {
    pub pole_entity: Entity,
    pub map_id: u8,
    pub target_x: i32,
    pub target_y: i32,
    pub target_z: i16,
    pub started_at: Instant,
    pub complete_at: Instant,
    pub start_x: i32,
    pub start_y: i32,
    pub start_map_id: u8,
}

/// 釣魚操作失敗原因
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FishingError {
    PlayerMissing,
    InvalidPlayerState(&'static str),
    AlreadyFishing,
    MissingFishingPole,
    FishingPoleBroken,
    InvalidTarget,
    OutOfRange { distance: i32, max_range: i32 },
    TileOutOfBounds,
    NotWater,
    ResourceDepleted { cooldown_secs: u64 },
    BackpackUnavailable,
    BackpackFull,
    CursorDispatchFailed(String),
}

/// 釣魚延遲結算結果
#[derive(Debug, Clone, PartialEq)]
pub enum FishingOutcome {
    Success {
        loot_key: &'static str,
        item_name: &'static str,
        item_id: u16,
        hue: u16,
        is_treasure: bool,
        item_entity: Entity,
        amount: u16,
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

/// 雙擊／使用釣竿：檢核玩家狀態、是否已在釣魚及釣竿持有後，下發 `0x6C` 目標游標等待選取水域座標。
pub fn begin_fishing(
    world: &mut World,
    player: Entity,
    pole_entity: Entity,
) -> Result<u32, FishingError> {
    if world.get_entity(player).is_err() {
        return Err(FishingError::PlayerMissing);
    }

    let session_id = player_session_id(world, player);
    if let Some(reason) = action_denial_reason(world, player) {
        notify_session(world, session_id, reason);
        return Err(FishingError::InvalidPlayerState(reason));
    }

    if world.get::<ActiveFishing>(player).is_some() {
        notify_session(world, session_id, "你已經在釣魚了，請稍候再試。");
        return Err(FishingError::AlreadyFishing);
    }

    if !player_holds_fishing_pole(world, player, pole_entity) {
        notify_session(world, session_id, "你必須持有釣竿才能釣魚。");
        return Err(FishingError::MissingFishingPole);
    }

    if world.get::<Item>(pole_entity).is_some_and(Item::is_broken) {
        notify_session(world, session_id, "這根釣竿已經損壞，無法繼續使用。");
        return Err(FishingError::FishingPoleBroken);
    }

    let sid = session_id
        .ok_or_else(|| FishingError::CursorDispatchFailed("玩家會話不可用".to_string()))?;
    let player_serial = player_serial_of(world, player, sid)
        .ok_or_else(|| FishingError::CursorDispatchFailed("找不到玩家序列號".to_string()))?;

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
                    debug!("🎣 玩家 {:?} 取消釣魚目標選取", player);
                }
                TargetSelection::Entity { .. } => {
                    send_sys_message(world, sid_now, "請選擇水域座標進行釣魚。");
                }
                TargetSelection::Location {
                    x,
                    y,
                    z,
                    graphic: _,
                } => {
                    let map_id = world.get::<Transform>(player).map_or(0, |t| t.map_id);
                    if let Err(err) = start_fishing_cast(
                        world,
                        player,
                        pole_entity,
                        map_id,
                        i32::from(x),
                        i32::from(y),
                        z,
                    ) {
                        debug!(
                            "🎣 釣魚拋竿請求被安全拒絕：player={:?} pole={:?} err={:?}",
                            player, pole_entity, err
                        );
                    }
                }
            }
        }),
    )
    .map_err(|err| FishingError::CursorDispatchFailed(err.to_string()))?;

    send_sys_message(world, sid, "你想在哪裡下竿釣魚？");
    Ok(cursor_id)
}

/// 驗證水域座標、拋竿距離與玩家狀態後，啟動 [`ActiveFishing`] 延遲計時器。
pub fn start_fishing_cast(
    world: &mut World,
    player: Entity,
    pole_entity: Entity,
    map_id: u8,
    target_x: i32,
    target_y: i32,
    target_z: i16,
) -> Result<(), FishingError> {
    start_fishing_cast_at(
        world,
        player,
        pole_entity,
        map_id,
        target_x,
        target_y,
        target_z,
        Instant::now(),
    )
}

/// 可注入起始時間 `now` 的拋竿啟動函式，便於確定性單元測試。
#[allow(clippy::too_many_arguments)]
pub fn start_fishing_cast_at(
    world: &mut World,
    player: Entity,
    pole_entity: Entity,
    map_id: u8,
    target_x: i32,
    target_y: i32,
    target_z: i16,
    now: Instant,
) -> Result<(), FishingError> {
    if world.get_entity(player).is_err() {
        return Err(FishingError::PlayerMissing);
    }

    let session_id = player_session_id(world, player);
    if let Some(reason) = action_denial_reason(world, player) {
        notify_session(world, session_id, reason);
        return Err(FishingError::InvalidPlayerState(reason));
    }

    if world.get::<ActiveFishing>(player).is_some() {
        notify_session(world, session_id, "你已經在釣魚了，請稍候再試。");
        return Err(FishingError::AlreadyFishing);
    }

    if !player_holds_fishing_pole(world, player, pole_entity) {
        notify_session(world, session_id, "你必須持有釣竿才能釣魚。");
        return Err(FishingError::MissingFishingPole);
    }

    if world.get::<Item>(pole_entity).is_some_and(Item::is_broken) {
        notify_session(world, session_id, "這根釣竿已經損壞，無法繼續使用。");
        return Err(FishingError::FishingPoleBroken);
    }

    let config = world
        .get_resource::<FishingConfig>()
        .cloned()
        .unwrap_or_default();

    let Some(player_tf) = world.get::<Transform>(player).cloned() else {
        return Err(FishingError::PlayerMissing);
    };

    if map_id != player_tf.map_id {
        notify_session(world, session_id, "目標水域不在同一張地圖上。");
        return Err(FishingError::InvalidTarget);
    }

    let px = player_tf.position.x.round() as i32;
    let py = player_tf.position.y.round() as i32;
    let max_range = config.max_reach.max(0);
    let distance = (px - target_x).abs().max((py - target_y).abs());
    if distance > max_range {
        notify_session(world, session_id, "距離水域太遠，請靠近後再拋竿。");
        return Err(FishingError::OutOfRange {
            distance,
            max_range,
        });
    }

    let column = world
        .get_resource::<SharedAssetManager>()
        .and_then(|assets| assets.0.query_tile(map_id, target_x, target_y));
    let Some(column) = column else {
        notify_session(world, session_id, "無法在該位置釣魚。");
        return Err(FishingError::TileOutOfBounds);
    };
    if !is_water_tile(&column) {
        notify_session(world, session_id, "那裡不是可以釣魚的水域。");
        return Err(FishingError::NotWater);
    }

    if config.use_harvest_bank
        && let Some(mut bank) = world.get_resource_mut::<HarvestBank>()
        && bank.remaining_at(map_id, target_x, target_y, HarvestKind::Fish, now) == 0
    {
        let outcome =
            bank.consume_at_with_now(map_id, target_x, target_y, HarvestKind::Fish, 1, now);
        notify_session(world, session_id, &outcome.message);
        return Err(FishingError::ResourceDepleted {
            cooldown_secs: outcome.cooldown_secs,
        });
    }

    let active = ActiveFishing {
        pole_entity,
        map_id,
        target_x,
        target_y,
        target_z,
        started_at: now,
        complete_at: now + config.cast_duration,
        start_x: px,
        start_y: py,
        start_map_id: player_tf.map_id,
    };

    world.entity_mut(player).insert(active);
    play_splash_sound(world, session_id, target_x, target_y, target_z);
    notify_session(world, session_id, "你將魚線拋入水中...");
    info!(
        "🎣 玩家 {:?} 開始釣魚：({}, {}, {}) 地圖 {}",
        player, target_x, target_y, target_z, map_id
    );
    Ok(())
}

/// Bevy ECS 獨佔系統：推動進行中的釣魚讀條、處理中途打斷與到期結算。
pub fn fishing_tick_system(world: &mut World) {
    let now = Instant::now();
    let _ = process_active_fishing_at(
        world,
        now,
        |player, active| default_fishing_roll(player, active, now, 0x11),
        |player, active| default_fishing_roll(player, active, now, 0x29),
    );
}

/// 可注入時間點與檢定亂數（`[0.0, 1.0)`）的釣魚讀條處理函式，便於確定性單元測試。
pub fn process_active_fishing_at(
    world: &mut World,
    now: Instant,
    mut success_roll_fn: impl FnMut(Entity, &ActiveFishing) -> f32,
    mut loot_roll_fn: impl FnMut(Entity, &ActiveFishing) -> f32,
) -> Vec<(Entity, Result<FishingOutcome, FishingError>)> {
    let active_list: Vec<(Entity, ActiveFishing)> = world
        .query::<(Entity, &ActiveFishing)>()
        .iter(world)
        .map(|(entity, active)| (entity, *active))
        .collect();

    if active_list.is_empty() {
        return Vec::new();
    }

    let config = world
        .get_resource::<FishingConfig>()
        .cloned()
        .unwrap_or_default();

    let mut results = Vec::new();

    for (player, active) in active_list {
        let session_id = player_session_id(world, player);

        if let Some((err, interrupt_msg)) =
            check_fishing_interruption(world, player, &active, &config)
        {
            world.entity_mut(player).remove::<ActiveFishing>();
            notify_session(world, session_id, &interrupt_msg);
            debug!(
                "🎣 釣魚讀條被打斷：player={:?} err={:?} reason={}",
                player, err, interrupt_msg
            );
            results.push((player, Err(err)));
            continue;
        }

        if now < active.complete_at {
            continue;
        }

        world.entity_mut(player).remove::<ActiveFishing>();

        if config.use_harvest_bank
            && let Some(mut bank) = world.get_resource_mut::<HarvestBank>()
        {
            let consume = bank.consume_at_with_now(
                active.map_id,
                active.target_x,
                active.target_y,
                HarvestKind::Fish,
                1,
                now,
            );
            if !consume.ok {
                notify_session(world, session_id, &consume.message);
                results.push((
                    player,
                    Err(FishingError::ResourceDepleted {
                        cooldown_secs: consume.cooldown_secs,
                    }),
                ));
                continue;
            }
        }

        let current_skill = world
            .get::<SkillSet>(player)
            .and_then(|s| s.get_skill(SkillId::Fishing))
            .map_or(0.0, |s| s.value);

        let chance = FishingSkill::calculate_fishing_success(
            current_skill,
            config.default_water_type,
            config.default_weather,
        )
        .clamp(0.05, 1.0);

        let success_roll = success_roll_fn(player, &active).clamp(0.0, 1.0);
        let skill_gained = try_gain_fishing_skill(
            world,
            player,
            session_id,
            current_skill,
            config.max_skill_cap,
            config.skill_gain_amount,
        );

        if success_roll > chance {
            let (tool_durability_left, tool_broken) =
                apply_tool_wear(world, active.pole_entity, config.tool_wear_on_fail);
            notify_session(world, session_id, "你試著收竿，但似乎沒有魚上鉤。");
            results.push((
                player,
                Ok(FishingOutcome::Failed {
                    chance,
                    tool_durability_left,
                    tool_broken,
                    skill_gained,
                }),
            ));
            continue;
        }

        let loot_roll = loot_roll_fn(player, &active).clamp(0.0, 0.999_999);
        let spec = select_fishing_loot(&config.loot_table, current_skill, loot_roll);
        match add_fishing_loot_to_backpack(world, player, session_id, &spec, 1) {
            Ok(item_entity) => {
                let (tool_durability_left, tool_broken) =
                    apply_tool_wear(world, active.pole_entity, config.tool_wear_on_success);
                play_splash_sound(
                    world,
                    session_id,
                    active.target_x,
                    active.target_y,
                    active.target_z,
                );
                let msg = if spec.is_treasure {
                    format!("你從水中釣起了戰利品：{}！", spec.name)
                } else {
                    format!("你成功釣到了 {}！", spec.name)
                };
                notify_session(world, session_id, &msg);
                if tool_broken {
                    notify_session(world, session_id, "你的釣竿已經損壞。");
                }
                results.push((
                    player,
                    Ok(FishingOutcome::Success {
                        loot_key: spec.key,
                        item_name: spec.name,
                        item_id: spec.item_id,
                        hue: spec.hue,
                        is_treasure: spec.is_treasure,
                        item_entity,
                        amount: 1,
                        tool_durability_left,
                        tool_broken,
                        skill_gained,
                    }),
                ));
            }
            Err(err) => {
                if matches!(err, FishingError::BackpackFull) {
                    notify_session(world, session_id, "你的背包空間或負重不足，無法放入漁獲。");
                } else {
                    notify_session(world, session_id, "無法將漁獲放入背包。");
                }
                results.push((player, Err(err)));
            }
        }
    }

    results
}

fn check_fishing_interruption(
    world: &World,
    player: Entity,
    active: &ActiveFishing,
    config: &FishingConfig,
) -> Option<(FishingError, String)> {
    if let Some(reason) = action_denial_reason(world, player) {
        return Some((FishingError::InvalidPlayerState(reason), reason.to_string()));
    }

    let Some(player_tf) = world.get::<Transform>(player) else {
        return Some((
            FishingError::PlayerMissing,
            "釣魚中斷：找不到玩家位置。".to_string(),
        ));
    };

    if config.cancel_on_player_move {
        let cur_x = player_tf.position.x.round() as i32;
        let cur_y = player_tf.position.y.round() as i32;
        if cur_x != active.start_x
            || cur_y != active.start_y
            || player_tf.map_id != active.start_map_id
        {
            return Some((
                FishingError::InvalidPlayerState("移動中斷釣魚"),
                "你移動了位置，釣魚被中斷。".to_string(),
            ));
        }
    }

    if !player_holds_fishing_pole(world, player, active.pole_entity) {
        return Some((
            FishingError::MissingFishingPole,
            "你不再持有釣竿，釣魚被中斷。".to_string(),
        ));
    }

    if world
        .get::<Item>(active.pole_entity)
        .is_some_and(Item::is_broken)
    {
        return Some((
            FishingError::FishingPoleBroken,
            "釣竿已經損壞，釣魚被中斷。".to_string(),
        ));
    }

    let cur_x = player_tf.position.x.round() as i32;
    let cur_y = player_tf.position.y.round() as i32;
    let max_range = config.max_reach.max(0);
    let distance = (cur_x - active.target_x)
        .abs()
        .max((cur_y - active.target_y).abs());
    if player_tf.map_id != active.map_id || distance > max_range {
        return Some((
            FishingError::OutOfRange {
                distance,
                max_range,
            },
            "距離水域太遠，釣魚被中斷。".to_string(),
        ));
    }

    let is_water = world
        .get_resource::<SharedAssetManager>()
        .and_then(|assets| {
            assets
                .0
                .query_tile(active.map_id, active.target_x, active.target_y)
        })
        .is_some_and(|col| is_water_tile(&col));
    if !is_water {
        return Some((
            FishingError::NotWater,
            "目標位置不再是合法水域，釣魚被中斷。".to_string(),
        ));
    }

    None
}

fn default_fishing_roll(player: Entity, active: &ActiveFishing, now: Instant, salt: u64) -> f32 {
    let mut hasher = DefaultHasher::new();
    player.to_bits().hash(&mut hasher);
    active.target_x.hash(&mut hasher);
    active.target_y.hash(&mut hasher);
    now.hash(&mut hasher);
    salt.hash(&mut hasher);
    let bits = hasher.finish();
    ((bits >> 11) as f64 / ((1u64 << 53) as f64)) as f32
}

/// 依釣魚技能門檻與權重從漁獲表中抽選漁獲或戰利品
pub fn select_fishing_loot(
    table: &[FishingLootSpec],
    skill_value: f32,
    roll: f32,
) -> FishingLootSpec {
    let eligible: Vec<&FishingLootSpec> = table
        .iter()
        .filter(|spec| skill_value >= spec.required_skill && spec.weight > 0)
        .collect();
    if eligible.is_empty() {
        return table.first().cloned().unwrap_or(FishingLootSpec {
            key: "fish",
            name: "Fish",
            item_id: 0x09CC,
            hue: 0,
            required_skill: 0.0,
            weight: 1,
            unit_weight: 1,
            stackable: true,
            is_treasure: false,
        });
    }

    let total_weight: u32 = eligible.iter().map(|s| s.weight).sum();
    let clamped = roll.clamp(0.0, 0.999_999);
    let mut pick = (clamped * total_weight as f32).floor() as u32;
    for spec in &eligible {
        if pick < spec.weight {
            return (*spec).clone();
        }
        pick -= spec.weight;
    }
    eligible[0].clone()
}

fn add_fishing_loot_to_backpack(
    world: &mut World,
    player: Entity,
    session_id: Option<SessionId>,
    spec: &FishingLootSpec,
    amount: u16,
) -> Result<Entity, FishingError> {
    if world.get::<Inventory>(player).is_none() {
        return Err(FishingError::BackpackUnavailable);
    }

    let added_weight = spec.unit_weight.saturating_mul(amount);

    if spec.stackable
        && let Some(stack_entity) =
            find_stackable_loot_in_backpack(world, player, spec.item_id, spec.hue, amount)
    {
        if let Some(mut inv) = world.get_mut::<Inventory>(player) {
            if inv.current_weight.checked_add(added_weight).is_none()
                || inv.current_weight + added_weight > inv.max_weight
            {
                return Err(FishingError::BackpackFull);
            }
            inv.current_weight += added_weight;
        }
        if let Some(mut item) = world.get_mut::<Item>(stack_entity) {
            item.amount = item.amount.saturating_add(amount);
            item.weight = item.weight.saturating_add(added_weight);
        }
        send_add_to_container_packet(world, player, session_id, stack_entity);
        return Ok(stack_entity);
    }

    let mut new_item = Item::new(spec.item_id, spec.name);
    new_item.amount = amount;
    new_item.weight = added_weight;
    new_item.color = spec.hue;
    new_item.stackable = spec.stackable;

    let entity = world
        .spawn((new_item, ItemLocation::Backpack { owner: player }))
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
        return Err(FishingError::BackpackFull);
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

fn find_stackable_loot_in_backpack(
    world: &World,
    player: Entity,
    item_id: u16,
    hue: u16,
    add_amount: u16,
) -> Option<Entity> {
    let inv = world.get::<Inventory>(player)?;
    for &item_entity in &inv.items {
        let Some(item) = world.get::<Item>(item_entity) else {
            continue;
        };
        if item.item_id == item_id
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

/// 檢查玩家是否持有有效釣竿（背包、隨身容器或手部裝備）
pub fn player_holds_fishing_pole(world: &World, player: Entity, pole_entity: Entity) -> bool {
    let Some(item) = world.get::<Item>(pole_entity) else {
        return false;
    };
    if !is_fishing_pole_item_id(item.item_id) || item.amount == 0 {
        return false;
    }

    if let Some(eq) = world.get::<PlayerEquipment>(player) {
        if eq.layers.iter().any(|(_, e)| *e == pole_entity) {
            return true;
        }
        if let Some(bp) = eq.backpack_entity
            && container_contains_recursive(world, bp, pole_entity, 0)
        {
            return true;
        }
    }

    if let Some(inv) = world.get::<Inventory>(player)
        && inv.items.contains(&pole_entity)
    {
        return true;
    }

    matches!(
        world.get::<ItemLocation>(pole_entity),
        Some(ItemLocation::Backpack { owner } | ItemLocation::Equipped { owner, .. })
            if *owner == player
    )
}

fn container_contains_recursive(
    world: &World,
    container_entity: Entity,
    target_item: Entity,
    depth: u8,
) -> bool {
    if depth >= 8 {
        return false;
    }
    if let Some(container) = world.get::<Container>(container_entity) {
        for &child in &container.items {
            if child == target_item {
                return true;
            }
            if container_contains_recursive(world, child, target_item, depth + 1) {
                return true;
            }
        }
    }
    if matches!(
        world.get::<InContainer>(target_item),
        Some(in_c) if in_c.container == container_entity
    ) {
        return true;
    }
    false
}

fn apply_tool_wear(world: &mut World, pole_entity: Entity, wear: u16) -> (u16, bool) {
    let Some(mut item) = world.get_mut::<Item>(pole_entity) else {
        return (0, true);
    };
    if wear > 0 {
        item.durability = item.durability.saturating_sub(wear);
    }
    (item.durability, item.is_broken())
}

fn try_gain_fishing_skill(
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
        .is_some_and(|mut skills| skills.gain_skill(SkillId::Fishing, gain_amount));

    if gained
        && let Some(sid) = session_id
        && let Some(packet) = world.get::<SkillSet>(player).map(build_send_skills_packet)
        && let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>()
    {
        let _ = bridge.send_event(sid, EcsToNetEvent::SendPacket(packet));
    }

    gained
}

fn play_splash_sound(world: &mut World, session_id: Option<SessionId>, x: i32, y: i32, z: i16) {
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
            sound_id: FISHING_SPLASH_SOUND,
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
        AssetManager, LandTileSample, MemoryTerrain, TileColumn, tile_flags,
    };
    use crate::core::ecs::systems::combat::CombatStats;
    use crate::core::ecs::systems::skill::Skill;
    use crate::core::item_network::handle_use_item;
    use crate::core::network_bridge::create_network_bridge;
    use crate::core::target_cursor::{
        RawTargetResponse, TargetCursorRegistry, dispatch_target_response_in_world,
    };

    const WATER_X: i32 = 103;
    const WATER_Y: i32 = 100;
    const GRASS_X: i32 = 102;
    const GRASS_Y: i32 = 100;
    const FAR_WATER_X: i32 = 110;
    const FAR_WATER_Y: i32 = 100;

    fn build_water_column() -> TileColumn {
        TileColumn {
            land: LandTileSample {
                terrain_id: 0x00A8,
                z: -5,
                flags: tile_flags::WET,
            },
            statics: vec![],
        }
    }

    fn build_grass_column() -> TileColumn {
        TileColumn {
            land: LandTileSample {
                terrain_id: 0x0003,
                z: 0,
                flags: 0,
            },
            statics: vec![],
        }
    }

    fn setup_fishing_world(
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
            .with_tile(0, WATER_X as u16, WATER_Y as u16, build_water_column())
            .with_tile(
                0,
                FAR_WATER_X as u16,
                FAR_WATER_Y as u16,
                build_water_column(),
            )
            .with_tile(0, GRASS_X as u16, GRASS_Y as u16, build_grass_column());
        let assets = AssetManager::from_memory_terrain(terrain);

        let (_sender, mut bridge) = create_network_bridge(16, 32);
        let (tx, rx) = mpsc::channel(32);
        let session_id = SessionId(88);
        let player_serial = 0x0001_0088;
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
        let mut fishing_skill = Skill::new(SkillId::Fishing, "Fishing");
        fishing_skill.value = skill_level;
        skills.add_skill(fishing_skill);

        let player = world
            .spawn((
                Player {
                    character_name: "Angler".to_string(),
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
            "angler".to_string(),
            "Angler".to_string(),
            player_serial,
            u64::from(player_serial),
        );

        let mut pole = Item::new(0x0DC0, "Fishing Pole");
        pole.durability = 20;
        pole.max_durability = 20;
        let pole_entity = world
            .spawn((pole, ItemLocation::Backpack { owner: player }))
            .id();
        let pole_serial = 0x4000_0088;
        let _ = mapping.register_entity_with_serial(pole_entity, pole_serial);

        world
            .get_mut::<Inventory>(player)
            .expect("player inventory")
            .add_item(pole_entity, 4);
        world
            .get_mut::<Container>(bp_entity)
            .expect("backpack container")
            .items
            .push(pole_entity);
        world.insert_resource(mapping);

        (world, player, pole_entity, session_id, player_serial, rx)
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
    fn non_water_and_out_of_range_targets_are_rejected_safely() {
        let (mut world, player, pole_entity, _sid, _serial, _rx) = setup_fishing_world(80.0);

        // 非水域（草地）立即拒絕
        let err_grass = start_fishing_cast(&mut world, player, pole_entity, 0, GRASS_X, GRASS_Y, 0)
            .expect_err("grass tile should be rejected");
        assert_eq!(err_grass, FishingError::NotWater);
        assert!(world.get::<ActiveFishing>(player).is_none());

        // 超出拋竿距離（距離 10 > 4）立即拒絕
        let err_far = start_fishing_cast(
            &mut world,
            player,
            pole_entity,
            0,
            FAR_WATER_X,
            FAR_WATER_Y,
            0,
        )
        .expect_err("out of range water tile should be rejected");
        assert!(matches!(
            err_far,
            FishingError::OutOfRange {
                distance: 10,
                max_range: 4
            }
        ));
        assert!(world.get::<ActiveFishing>(player).is_none());
    }

    #[test]
    fn double_click_pole_and_0x6c_water_target_completes_after_delay_and_grants_loot() {
        let (mut world, player, pole_entity, sid, player_serial, mut rx) =
            setup_fishing_world(90.0);
        let pole_serial = world
            .resource::<EntityMappingManager>()
            .get_serial(pole_entity)
            .expect("pole serial");

        handle_use_item(&mut world, sid, player_serial, pole_serial);
        let cursor_id = drain_packets(&mut rx)
            .into_iter()
            .find_map(|p| match p {
                UoPacket::TargetRequest { cursor_id, .. } => Some(cursor_id),
                _ => None,
            })
            .expect("雙擊釣竿應下發 0x6C TargetRequest 封包");

        // 模擬玩家透過 0x6C 回傳選取合法水域座標
        let raw = RawTargetResponse {
            cursor_target: TargetCursorType::Location as u8,
            cursor_id,
            cursor_flags: 0,
            target_serial: 0,
            x: WATER_X as u16,
            y: WATER_Y as u16,
            z: -5,
            graphic: 0,
        };
        let handled = dispatch_target_response_in_world(&mut world, sid, player_serial, raw);
        assert!(handled, "0x6C 回呼應被 TargetCursorRegistry 受理");

        let active = *world
            .get::<ActiveFishing>(player)
            .expect("應啟動 ActiveFishing 延遲計時器");

        // 防止重複同時釣魚
        let dup_err =
            begin_fishing(&mut world, player, pole_entity).expect_err("應拒絕重複同時釣魚");
        assert_eq!(dup_err, FishingError::AlreadyFishing);

        // 延遲尚未到期前不應結算
        let early = process_active_fishing_at(
            &mut world,
            active.started_at + Duration::from_secs(1),
            |_, _| 0.0,
            |_, _| 0.0,
        );
        assert!(early.is_empty());
        assert!(world.get::<ActiveFishing>(player).is_some());

        // 延遲到期後執行技能檢定並發放漁獲至背包
        let done = process_active_fishing_at(
            &mut world,
            active.complete_at,
            |_, _| 0.05, // 成功檢定
            |_, _| 0.0,  // 抽選第一個魚種 (Fish)
        );
        assert_eq!(done.len(), 1);
        assert!(world.get::<ActiveFishing>(player).is_none());

        let (res_player, outcome) = &done[0];
        assert_eq!(*res_player, player);
        let Ok(FishingOutcome::Success {
            item_entity,
            item_id,
            amount,
            ..
        }) = outcome
        else {
            panic!("預期釣魚成功並產出漁獲，實際：{outcome:?}");
        };
        assert_eq!(*item_id, 0x09CC);
        assert_eq!(*amount, 1);

        let inv = world.get::<Inventory>(player).expect("player inventory");
        assert!(inv.items.contains(item_entity));

        let has_add_pkt = drain_packets(&mut rx)
            .into_iter()
            .any(|p| matches!(p, UoPacket::AddToContainer(_)));
        assert!(has_add_pkt, "應發送 AddToContainer 封包同步背包漁獲");
    }

    #[test]
    fn movement_or_invalid_state_interrupts_and_cleans_active_fishing() {
        let (mut world, player, pole_entity, _sid, _serial, _rx) = setup_fishing_world(80.0);
        let t0 = Instant::now();

        start_fishing_cast_at(&mut world, player, pole_entity, 0, WATER_X, WATER_Y, -5, t0)
            .expect("應成功啟動釣魚");
        assert!(world.get::<ActiveFishing>(player).is_some());

        // 情況 1：延遲期間玩家移動，應中斷並清理 ActiveFishing
        world
            .get_mut::<Transform>(player)
            .expect("player transform")
            .position
            .x = 101.0;

        let res_move = process_active_fishing_at(
            &mut world,
            t0 + Duration::from_secs(5),
            |_, _| 0.0,
            |_, _| 0.0,
        );
        assert_eq!(res_move.len(), 1);
        assert!(matches!(
            res_move[0].1,
            Err(FishingError::InvalidPlayerState(_))
        ));
        assert!(world.get::<ActiveFishing>(player).is_none());

        // 情況 2：重新開始釣魚後若玩家死亡，亦應中斷並清理 ActiveFishing
        start_fishing_cast_at(&mut world, player, pole_entity, 0, WATER_X, WATER_Y, -5, t0)
            .expect("應成功重新啟動釣魚");
        world.get_mut::<Player>(player).expect("player").hit_points = 0;

        let res_dead = process_active_fishing_at(
            &mut world,
            t0 + Duration::from_secs(5),
            |_, _| 0.0,
            |_, _| 0.0,
        );
        assert_eq!(res_dead.len(), 1);
        assert!(matches!(
            res_dead[0].1,
            Err(FishingError::InvalidPlayerState(_))
        ));
        assert!(world.get::<ActiveFishing>(player).is_none());
    }
}
