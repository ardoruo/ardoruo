//! 隱身（Hiding）與潛行（Stealth）狀態、技能檢定與顯形同步系統（T-03-08）
//!
//! 職責：
//! - 透過 `0x12`（UseSkill）分派處理 [`SkillId::Hiding`]（21）與 [`SkillId::Stealth`]（47）。
//! - 依可設定參數 [`HidingStealthConfig`] 執行周圍敵對偵測、裝備重量限制與潛行步數上限計算。
//! - 透過 [`sync_mobile_hidden_state`] 同步隱身／顯形封包（`0x1D` / `0x77` / `0x78`）至周邊視野。
//! - 提供 [`reveal_hidden_entity`] 供移動步數耗盡、攻擊、施法與其他顯形動作立即解除隱身。
//!
//! # `[待確認規格]` 標註項目
//! - 周圍敵對偵測半徑公式：`hostile_base_radius - (hiding_skill / hostile_radius_skill_divisor)`，預設範圍 `2..=8` 格 `[待確認規格]`。
//! - Hiding 裝備重量限制：預設 `hiding_max_armor_weight = None`（僅於 Stealth 限制護甲重量，可依規格開啟）`[待確認規格]`。
//! - Stealth 護甲重量上限公式：`stealth_max_armor_weight_base + (stealth_skill / stealth_max_armor_weight_skill_divisor)`，預設 `40 + skill / 5` `[待確認規格]`。
//! - Stealth 步數上限公式：`(stealth_steps_base + stealth_skill / stealth_steps_skill_divisor - armor_weight / stealth_steps_weight_penalty_divisor).clamp(1, stealth_max_steps)` `[待確認規格]`。
//! - Stealth 隱身前置條件：`require_hidden_for_stealth`（預設 `false` 時允許 Hiding >= `stealth_min_hiding_skill` 直接進入潛行）`[待確認規格]`。
//! - 顯形動作清單：目前涵蓋潛行步數耗盡、發起攻擊（`PlayerAttackRequest`）、開始施法（`SpellEngine::begin_cast_with_source`）及使用其他主動技能（`reveal_on_other_skills`）；其餘互動（如開鎖、偷竊、講話、使用道具等）`[待確認規格]`。

use bevy_ecs::prelude::*;

use crate::core::ecs::components::{Mobile, Player, Tag, Transform};
use crate::core::ecs::systems::combat::{AttackTarget, CombatState, CombatStats};
use crate::core::ecs::systems::healer::GhostState;
use crate::core::ecs::systems::inventory::{Equipment, ItemWeight};
use crate::core::ecs::systems::item::ArmorStats;
use crate::core::ecs::systems::monster_ai::MonsterAiState;
use crate::core::ecs::systems::skill::use_skill_dispatch::UseSkillDispatcher;
use crate::core::ecs::systems::skill::{SkillId, SkillSet};
use crate::core::ecs::systems::world_objects::send_sys_message;
use crate::core::network_bridge::{EcsNetworkBridge, sync_mobile_hidden_state};

/// 隱身與潛行系統可設定參數（所有 `[待確認規格]` 數值皆集中於此並保留擴充點）
#[derive(Resource, Debug, Clone)]
pub struct HidingStealthConfig {
    /// `[待確認規格]` 隱身敵對偵測基礎半徑（格）
    pub hostile_base_radius: i32,
    /// `[待確認規格]` 隱身敵對偵測最小半徑（格）
    pub hostile_min_radius: i32,
    /// `[待確認規格]` Hiding 技能每多少點縮減 1 格敵對偵測半徑
    pub hostile_radius_skill_divisor: f32,
    /// `[待確認規格]` 執行 Hiding 所需最低技能值
    pub hiding_min_skill: f32,
    /// `[待確認規格]` Hiding 裝備（護甲）重量上限；`None` 表示不限制
    pub hiding_max_armor_weight: Option<u32>,
    /// `[待確認規格]` 未處於隱身狀態時，直接啟動 Stealth 所需之最低 Hiding 技能值
    pub stealth_min_hiding_skill: f32,
    /// `[待確認規格]` 是否強制要求必須先處於 `Mobile.hidden == true` 才可使用 Stealth
    pub require_hidden_for_stealth: bool,
    /// `[待確認規格]` 執行 Stealth 所需最低技能值
    pub stealth_min_skill: f32,
    /// `[待確認規格]` Stealth 護甲重量基礎上限
    pub stealth_max_armor_weight_base: u32,
    /// `[待確認規格]` Stealth 技能每多少點增加 1 點護甲重量上限
    pub stealth_max_armor_weight_skill_divisor: f32,
    /// `[待確認規格]` Stealth 基礎潛行步數
    pub stealth_steps_base: u32,
    /// `[待確認規格]` Stealth 技能每多少點增加 1 步潛行步數
    pub stealth_steps_skill_divisor: f32,
    /// `[待確認規格]` 護甲重量每多少點扣減 1 步潛行步數
    pub stealth_steps_weight_penalty_divisor: u32,
    /// `[待確認規格]` 潛行步數上限
    pub stealth_max_steps: u8,
    /// `[待確認規格]` 使用 Hiding/Stealth 以外的主動技能時是否立即顯形
    pub reveal_on_other_skills: bool,
}

