//! 偵測隱藏（Detecting Hidden）範圍掃描與顯形系統（T-03-09）
//!
//! 職責：
//! - 串接 `0x12`（UseSkill `SkillId::DetectingHidden = 14`）與 `0x6C` 目標游標回呼中心。
//! - 驗證施法者狀態（死亡／麻痺／凍結）、施放距離（Chebyshev 磚格）與技能門檻。
//! - 對目標座標周邊半徑內之隱藏實體（`Mobile.hidden`）與陷阱進行掃描檢定。
//! - 檢定成功時強制範圍內符合條件的目標顯形，並透過 [`reveal_hidden_entity`]／
//!   [`sync_mobile_hidden_state`] 同步周邊視野；範圍外目標不受影響。
//!
//! # `[待確認規格]` 標註項目
//! - 最大施放距離：`DEFAULT_DETECT_CAST_RANGE_TILES = 10`（Chebyshev 磚格）。
//! - 掃描半徑公式：`clamp(base_scan_radius_tiles + (skill / scan_radius_skill_divisor).floor(), base, max)`，
//!   預設 `4 + skill / 15`，範圍 `4..=12` 格。
//! - 檢定成功率公式：`clamp((detect_skill - defense_skill * target_defense_weight + base_success_bonus) / 100.0, min_success_chance, max_success_chance)`。
//! - 陷阱識別方式：支援 [`TrapComponent`] 組件或帶有 `"trapped"` / `"trap_box"` / `"trap"` 標籤的實體。

use bevy_ecs::prelude::*;
use rand::Rng;
use tracing::{debug, warn};

use crate::core::ecs::components::{Mobile, Tag, Transform};
use crate::core::ecs::systems::skill::hiding_stealth::{RevealReason, reveal_hidden_entity};
use crate::core::ecs::systems::skill::{SkillId, SkillSet};
use crate::core::ecs::systems::world_objects::send_sys_message;
use crate::core::entity_mapping::EntityMappingManager;
use crate::core::network_bridge::{EcsNetworkBridge, SessionId, action_denial_reason};
use crate::core::target_cursor::{
    TargetCursorFlag, TargetCursorResponse, TargetCursorType, TargetSelection,
    send_target_cursor_in_world,
};

/// `[待確認規格]` 預設最大施放距離（Chebyshev 磚格）
pub const DEFAULT_DETECT_CAST_RANGE_TILES: u32 = 10;
/// `[待確認規格]` 預設基礎掃描半徑（Chebyshev 磚格）
pub const DEFAULT_DETECT_BASE_RADIUS_TILES: i32 = 4;
/// `[待確認規格]` 預設最大掃描半徑上限（Chebyshev 磚格）
pub const DEFAULT_DETECT_MAX_RADIUS_TILES: i32 = 12;
/// `[待確認規格]` 預設每增加 1 格掃描半徑所需之 Detecting Hidden 技能點數
pub const DEFAULT_DETECT_RADIUS_SKILL_DIVISOR: f32 = 15.0;

/// 偵測隱藏系統可設定參數（所有 `[待確認規格]` 數值皆集中於此並保留擴充點）
#[derive(Resource, Debug, Clone, PartialEq)]
pub struct DetectingHiddenConfig {
    /// `[待確認規格]` 允許選取目標點的最大施放距離（Chebyshev 磚格）
    pub max_cast_range_tiles: u32,
    /// `[待確認規格]` 基礎掃描半徑（Chebyshev 磚格）
    pub base_scan_radius_tiles: i32,
    /// `[待確認規格]` 最大掃描半徑上限（Chebyshev 磚格）
    pub max_scan_radius_tiles: i32,
    /// `[待確認規格]` 技能每多少點增加 1 格掃描半徑
    pub scan_radius_skill_divisor: f32,
    /// `[待確認規格]` 使用 Detecting Hidden 所需最低技能值
    pub min_skill: f32,
    /// `[待確認規格]` 成功率基礎加值（百分比點數，預設 `20.0`）
    pub base_success_bonus: f32,
    /// `[待確認規格]` 目標隱身／潛行或陷阱難度對抗權重（預設 `0.5`）
    pub target_defense_weight: f32,
    /// `[待確認規格]` 最低成功率下限（`0.0..=1.0`）
    pub min_success_chance: f32,
    /// `[待確認規格]` 最高成功率上限（`0.0..=1.0`）
    pub max_success_chance: f32,
}