impl Default for HidingStealthConfig {
    fn default() -> Self {
        Self {
            hostile_base_radius: 8,
            hostile_min_radius: 2,
            hostile_radius_skill_divisor: 20.0,
            hiding_min_skill: 0.0,
            hiding_max_armor_weight: None,
            stealth_min_hiding_skill: 25.0,
            require_hidden_for_stealth: false,
            stealth_min_skill: 0.0,
            stealth_max_armor_weight_base: 40,
            stealth_max_armor_weight_skill_divisor: 5.0,
            stealth_steps_base: 4,
            stealth_steps_skill_divisor: 8.0,
            stealth_steps_weight_penalty_divisor: 10,
            stealth_max_steps: 20,
            reveal_on_other_skills: true,
        }
    }
}

/// 觸發顯形的原因（`[待確認規格]`：完整顯形動作清單可持續擴充）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RevealReason {
    /// 潛行步數耗盡
    StealthStepsExhausted,
    /// 玩家發起攻擊
    Attack,
    /// 玩家開始施放法術
    CastSpell,
    /// 玩家使用其他主動技能
    UseSkill(SkillId),
    /// 明確／外部解除（例如偵測隱藏或系統強制顯形）
    Explicit,
}

/// 計算實體身上已裝備護甲的總重量（無 [`ItemWeight`] 時預設計為 1）。
pub fn total_armor_weight(world: &World, entity: Entity) -> u32 {
    world
        .get::<Equipment>(entity)
        .map(|eq| {
            eq.slots
                .values()
                .filter(|&&item_ent| world.get::<ArmorStats>(item_ent).is_some())
                .map(|&item_ent| {
                    world
                        .get::<ItemWeight>(item_ent)
                        .map_or(1, |w| u32::from(w.0))
                })
                .sum()
        })
        .unwrap_or(0)
}

/// 依 Hiding 技能等級計算周圍敵對偵測安全半徑（Chebyshev 距離）。
pub fn calculate_hostile_detection_radius(config: &HidingStealthConfig, hiding_skill: f32) -> i32 {
    let divisor = if config.hostile_radius_skill_divisor > 0.0 {
        config.hostile_radius_skill_divisor
    } else {
        20.0
    };
    let reduction = (hiding_skill.max(0.0) / divisor).floor() as i32;
    let min_r = config.hostile_min_radius.max(0);
    let max_r = config.hostile_base_radius.max(min_r);
    (max_r - reduction).clamp(min_r, max_r)
}

/// 依 Stealth 技能與護甲重量計算允許潛行步數；若護甲過重回傳 `0` 代表無法潛行。
pub fn calculate_stealth_steps(
    config: &HidingStealthConfig,
    stealth_skill: f32,
    armor_weight: u32,
) -> u8 {
    let weight_divisor = if config.stealth_max_armor_weight_skill_divisor > 0.0 {
        config.stealth_max_armor_weight_skill_divisor
    } else {
        5.0
    };
    let max_armor_weight = config.stealth_max_armor_weight_base
        + (stealth_skill.max(0.0) / weight_divisor).floor() as u32;
    if armor_weight > max_armor_weight {
        return 0;
    }

    let step_divisor = if config.stealth_steps_skill_divisor > 0.0 {
        config.stealth_steps_skill_divisor
    } else {
        8.0
    };
    let base_steps =
        config.stealth_steps_base + (stealth_skill.max(0.0) / step_divisor).floor() as u32;
    let penalty_divisor = config.stealth_steps_weight_penalty_divisor.max(1);
    let penalty = armor_weight / penalty_divisor;
    let max_steps = u32::from(config.stealth_max_steps.max(1));
    base_steps.saturating_sub(penalty).clamp(1, max_steps) as u8
}

fn is_entity_alive_for_detection(world: &World, entity: Entity) -> bool {
    if world.get::<GhostState>(entity).is_some() {
        return false;
    }
    if let Some(stats) = world.get::<CombatStats>(entity)
        && !stats.is_alive()
    {
        return false;
    }
    if let Some(player) = world.get::<Player>(entity)
        && player.hit_points == 0
    {
        return false;
    }
    true
}

fn is_hostile_to(world: &World, candidate: Entity, hider: Entity) -> bool {
    if let Some(tag) = world.get::<Tag>(candidate) {
        let lower = tag.0.as_str();
        if lower == "hostile" || lower == "monster" || lower == "enemy" {
            return true;
        }
    }
    if world.get::<MonsterAiState>(candidate).is_some() {
        return true;
    }
    if world
        .get::<CombatState>(candidate)
        .is_some_and(|state| state.in_combat)
    {
        return true;
    }
    world
        .get::<AttackTarget>(candidate)
        .is_some_and(|target| target.target == hider)
}

/// 檢查指定實體周圍 `radius`（Chebyshev 距離）內是否存在存活的敵對目標。
pub fn has_nearby_hostile(world: &mut World, entity: Entity, radius: i32) -> bool {
    let Some(hider_tr) = world.get::<Transform>(entity).cloned() else {
        return false;
    };
    let hx = hider_tr.position.x.round() as i32;
    let hy = hider_tr.position.y.round() as i32;

    let candidates: Vec<(Entity, glam::Vec3)> = {
        let mut query = world.query::<(Entity, &Transform)>();
        query
            .iter(world)
            .filter(|(e, tr)| *e != entity && tr.map_id == hider_tr.map_id)
            .map(|(e, tr)| (e, tr.position))
            .collect()
    };

    candidates.into_iter().any(|(other, pos)| {
        let ox = pos.x.round() as i32;
        let oy = pos.y.round() as i32;
        let dist = (hx - ox).abs().max((hy - oy).abs());
        dist <= radius
            && is_entity_alive_for_detection(world, other)
            && is_hostile_to(world, other, entity)
    })
}

fn notify_player(world: &mut World, entity: Entity, message: &str) {
    if let Some(session_id) = world
        .get_resource::<EcsNetworkBridge>()
        .and_then(|bridge| bridge.session_id_for_entity(entity))
    {
        send_sys_message(world, session_id, message);
    }
}

/// `0x12` 主動技能處理器：Hiding（21）
pub fn handle_use_hiding(
    world: &mut World,
    entity: Entity,
    _skill_id: SkillId,
) -> Result<(), String> {
    if world.get::<Mobile>(entity).is_none() || world.get::<Transform>(entity).is_none() {
        return Err("You cannot hide right now.".to_string());
    }
    if !is_entity_alive_for_detection(world, entity) {
        return Err("You cannot do that while dead.".to_string());
    }

    let config = world
        .get_resource::<HidingStealthConfig>()
        .cloned()
        .unwrap_or_default();

    let hiding_skill = world
        .get::<SkillSet>(entity)
        .map_or(0.0, |ss| ss.get_skill_value(SkillId::Hiding));
    if hiding_skill < config.hiding_min_skill {
        return Err("You fail to hide.".to_string());
    }

    if let Some(max_weight) = config.hiding_max_armor_weight {
        let armor_weight = total_armor_weight(world, entity);
        if armor_weight > max_weight {
            return Err("You are wearing too much armor to hide.".to_string());
        }
    }

    let radius = calculate_hostile_detection_radius(&config, hiding_skill);
    if has_nearby_hostile(world, entity, radius) {
        return Err("You can't seem to hide right now.".to_string());
    }

    if let Some(mut mobile) = world.get_mut::<Mobile>(entity) {
        mobile.set_hidden(true, 0);
    }
    sync_mobile_hidden_state(world, entity);
    notify_player(world, entity, "You have hidden yourself well.");
    Ok(())
}