impl Default for DetectingHiddenConfig {
    fn default() -> Self {
        Self {
            max_cast_range_tiles: DEFAULT_DETECT_CAST_RANGE_TILES,
            base_scan_radius_tiles: DEFAULT_DETECT_BASE_RADIUS_TILES,
            max_scan_radius_tiles: DEFAULT_DETECT_MAX_RADIUS_TILES,
            scan_radius_skill_divisor: DEFAULT_DETECT_RADIUS_SKILL_DIVISOR,
            min_skill: 0.0,
            base_success_bonus: 20.0,
            target_defense_weight: 0.5,
            min_success_chance: 0.05,
            max_success_chance: 0.95,
        }
    }
}

/// 可被 Detecting Hidden 偵測的陷阱組件（`[待確認規格]`）
#[derive(Component, Debug, Clone, Copy, PartialEq)]
pub struct TrapComponent {
    /// 陷阱偵測難度（`0.0..=100.0`）
    pub difficulty: f32,
    /// 是否已被偵測顯形
    pub detected: bool,
    /// 是否已解除
    pub disarmed: bool,
}

impl TrapComponent {
    /// 建立尚未被偵測的陷阱組件
    pub const fn new(difficulty: f32) -> Self {
        Self {
            difficulty,
            detected: false,
            disarmed: false,
        }
    }
}

/// 偵測隱藏被拒絕的原因
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DetectHiddenRejectReason {
    /// 施法者不存在或狀態禁止行動（死亡／麻痺／凍結／缺少座標）
    InvalidCasterState(String),
    /// 目標無效或不存在
    InvalidTarget,
    /// 目標點超出施放距離或位於不同地圖
    OutOfRange,
    /// 技能值未達最低門檻
    SkillTooLow,
}

impl DetectHiddenRejectReason {
    /// 轉換為可回饋給玩家的系統訊息
    pub fn player_message(&self) -> &'static str {
        match self {
            Self::InvalidCasterState(_) => "You cannot do that right now.",
            Self::InvalidTarget => "That target no longer exists.",
            Self::OutOfRange => "You are too far away.",
            Self::SkillTooLow => "You fail to detect anything hidden.",
        }
    }
}

/// 偵測隱藏掃描結算結果
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectHiddenOutcome {
    pub center_x: i32,
    pub center_y: i32,
    pub map_id: u8,
    pub scan_radius: i32,
    /// 本次檢定成功並被強制顯形的實體
    pub revealed_entities: Vec<Entity>,
    /// 本次檢定成功並被偵測到的陷阱實體
    pub detected_traps: Vec<Entity>,
}

/// 依 Detecting Hidden 技能等級計算掃描半徑（Chebyshev 磚格，`[待確認規格]`）。
pub fn calculate_scan_radius(config: &DetectingHiddenConfig, detect_skill: f32) -> i32 {
    let min_r = config.base_scan_radius_tiles.max(0);
    let max_r = config.max_scan_radius_tiles.max(min_r);
    let divisor = if config.scan_radius_skill_divisor > 0.0 {
        config.scan_radius_skill_divisor
    } else {
        DEFAULT_DETECT_RADIUS_SKILL_DIVISOR
    };
    let bonus = (detect_skill.max(0.0) / divisor).floor() as i32;
    (min_r + bonus).clamp(min_r, max_r)
}

/// 計算偵測隱藏檢定成功率（`[待確認規格]`）。
pub fn calculate_detect_success_chance(
    config: &DetectingHiddenConfig,
    detect_skill: f32,
    defense_skill: f32,
) -> f32 {
    let min_c = config.min_success_chance.clamp(0.0, 1.0);
    let max_c = config.max_success_chance.clamp(min_c, 1.0);
    let raw = (detect_skill.max(0.0) - defense_skill.max(0.0) * config.target_defense_weight
        + config.base_success_bonus)
        / 100.0;
    raw.clamp(min_c, max_c)
}