/// `0x12` 主動技能處理器：Stealth（47）
pub fn handle_use_stealth(
    world: &mut World,
    entity: Entity,
    _skill_id: SkillId,
) -> Result<(), String> {
    let Some(is_currently_hidden) = world.get::<Mobile>(entity).map(Mobile::is_hidden) else {
        return Err("You cannot stealth right now.".to_string());
    };
    if !is_entity_alive_for_detection(world, entity) {
        return Err("You cannot do that while dead.".to_string());
    }

    let config = world
        .get_resource::<HidingStealthConfig>()
        .cloned()
        .unwrap_or_default();

    let (hiding_skill, stealth_skill) = world.get::<SkillSet>(entity).map_or((0.0, 0.0), |ss| {
        (
            ss.get_skill_value(SkillId::Hiding),
            ss.get_skill_value(SkillId::Stealth),
        )
    });

    if config.require_hidden_for_stealth && !is_currently_hidden {
        return Err("You must hide first.".to_string());
    }
    if !is_currently_hidden && hiding_skill < config.stealth_min_hiding_skill {
        return Err("You are not hidden well enough to become stealthy.".to_string());
    }
    if stealth_skill < config.stealth_min_skill {
        return Err("You fail in your attempt to move unnoticed.".to_string());
    }

    let armor_weight = total_armor_weight(world, entity);
    let steps = calculate_stealth_steps(&config, stealth_skill, armor_weight);
    if steps == 0 {
        return Err("You are wearing too much armor to move stealthily.".to_string());
    }

    if let Some(mut mobile) = world.get_mut::<Mobile>(entity) {
        mobile.set_hidden(true, steps);
    }
    sync_mobile_hidden_state(world, entity);
    notify_player(
        world,
        entity,
        &format!("You begin to move quietly ({} steps).", steps),
    );
    Ok(())
}

/// 若實體目前處於隱身／潛行狀態，立即解除隱身、將潛行步數歸零並同步周邊視野。
///
/// 回傳是否確實從隱身狀態切換為顯形。
pub fn reveal_hidden_entity(world: &mut World, entity: Entity, reason: RevealReason) -> bool {
    let was_hidden = match world.get_mut::<Mobile>(entity) {
        Some(mut mobile) if mobile.is_hidden() => {
            mobile.set_hidden(false, 0);
            true
        }
        _ => false,
    };
    if !was_hidden {
        return false;
    }

    sync_mobile_hidden_state(world, entity);
    if reason != RevealReason::Explicit {
        notify_player(world, entity, "You have been revealed!");
    }
    true
}

/// 將 Hiding 與 Stealth 主動處理器註冊至 [`UseSkillDispatcher`]。
pub fn register_hiding_stealth_handlers(dispatcher: &mut UseSkillDispatcher) {
    dispatcher.register_handler(SkillId::Hiding, handle_use_hiding);
    dispatcher.register_handler(SkillId::Stealth, handle_use_stealth);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    use glam::Vec3;
    use tokio::sync::mpsc;

    use crate::core::ecs::components::Item;
    use crate::core::ecs::systems::combat::CombatStats;
    use crate::core::ecs::systems::inventory::{EquipSlot, Equipment, ItemWeight};
    use crate::core::ecs::systems::item::{ArmorSlot, ArmorStats, ArmorType};
    use crate::core::ecs::systems::skill::Skill;
    use crate::core::ecs::systems::skill::use_skill_dispatch::use_skill_dispatch_system;
    use crate::core::ecs::systems::spell_engine::{
        CastSource, SpellEngine, SpellRegistry, spell_id_to_scroll_item_id,
    };
    use crate::core::entity_mapping::EntityMappingManager;
    use crate::core::item_network::ItemLocation;
    use crate::core::network_bridge::{
        EcsToNetEvent, MOBILE_FLAG_HIDDEN, NetToEcsCommand, NetToEcsSender, SessionId, SessionLink,
        SkillDispatchKind, SkillDispatchQueue, SkillDispatchRequest, UoAppearance,
        create_network_bridge, process_network_commands_in_world, step_mobile_stealth,
    };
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

    fn setup_world_with_bridge() -> (World, NetToEcsSender) {
        let (sender, bridge) = create_network_bridge(32, 32);
        let mut world = World::new();
        world.insert_resource(bridge);
        world.init_resource::<EntityMappingManager>();
        world.init_resource::<SkillDispatchQueue>();
        world.init_resource::<HidingStealthConfig>();
        world.init_resource::<UseSkillDispatcher>();
        (world, sender)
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
        let mut out = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            if let EcsToNetEvent::SendPacket(pkt) = ev {
                out.push(pkt);
            }
        }
        out
    }

    #[test]
    fn use_skill_0x12_hiding_succeeds_and_syncs_delete_object_to_observers() {
        let (mut world, _sender) = setup_world_with_bridge();
        let (hider, mut hider_rx) = spawn_player(
            &mut world,
            1,
            0x0000_1001,
            "Hider",
            Vec3::new(100.0, 100.0, 0.0),
            make_skill_set(&[(SkillId::Hiding, "Hiding", 80.0)]),
        );
        let (_observer, mut observer_rx) = spawn_player(
            &mut world,
            2,
            0x0000_1002,
            "Observer",
            Vec3::new(105.0, 100.0, 0.0),
            SkillSet::new(),
        );

        world
            .resource_mut::<SkillDispatchQueue>()
            .push(SkillDispatchRequest {
                entity: hider,
                player_serial: 0x0000_1001,
                kind: SkillDispatchKind::UseSkill {
                    skill_id: SkillId::Hiding.as_u16(),
                },
            });
        use_skill_dispatch_system(&mut world);

        assert!(
            world.get::<Mobile>(hider).is_some_and(Mobile::is_hidden),
            "0x12 Hiding 成功後應設定 Mobile.hidden = true"
        );

        let obs_pkts = drain_packets(&mut observer_rx);
        assert!(
            obs_pkts
                .iter()
                .any(|p| matches!(p, UoPacket::DeleteObject { serial } if *serial == 0x0000_1001)),
            "周邊觀察者應收到 0x1D DeleteObject，實際: {:?}",
            obs_pkts
        );

        let hider_pkts = drain_packets(&mut hider_rx);
        assert!(
            hider_pkts.iter().any(|p| matches!(
                p,
                UoPacket::UpdateMobile { serial, status_flags, .. }
                if *serial == 0x0000_1001 && (*status_flags & MOBILE_FLAG_HIDDEN) != 0
            )),
            "隱身者自己應收到含 0x80 旗標之 UpdateMobile，實際: {:?}",
            hider_pkts
        );
    }

    #[test]
    fn use_skill_0x12_hiding_blocks_nearby_hostile_and_armor_limit() {
        let (mut world, _sender) = setup_world_with_bridge();
        let (hider, _hider_rx) = spawn_player(
            &mut world,
            1,
            0x0000_1101,
            "Hider",
            Vec3::new(100.0, 100.0, 0.0),
            make_skill_set(&[(SkillId::Hiding, "Hiding", 40.0)]),
        );
        // 40.0 Hiding -> radius = 8 - (40 / 20) = 6 格；距離 5 格應被阻擋
        let hostile = world
            .spawn((
                Mobile::default(),
                CombatStats::default(),
                Tag("hostile".to_string()),
                Transform {
                    position: Vec3::new(105.0, 100.0, 0.0),
                    map_id: 0,
                    facing: 0,
                    ..Default::default()
                },
            ))
            .id();

        world
            .resource_mut::<SkillDispatchQueue>()
            .push(SkillDispatchRequest {
                entity: hider,
                player_serial: 0x0000_1101,
                kind: SkillDispatchKind::UseSkill {
                    skill_id: SkillId::Hiding.as_u16(),
                },
            });
        use_skill_dispatch_system(&mut world);
        assert!(
            !world.get::<Mobile>(hider).is_some_and(Mobile::is_hidden),
            "範圍內有敵對目標時不應隱身成功"
        );

        // 將敵對目標移至半徑外（7 格），並測試可設定護甲重量限制
        if let Some(mut tr) = world.get_mut::<Transform>(hostile) {
            tr.position.x = 107.0;
        }
        let heavy_armor = world
            .spawn((
                ArmorStats {
                    armor_type: ArmorType::Plate,
                    slot: ArmorSlot::Chest,
                    ..Default::default()
                },
                ItemWeight(25),
            ))
            .id();
        let mut eq = Equipment::default();
        let _ = eq.equip(EquipSlot::Chest, heavy_armor);
        world.entity_mut(hider).insert(eq);
        world
            .resource_mut::<HidingStealthConfig>()
            .hiding_max_armor_weight = Some(20);

        world
            .resource_mut::<SkillDispatchQueue>()
            .push(SkillDispatchRequest {
                entity: hider,
                player_serial: 0x0000_1101,
                kind: SkillDispatchKind::UseSkill {
                    skill_id: SkillId::Hiding.as_u16(),
                },
            });
        use_skill_dispatch_system(&mut world);
        assert!(
            !world.get::<Mobile>(hider).is_some_and(Mobile::is_hidden),
            "超出可設定護甲重量限制時不應隱身成功"
        );

        // 放寬護甲重量限制後應可成功隱身
        world
            .resource_mut::<HidingStealthConfig>()
            .hiding_max_armor_weight = Some(30);
        world
            .resource_mut::<SkillDispatchQueue>()
            .push(SkillDispatchRequest {
                entity: hider,
                player_serial: 0x0000_1101,
                kind: SkillDispatchKind::UseSkill {
                    skill_id: SkillId::Hiding.as_u16(),
                },
            });
        use_skill_dispatch_system(&mut world);
        assert!(
            world.get::<Mobile>(hider).is_some_and(Mobile::is_hidden),
            "無敵對且符合護甲限制時應成功隱身"
        );
    }

    #[test]
    fn use_skill_0x12_stealth_maintains_hidden_within_steps_and_reveals_at_zero() {
        let (mut world, _sender) = setup_world_with_bridge();
        let (stealther, mut stealther_rx) = spawn_player(
            &mut world,
            10,
            0x0000_2001,
            "Stealther",
            Vec3::new(200.0, 200.0, 0.0),
            make_skill_set(&[
                (SkillId::Hiding, "Hiding", 80.0),
                (SkillId::Stealth, "Stealth", 40.0),
            ]),
        );
        let (_observer, mut observer_rx) = spawn_player(
            &mut world,
            11,
            0x0000_2002,
            "Observer",
            Vec3::new(204.0, 200.0, 0.0),
            SkillSet::new(),
        );

        world
            .resource_mut::<SkillDispatchQueue>()
            .push(SkillDispatchRequest {
                entity: stealther,
                player_serial: 0x0000_2001,
                kind: SkillDispatchKind::UseSkill {
                    skill_id: SkillId::Stealth.as_u16(),
                },
            });
        use_skill_dispatch_system(&mut world);

        let steps = world
            .get::<Mobile>(stealther)
            .map(|m| m.allowed_stealth_steps)
            .unwrap_or(0);
        // 4 + (40 / 8) - 0 = 9 步
        assert_eq!(steps, 9);
        assert!(
            world
                .get::<Mobile>(stealther)
                .is_some_and(Mobile::is_hidden)
        );

        let _ = drain_packets(&mut observer_rx);
        let _ = drain_packets(&mut stealther_rx);

        // 前 steps - 1 步應維持隱身且不會對觀察者顯形
        for _ in 0..steps.saturating_sub(1) {
            assert!(step_mobile_stealth(&mut world, stealther));
            assert!(
                world
                    .get::<Mobile>(stealther)
                    .is_some_and(Mobile::is_hidden)
            );
            let obs_mid = drain_packets(&mut observer_rx);
            assert!(
                !obs_mid.iter().any(
                    |p| matches!(p, UoPacket::DrawObject { serial, .. } if *serial == 0x0000_2001)
                ),
                "步數未耗盡前不應向觀察者發送顯形 DrawObject"
            );
        }

        // 最後一步應立即顯形並發送 0x78 DrawObject
        assert!(!step_mobile_stealth(&mut world, stealther));
        assert!(
            world
                .get::<Mobile>(stealther)
                .is_some_and(|m| !m.hidden && m.allowed_stealth_steps == 0)
        );
        let obs_end = drain_packets(&mut observer_rx);
        assert!(
            obs_end.iter().any(|p| matches!(
                p,
                UoPacket::DrawObject { serial, status_flags, .. }
                if *serial == 0x0000_2001 && (*status_flags & MOBILE_FLAG_HIDDEN) == 0
            )),
            "步數歸零時應向觀察者發送不含 0x80 的 0x78 DrawObject，實際: {:?}",
            obs_end
        );
    }

    #[test]
    fn attack_and_cast_spell_immediately_reveal_hidden_player() {
        let (mut world, sender) = setup_world_with_bridge();
        let (attacker, mut attacker_rx) = spawn_player(
            &mut world,
            20,
            0x0000_3001,
            "Rogue",
            Vec3::new(300.0, 300.0, 0.0),
            make_skill_set(&[
                (SkillId::Hiding, "Hiding", 80.0),
                (SkillId::Stealth, "Stealth", 50.0),
                (SkillId::Magery, "Magery", 80.0),
            ]),
        );
        let (_target, mut target_rx) = spawn_player(
            &mut world,
            21,
            0x0000_3002,
            "Target",
            Vec3::new(302.0, 300.0, 0.0),
            SkillSet::new(),
        );

        // 1. 透過 0x12 Stealth 進入潛行後發起攻擊
        world
            .resource_mut::<SkillDispatchQueue>()
            .push(SkillDispatchRequest {
                entity: attacker,
                player_serial: 0x0000_3001,
                kind: SkillDispatchKind::UseSkill {
                    skill_id: SkillId::Stealth.as_u16(),
                },
            });
        use_skill_dispatch_system(&mut world);
        assert!(world.get::<Mobile>(attacker).is_some_and(Mobile::is_hidden));
        let _ = drain_packets(&mut target_rx);
        let _ = drain_packets(&mut attacker_rx);

        sender
            .try_send(NetToEcsCommand::PlayerAttackRequest {
                session_id: SessionId(20),
                attacker_serial: 0x0000_3001,
                target_serial: 0x0000_3002,
            })
            .expect("應成功排入攻擊請求");
        process_network_commands_in_world(&mut world);

        assert!(
            world
                .get::<Mobile>(attacker)
                .is_some_and(|m| !m.hidden && m.allowed_stealth_steps == 0),
            "發起攻擊後應立即解除隱身與潛行步數"
        );
        let pkts_after_attack = drain_packets(&mut target_rx);
        assert!(
            pkts_after_attack.iter().any(|p| matches!(
                p,
                UoPacket::DrawObject { serial, status_flags, .. }
                if *serial == 0x0000_3001 && (*status_flags & MOBILE_FLAG_HIDDEN) == 0
            )),
            "攻擊顯形後應向周邊發送 0x78 DrawObject，實際: {:?}",
            pkts_after_attack
        );

        // 2. 再次進入隱身後，透過 SpellEngine::begin_cast_with_source 施法應立即顯形
        // 先清空冷卻以在同一測試內再次測試
        if let Some(mut cd) = world.get_mut::<crate::core::ecs::systems::skill::use_skill_dispatch::GlobalSkillCooldown>(attacker) {
            cd.clear();
        }
        world
            .resource_mut::<SkillDispatchQueue>()
            .push(SkillDispatchRequest {
                entity: attacker,
                player_serial: 0x0000_3001,
                kind: SkillDispatchKind::UseSkill {
                    skill_id: SkillId::Hiding.as_u16(),
                },
            });
        use_skill_dispatch_system(&mut world);
        assert!(world.get::<Mobile>(attacker).is_some_and(Mobile::is_hidden));
        let _ = drain_packets(&mut target_rx);

        let registry =
            SpellRegistry::from_toml(include_str!("../../../../../data/spells_registry.toml"))
                .expect("測試用 spells_registry.toml 應解析成功");
        let engine = SpellEngine { registry };
        let scroll_entity = world
            .spawn((
                Item {
                    item_id: spell_id_to_scroll_item_id(1).expect("spell 1 應有對應捲軸"),
                    amount: 1,
                    ..Default::default()
                },
                ItemLocation::Backpack { owner: attacker },
            ))
            .id();
        engine
            .begin_cast_with_source(
                &mut world,
                attacker,
                1,
                None,
                CastSource::Scroll { scroll_entity },
            )
            .expect("捲軸施法應啟動成功");

        assert!(
            world
                .get::<Mobile>(attacker)
                .is_some_and(|m| !m.hidden && m.allowed_stealth_steps == 0),
            "施法開始後應立即解除隱身"
        );
        let pkts_after_cast = drain_packets(&mut target_rx);
        assert!(
            pkts_after_cast.iter().any(|p| matches!(
                p,
                UoPacket::DrawObject { serial, status_flags, .. }
                if *serial == 0x0000_3001 && (*status_flags & MOBILE_FLAG_HIDDEN) == 0
            )),
            "施法顯形後應向周邊發送 0x78 DrawObject，實際: {:?}",
            pkts_after_cast
        );
    }

    #[test]
    fn use_skill_0x12_stealth_rejects_overweight_armor_and_other_skill_reveals() {
        let (mut world, _sender) = setup_world_with_bridge();
        let (player, _rx) = spawn_player(
            &mut world,
            30,
            0x0000_4001,
            "HeavyStealther",
            Vec3::new(400.0, 400.0, 0.0),
            make_skill_set(&[
                (SkillId::Hiding, "Hiding", 80.0),
                (SkillId::Stealth, "Stealth", 50.0),
            ]),
        );

        // Stealth 50 -> max_armor_weight = 40 + (50 / 5) = 50；裝備 51 重量應被拒絕
        let heavy = world
            .spawn((
                ArmorStats {
                    armor_type: ArmorType::Plate,
                    slot: ArmorSlot::Chest,
                    ..Default::default()
                },
                ItemWeight(51),
            ))
            .id();
        let mut eq = Equipment::default();
        let _ = eq.equip(EquipSlot::Chest, heavy);
        world.entity_mut(player).insert(eq);

        world
            .resource_mut::<SkillDispatchQueue>()
            .push(SkillDispatchRequest {
                entity: player,
                player_serial: 0x0000_4001,
                kind: SkillDispatchKind::UseSkill {
                    skill_id: SkillId::Stealth.as_u16(),
                },
            });
        use_skill_dispatch_system(&mut world);
        assert!(
            !world.get::<Mobile>(player).is_some_and(Mobile::is_hidden),
            "護甲過重時不應進入潛行"
        );

        // 換回輕甲進入隱身後，使用其他主動技能應觸發顯形
        if let Some(mut weight) = world.get_mut::<ItemWeight>(heavy) {
            weight.0 = 10;
        }
        world
            .resource_mut::<SkillDispatchQueue>()
            .push(SkillDispatchRequest {
                entity: player,
                player_serial: 0x0000_4001,
                kind: SkillDispatchKind::UseSkill {
                    skill_id: SkillId::Stealth.as_u16(),
                },
            });
        use_skill_dispatch_system(&mut world);
        assert!(world.get::<Mobile>(player).is_some_and(Mobile::is_hidden));

        if let Some(mut cd) = world.get_mut::<crate::core::ecs::systems::skill::use_skill_dispatch::GlobalSkillCooldown>(player) {
            cd.clear();
        }
        world
            .resource_mut::<UseSkillDispatcher>()
            .register_handler(SkillId::Anatomy, |_: &mut World, _: Entity, _: SkillId| {
                Ok(())
            });
        world
            .resource_mut::<SkillDispatchQueue>()
            .push(SkillDispatchRequest {
                entity: player,
                player_serial: 0x0000_4001,
                kind: SkillDispatchKind::UseSkill {
                    skill_id: SkillId::Anatomy.as_u16(),
                },
            });
        use_skill_dispatch_system(&mut world);
        assert!(
            !world.get::<Mobile>(player).is_some_and(Mobile::is_hidden),
            "使用其他主動技能後應立即顯形"
        );
    }
}