fn resolve_player_session(world: &World, entity: Entity) -> Option<(SessionId, u32)> {
    let session_id = world
        .get_resource::<EcsNetworkBridge>()
        .and_then(|bridge| bridge.session_id_for_entity(entity))?;
    let serial = world
        .get_resource::<EntityMappingManager>()
        .and_then(|mapping| mapping.get_serial(entity))?;
    Some((session_id, serial))
}

fn notify_player(world: &mut World, entity: Entity, message: &str) {
    if let Some(session_id) = world
        .get_resource::<EcsNetworkBridge>()
        .and_then(|bridge| bridge.session_id_for_entity(entity))
    {
        send_sys_message(world, session_id, message);
    }
}

fn is_trap_candidate(world: &World, entity: Entity) -> Option<f32> {
    if let Some(trap) = world.get::<TrapComponent>(entity) {
        if !trap.disarmed {
            return Some(trap.difficulty);
        }
        return None;
    }
    if let Some(tag) = world.get::<Tag>(entity) {
        let lower = tag.0.as_str();
        if matches!(lower, "trapped" | "trap_box" | "trap") {
            return Some(0.0);
        }
    }
    None
}

fn roll_check(chance: f32, fixed_roll: Option<f32>) -> bool {
    let roll = fixed_roll.unwrap_or_else(|| rand::thread_rng().gen_range(0.0..1.0));
    roll <= chance
}

/// `0x12` 主動技能入口：下發 `0x6C` 目標游標並掛載 Detecting Hidden 回呼
pub fn handle_detecting_hidden_use_skill(
    world: &mut World,
    caster: Entity,
    skill_id: SkillId,
) -> Result<(), String> {
    if skill_id != SkillId::DetectingHidden {
        return Err("Invalid skill handler routing for DetectingHidden".to_string());
    }
    if world.get::<Transform>(caster).is_none() {
        return Err("You cannot do that right now.".to_string());
    }
    if let Some(reason) = action_denial_reason(world, caster) {
        return Err(reason.to_string());
    }

    let (session_id, player_serial) = resolve_player_session(world, caster)
        .ok_or_else(|| "Unable to locate player session for DetectingHidden.".to_string())?;

    send_target_cursor_in_world(
        world,
        session_id,
        player_serial,
        TargetCursorType::Location,
        TargetCursorFlag::Neutral,
        Box::new(move |world, response| {
            handle_detecting_hidden_target_response(world, caster, response);
        }),
    )
    .map_err(|err| format!("Failed to send detecting hidden target cursor: {err}"))?;

    send_sys_message(world, session_id, "Where will you look?");
    Ok(())
}

/// `0x6C` 目標游標回呼處理入口
pub fn handle_detecting_hidden_target_response(
    world: &mut World,
    caster: Entity,
    response: TargetCursorResponse,
) {
    let Some(caster_tf) = world.get::<Transform>(caster).cloned() else {
        return;
    };

    let (target_map_id, center_x, center_y) = match response.selection {
        TargetSelection::Cancelled => {
            debug!("🎯 玩家 {:?} 取消 Detecting Hidden 目標選取", caster);
            return;
        }
        TargetSelection::Location { x, y, .. } => (caster_tf.map_id, i32::from(x), i32::from(y)),
        TargetSelection::Entity { serial, .. } => {
            let Some(target_entity) = world
                .get_resource::<EntityMappingManager>()
                .and_then(|mapping| mapping.get_entity(serial))
            else {
                notify_player(
                    world,
                    caster,
                    DetectHiddenRejectReason::InvalidTarget.player_message(),
                );
                return;
            };
            let Some(target_tf) = world.get::<Transform>(target_entity) else {
                notify_player(
                    world,
                    caster,
                    DetectHiddenRejectReason::InvalidTarget.player_message(),
                );
                return;
            };
            (
                target_tf.map_id,
                target_tf.position.x.round() as i32,
                target_tf.position.y.round() as i32,
            )
        }
    };

    match execute_detect_hidden_at_with_roll(world, caster, target_map_id, center_x, center_y, None)
    {
        Ok(outcome) => {
            let revealed = outcome.revealed_entities.len();
            let traps = outcome.detected_traps.len();
            if revealed > 0 || traps > 0 {
                notify_player(
                    world,
                    caster,
                    &format!(
                        "You found {} hidden target(s) and {} trap(s).",
                        revealed, traps
                    ),
                );
            } else {
                notify_player(world, caster, "You can see nothing hidden there.");
            }
        }
        Err(reason) => {
            warn!(
                "🚫 Detecting Hidden 遭拒：caster={:?} reason={:?}",
                caster, reason
            );
            notify_player(world, caster, reason.player_message());
        }
    }
}

/// 對指定地圖座標執行 Detecting Hidden 範圍掃描與顯形（`fixed_roll` 供確定性測試使用）
pub fn execute_detect_hidden_at_with_roll(
    world: &mut World,
    caster: Entity,
    target_map_id: u8,
    center_x: i32,
    center_y: i32,
    fixed_roll: Option<f32>,
) -> Result<DetectHiddenOutcome, DetectHiddenRejectReason> {
    if world.get_entity(caster).is_err() {
        return Err(DetectHiddenRejectReason::InvalidCasterState(
            "caster entity missing".to_string(),
        ));
    }
    if let Some(reason) = action_denial_reason(world, caster) {
        return Err(DetectHiddenRejectReason::InvalidCasterState(
            reason.to_string(),
        ));
    }
    let Some(caster_tf) = world.get::<Transform>(caster).cloned() else {
        return Err(DetectHiddenRejectReason::InvalidCasterState(
            "caster missing Transform".to_string(),
        ));
    };

    let config = world
        .get_resource::<DetectingHiddenConfig>()
        .cloned()
        .unwrap_or_default();

    if caster_tf.map_id != target_map_id {
        return Err(DetectHiddenRejectReason::OutOfRange);
    }
    let caster_x = caster_tf.position.x.round() as i32;
    let caster_y = caster_tf.position.y.round() as i32;
    let cast_distance = (caster_x - center_x).abs().max((caster_y - center_y).abs()) as u32;
    if cast_distance > config.max_cast_range_tiles {
        return Err(DetectHiddenRejectReason::OutOfRange);
    }

    let detect_skill = world
        .get::<SkillSet>(caster)
        .map_or(0.0, |ss| ss.get_skill_value(SkillId::DetectingHidden));
    if detect_skill < config.min_skill {
        return Err(DetectHiddenRejectReason::SkillTooLow);
    }

    let scan_radius = calculate_scan_radius(&config, detect_skill);

    let candidates: Vec<Entity> = {
        let mut query = world.query::<(Entity, &Transform)>();
        query
            .iter(world)
            .filter(|(entity, tf)| {
                if *entity == caster || tf.map_id != target_map_id {
                    return false;
                }
                let tx = tf.position.x.round() as i32;
                let ty = tf.position.y.round() as i32;
                let dist = (tx - center_x).abs().max((ty - center_y).abs());
                dist <= scan_radius
            })
            .map(|(entity, _)| entity)
            .collect()
    };

    let mut revealed_entities = Vec::new();
    let mut detected_traps = Vec::new();

    for candidate in candidates {
        let is_hidden_mobile = world
            .get::<Mobile>(candidate)
            .is_some_and(Mobile::is_hidden);
        if is_hidden_mobile {
            let defense_skill = world.get::<SkillSet>(candidate).map_or(0.0, |ss| {
                ss.get_skill_value(SkillId::Hiding)
                    .max(ss.get_skill_value(SkillId::Stealth))
            });
            let chance = calculate_detect_success_chance(&config, detect_skill, defense_skill);
            if roll_check(chance, fixed_roll)
                && reveal_hidden_entity(world, candidate, RevealReason::Explicit)
            {
                notify_player(world, candidate, "You have been revealed!");
                revealed_entities.push(candidate);
            }
        }

        if let Some(trap_difficulty) = is_trap_candidate(world, candidate) {
            let chance = calculate_detect_success_chance(&config, detect_skill, trap_difficulty);
            if roll_check(chance, fixed_roll) {
                if let Some(mut trap) = world.get_mut::<TrapComponent>(candidate) {
                    trap.detected = true;
                }
                detected_traps.push(candidate);
            }
        }
    }

    Ok(DetectHiddenOutcome {
        center_x,
        center_y,
        map_id: target_map_id,
        scan_radius,
        revealed_entities,
        detected_traps,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    use glam::Vec3;
    use tokio::sync::mpsc;

    use crate::core::ecs::components::{ParalyzeState, Player};
    use crate::core::ecs::systems::combat::{CombatState, CombatStats};
    use crate::core::ecs::systems::skill::Skill;
    use crate::core::ecs::systems::skill::hiding_stealth::HidingStealthConfig;
    use crate::core::ecs::systems::skill::use_skill_dispatch::{
        GlobalSkillCooldown, UseSkillDispatcher, use_skill_dispatch_system,
    };
    use crate::core::network_bridge::{
        EcsToNetEvent, MOBILE_FLAG_HIDDEN, SessionLink, SkillDispatchKind, SkillDispatchQueue,
        SkillDispatchRequest, UoAppearance, create_network_bridge,
    };
    use crate::core::target_cursor::{RawTargetResponse, dispatch_target_response_in_world};
    use crate::network::codec::UoPacket;

    fn make_skill_set(entries: &[(SkillId, &str, f32)]) -> SkillSet {
        let mut set = SkillSet::new();
        for (id, name, val) in entries {
            let mut s = Skill::new(*id, name);
            s.value = *val;
            set.add_skill(s);
        }
        set
    }

    fn setup_world_with_bridge() -> World {
        let (_sender, bridge) = create_network_bridge(32, 32);
        let mut world = World::new();
        world.insert_resource(bridge);
        world.init_resource::<EntityMappingManager>();
        world.init_resource::<SkillDispatchQueue>();
        world.init_resource::<HidingStealthConfig>();
        world.init_resource::<DetectingHiddenConfig>();
        world.init_resource::<UseSkillDispatcher>();
        world
    }

    fn spawn_player(
        world: &mut World,
        session_num: u64,
        serial: u32,
        name: &str,
        pos: Vec3,
        skills: SkillSet,
    ) -> (Entity, mpsc::Receiver<EcsToNetEvent>) {
        let (tx, rx) = mpsc::channel(64);
        let session_id = SessionId(session_num);
        let entity = world
            .spawn((
                Player {
                    character_name: name.to_string(),
                    player_id: serial,
                    hit_points: 100,
                    max_hit_points: 100,
                    mana: 100,
                    max_mana: 100,
                    ..Default::default()
                },
                Mobile::default(),
                CombatStats::default(),
                CombatState::default(),
                Transform {
                    position: pos,
                    map_id: 0,
                    facing: 0,
                    ..Default::default()
                },
                UoAppearance::default(),
                SessionLink {
                    session_id,
                    player_serial: serial,
                    persistent_entity_id: u64::from(serial),
                },
                skills,
            ))
            .id();

        if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
            mapping.register_entity_with_serial(entity, serial);
        }
        if let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>() {
            let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 2593 + session_num as u16);
            bridge.register_session(session_id, addr, tx);
            bridge.bind_player_entity(
                session_id,
                entity,
                format!("acc_{}", session_num),
                name.to_string(),
                serial,
                u64::from(serial),
            );
        }
        (entity, rx)
    }

    fn drain_packets(rx: &mut mpsc::Receiver<EcsToNetEvent>) -> Vec<UoPacket> {
        let mut packets = Vec::new();
        while let Ok(evt) = rx.try_recv() {
            if let EcsToNetEvent::SendPacket(packet) = evt {
                packets.push(packet);
            }
        }
        packets
    }

    #[test]
    fn use_skill_0x12_and_0x6c_reveals_in_range_and_syncs_observers_while_keeping_out_of_range_hidden()
     {
        let mut world = setup_world_with_bridge();
        // 本測試驗的是「0x12 → 0x6C → 顯形 + 觀察者同步」流程，不是成功率分佈。
        // `roll_check`（detecting_hidden.rs:202-205）用未 seed 的 `thread_rng`，而預設上限
        // `max_success_chance = 0.95`，因此約 5% 機率檢定失敗 → 少顯形一個目標 → 間歇紅燈。
        // 本測試算出的原始機率已達 1.0（detect 90、Hiding 20 × 權重 0.5、bonus 20），
        // 只把上限拉到 1.0 即可讓 `roll <= 1.0` 恆真（roll ∈ [0,1)），具決定性。
        // production 預設 0.95 不動。
        world.insert_resource(DetectingHiddenConfig {
            max_success_chance: 1.0,
            ..Default::default()
        });
        let (detector, mut detector_rx) = spawn_player(
            &mut world,
            1,
            0x0000_1001,
            "Detector",
            Vec3::new(100.0, 100.0, 0.0),
            make_skill_set(&[(SkillId::DetectingHidden, "Detecting Hidden", 90.0)]),
        );
        // 技能 90 => scan_radius = 4 + 90/15 = 10 格
        // 目標點 (105, 100)，在施法距離 5 <= 10 內
        let (hidden_near, _near_rx) = spawn_player(
            &mut world,
            2,
            0x0000_1002,
            "HiddenNear",
            Vec3::new(108.0, 100.0, 0.0),
            make_skill_set(&[(SkillId::Hiding, "Hiding", 20.0)]),
        );
        if let Some(mut m) = world.get_mut::<Mobile>(hidden_near) {
            m.set_hidden(true, 4);
        }

        // 範圍外隱身目標：(130, 100) 距離目標點 (105, 100) 為 25 > 10
        let (hidden_far, _far_rx) = spawn_player(
            &mut world,
            3,
            0x0000_1003,
            "HiddenFar",
            Vec3::new(130.0, 100.0, 0.0),
            make_skill_set(&[(SkillId::Hiding, "Hiding", 20.0)]),
        );
        if let Some(mut m) = world.get_mut::<Mobile>(hidden_far) {
            m.set_hidden(true, 4);
        }

        // 周邊觀察者：距離 (108, 100) 僅 2 格
        let (_observer, mut observer_rx) = spawn_player(
            &mut world,
            4,
            0x0000_1004,
            "Observer",
            Vec3::new(110.0, 100.0, 0.0),
            SkillSet::new(),
        );

        // 範圍內陷阱箱
        let trap_near = world
            .spawn((
                Transform {
                    position: Vec3::new(106.0, 102.0, 0.0),
                    map_id: 0,
                    ..Default::default()
                },
                TrapComponent::new(10.0),
            ))
            .id();

        // 1. 透過 0x12 SkillDispatchQueue 觸發 DetectingHidden
        world
            .resource_mut::<SkillDispatchQueue>()
            .push(SkillDispatchRequest {
                entity: detector,
                player_serial: 0x0000_1001,
                kind: SkillDispatchKind::UseSkill {
                    skill_id: SkillId::DetectingHidden.as_u16(),
                },
            });
        use_skill_dispatch_system(&mut world);

        assert!(
            world
                .get::<GlobalSkillCooldown>(detector)
                .is_some_and(|cd| cd.is_on_cooldown(std::time::Instant::now())),
            "使用 DetectingHidden 應啟動全域冷卻"
        );

        let pkts = drain_packets(&mut detector_rx);
        let cursor_id = pkts
            .iter()
            .find_map(|p| match p {
                UoPacket::TargetRequest { cursor_id, .. } => Some(*cursor_id),
                _ => None,
            })
            .expect("應下發 0x6C TargetRequest 封包");

        // 清空觀察者積壓封包
        let _ = drain_packets(&mut observer_rx);

        // 2. 回傳 0x6C 目標座標 (105, 100)
        let handled = dispatch_target_response_in_world(
            &mut world,
            SessionId(1),
            0x0000_1001,
            RawTargetResponse {
                cursor_target: 1,
                cursor_id,
                cursor_flags: 0,
                target_serial: 0,
                x: 105,
                y: 100,
                z: 0,
                graphic: 0,
            },
        );
        assert!(handled, "0x6C 回呼應被 TargetCursorRegistry 受理");

        assert!(
            !world
                .get::<Mobile>(hidden_near)
                .is_some_and(Mobile::is_hidden),
            "範圍內隱身目標應已顯形"
        );
        assert!(
            world
                .get::<Mobile>(hidden_far)
                .is_some_and(Mobile::is_hidden),
            "範圍外隱身目標應維持隱藏"
        );
        assert!(
            world
                .get::<TrapComponent>(trap_near)
                .is_some_and(|t| t.detected),
            "範圍內陷阱應已被偵測標記"
        );

        let observer_pkts = drain_packets(&mut observer_rx);
        assert!(
            observer_pkts.iter().any(|p| matches!(
                p,
                UoPacket::DrawObject { serial, status_flags, .. }
                if *serial == 0x0000_1002 && (*status_flags & MOBILE_FLAG_HIDDEN) == 0
            )),
            "顯形後應向周邊觀察者發送含非隱藏旗標的 0x78 DrawObject，實際: {:?}",
            observer_pkts
        );
        assert!(
            !observer_pkts.iter().any(|p| matches!(
                p,
                UoPacket::DrawObject { serial, .. } if *serial == 0x0000_1003
            )),
            "範圍外目標不應被同步顯形"
        );
    }

    #[test]
    fn failed_check_or_out_of_range_does_not_reveal_hidden_targets() {
        let mut world = setup_world_with_bridge();
        let (detector, _detector_rx) = spawn_player(
            &mut world,
            10,
            0x0000_2001,
            "NoviceDetector",
            Vec3::new(200.0, 200.0, 0.0),
            make_skill_set(&[(SkillId::DetectingHidden, "Detecting Hidden", 30.0)]),
        );
        let (hidden_target, _target_rx) = spawn_player(
            &mut world,
            11,
            0x0000_2002,
            "MasterHider",
            Vec3::new(202.0, 200.0, 0.0),
            make_skill_set(&[(SkillId::Hiding, "Hiding", 100.0)]),
        );
        if let Some(mut m) = world.get_mut::<Mobile>(hidden_target) {
            m.set_hidden(true, 5);
        }
        let (_observer, mut observer_rx) = spawn_player(
            &mut world,
            12,
            0x0000_2003,
            "Observer",
            Vec3::new(203.0, 200.0, 0.0),
            SkillSet::new(),
        );
        let _ = drain_packets(&mut observer_rx);

        // 1. 檢定失敗（fixed_roll = 0.99 > max_success_chance）
        let outcome =
            execute_detect_hidden_at_with_roll(&mut world, detector, 0, 202, 200, Some(0.99))
                .expect("座標合法時應回傳 Outcome");
        assert!(outcome.revealed_entities.is_empty(), "檢定失敗時不應顯形");
        assert!(
            world
                .get::<Mobile>(hidden_target)
                .is_some_and(Mobile::is_hidden),
            "檢定失敗時目標應維持隱藏"
        );
        assert!(
            drain_packets(&mut observer_rx).is_empty(),
            "檢定失敗時不應向觀察者發送顯形封包"
        );

        // 2. 施放目標座標超距（距離 20 > max_cast_range_tiles 10）
        let err = execute_detect_hidden_at_with_roll(&mut world, detector, 0, 220, 200, Some(0.0))
            .expect_err("超距目標應回傳 OutOfRange");
        assert_eq!(err, DetectHiddenRejectReason::OutOfRange);
        assert!(
            world
                .get::<Mobile>(hidden_target)
                .is_some_and(Mobile::is_hidden),
            "超距時目標不應被誤顯形"
        );
    }

    #[test]
    fn disabled_caster_state_rejects_detect_hidden() {
        let mut world = setup_world_with_bridge();
        let (detector, _rx) = spawn_player(
            &mut world,
            20,
            0x0000_3001,
            "ParalyzedDetector",
            Vec3::new(50.0, 50.0, 0.0),
            make_skill_set(&[(SkillId::DetectingHidden, "Detecting Hidden", 80.0)]),
        );
        world
            .entity_mut(detector)
            .insert(ParalyzeState::new(0, 5_000));

        let err = execute_detect_hidden_at_with_roll(&mut world, detector, 0, 50, 50, Some(0.0))
            .expect_err("麻痺狀態下應拒絕執行 Detecting Hidden");
        assert!(matches!(
            err,
            DetectHiddenRejectReason::InvalidCasterState(_)
        ));
    }
}
