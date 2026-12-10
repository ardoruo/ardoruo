use bevy_ecs::message::MessageReader;
use bevy_ecs::prelude::*;
use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use crate::core::ecs::components::Transform;
use crate::core::ecs::events::SkillUsedEvent;
use crate::core::ecs::systems::skill::*;
use crate::core::ecs::systems::vendor::{deduct_gold, deposit_carried_gold, player_carried_gold};
use crate::core::ecs::systems::world_objects::send_sys_message;
use crate::core::network_bridge::{EcsNetworkBridge, EcsToNetEvent, SessionId, SessionLink};
use crate::infra::game_config::GameRuntimeConfig;
use crate::network::codec::{SkillEntryInfo, UoPacket};

#[derive(Component, Debug, Clone)]
pub struct SkillLearning {
    pub experience: f32,
    pub next_level_threshold: f32,
    pub learning_rate: f32,
    pub last_gain_time: Instant,
    pub gain_cooldown: Duration,
}

impl Default for SkillLearning {
    fn default() -> Self {
        Self {
            experience: 0.0,
            next_level_threshold: 100.0,
            learning_rate: 1.0,
            last_gain_time: Instant::now(),
            gain_cooldown: Duration::from_secs(10),
        }
    }
}

impl SkillLearning {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn can_gain_experience(&self) -> bool {
        self.last_gain_time.elapsed() >= self.gain_cooldown
    }

    pub fn add_experience(&mut self, amount: f32) -> bool {
        if !self.can_gain_experience() {
            return false;
        }

        let adjusted_amount = amount * self.learning_rate;
        self.experience += adjusted_amount;
        self.last_gain_time = Instant::now();

        true
    }

    pub fn check_level_up(&mut self) -> bool {
        if self.experience >= self.next_level_threshold {
            self.experience -= self.next_level_threshold;
            self.next_level_threshold *= 1.1;
            return true;
        }
        false
    }

    pub fn get_progress(&self) -> f32 {
        self.experience / self.next_level_threshold
    }

    pub fn set_learning_rate(&mut self, rate: f32) {
        self.learning_rate = rate.max(0.0).min(5.0);
    }

    pub fn reset_cooldown(&mut self) {
        // 将 last_gain_time 设置为足够早的时间，确保冷却时间已过
        self.last_gain_time = Instant::now() - Duration::from_secs(11);
    }
}

#[derive(Component, Debug, Clone)]
pub struct SkillTrainer {
    pub trainer_id: u32,
    pub available_skills: Vec<SkillId>,
    pub training_cost_multiplier: f32,
    pub max_skill_level: f32,
}

impl Default for SkillTrainer {
    fn default() -> Self {
        Self {
            trainer_id: 0,
            available_skills: Vec::new(),
            training_cost_multiplier: 1.0,
            max_skill_level: 100.0,
        }
    }
}

impl SkillTrainer {
    pub fn new(trainer_id: u32) -> Self {
        Self {
            trainer_id,
            ..Default::default()
        }
    }

    pub fn can_train_skill(&self, skill_id: SkillId, current_level: f32) -> bool {
        self.available_skills.contains(&skill_id) && current_level < self.max_skill_level
    }

    pub fn calculate_training_cost(&self, skill_id: SkillId, current_level: f32) -> u32 {
        let base_cost = 100;
        let level_factor = (current_level / 10.0).ceil() as u32;
        let skill_factor = match skill_id {
            SkillId::Magery => 2,
            SkillId::Blacksmithing => 2,
            SkillId::Tailoring => 2,
            SkillId::Alchemy => 2,
            _ => 1,
        };
        base_cost * level_factor * skill_factor
    }
}

#[derive(Component, Debug, Clone)]
pub struct SkillBook {
    pub book_id: u32,
    pub skill_id: SkillId,
    pub skill_level_required: f32,
    pub skill_level_granted: f32,
    pub uses_remaining: u8,
}

impl SkillBook {
    pub fn new(book_id: u32, skill_id: SkillId) -> Self {
        Self {
            book_id,
            skill_id,
            skill_level_required: 0.0,
            skill_level_granted: 30.0,
            uses_remaining: 1,
        }
    }

    pub fn can_use(&self, current_skill_level: f32) -> bool {
        self.uses_remaining > 0 && current_skill_level >= self.skill_level_required
    }

    pub fn use_book(&mut self) -> bool {
        if self.uses_remaining == 0 {
            return false;
        }
        self.uses_remaining -= 1;
        true
    }
}

#[derive(Resource, Default)]
pub struct SkillLearningConfig {
    pub base_gain_chance: f32,
    pub gain_difficulty_modifier: f32,
    pub max_skill_gain_per_use: f32,
    pub min_skill_gain_per_use: f32,
    pub skill_decay_rate: f32,
    pub skill_decay_interval: Duration,
}

impl SkillLearningConfig {
    pub fn new() -> Self {
        Self {
            base_gain_chance: 0.1,
            gain_difficulty_modifier: 1.0,
            max_skill_gain_per_use: 0.5,
            min_skill_gain_per_use: 0.1,
            skill_decay_rate: 0.01,
            skill_decay_interval: Duration::from_secs(3600),
        }
    }
}

/// [W-26] 技能熟練度成長系統：消費 `SkillUsedEvent`，依「技能鎖定（Up）／單項上限／
/// 總技能上限（700）／成長機率隨技能值遞減／可選 SkillLearning 冷卻」規則結算漲點，
/// 並於每次技能使用後對綁定會話下發 `0x3A SendSkills` 即時同步客戶端技能表。
/// 僅掛有 `SessionLink` 的玩家實體參與結算（NPC 不漲點）。
pub fn skill_gain_system(
    mut skill_users: Query<(&mut SkillSet, Option<&mut SkillLearning>, &SessionLink)>,
    mut skill_events: MessageReader<SkillUsedEvent>,
    config: Option<Res<SkillLearningConfig>>,
    runtime_config: Option<Res<GameRuntimeConfig>>,
    mut bridge: ResMut<EcsNetworkBridge>,
) {
    // SkillLearningConfig 未插入時退回預設參數（避免排程期 Res 缺失 panic）
    let default_config = SkillLearningConfig::new();
    let config = config.as_deref().unwrap_or(&default_config);
    // Web 管理後台可熱套用的技能成長倍率（未插入資源時退回 1.0）
    let gain_multiplier = runtime_config
        .as_deref()
        .map(|cfg| cfg.skill_gain_multiplier.max(0.0))
        .unwrap_or(1.0);

    for event in skill_events.read() {
        let Ok((mut skill_set, mut learning, link)) = skill_users.get_mut(event.caster) else {
            continue;
        };

        let skill_id = SkillId::from(event.skill_id);
        let Some(skill) = skill_set.get_skill(skill_id) else {
            continue;
        };

        // 冷卻判定：僅在玩家掛有 SkillLearning 組件時依其冷卻節流
        let learning_ready = match learning.as_deref() {
            Some(learning) => learning.can_gain_experience(),
            None => true,
        };

        // 鎖定（非 Up）或已達單項上限者不成長
        if skill.can_gain() && learning_ready {
            // 成長機率隨技能值遞減（base_chance × 難度係數）
            let difficulty = 1.0 - (skill.value / 200.0);
            let gain_chance =
                config.base_gain_chance * difficulty * config.gain_difficulty_modifier;

            if rand::random::<f32>() < gain_chance {
                let base_amount = config.min_skill_gain_per_use
                    + (config.max_skill_gain_per_use - config.min_skill_gain_per_use)
                        * rand::random::<f32>();
                // 走 SkillSet::gain_skill：尊重單項鎖定／上限與總技能上限
                if skill_set.gain_skill(skill_id, base_amount * gain_multiplier) {
                    if let Some(learning) = learning.as_deref_mut() {
                        learning.add_experience(base_amount * 10.0);
                        if learning.check_level_up() {
                            let _ = skill_set.gain_skill(skill_id, 0.1);
                        }
                    }
                }
            }
        }

        // 任何技能使用後同步 0x3A，確保客戶端技能表即時反映（含法術直加的漲點）
        let packet = build_send_skills_packet(&*skill_set);
        let _ = bridge.send_event(link.session_id, EcsToNetEvent::SendPacket(packet));
    }
}

pub fn skill_decay_system(mut skill_users: Query<&mut SkillSet>, config: Res<SkillLearningConfig>) {
    for mut skill_set in skill_users.iter_mut() {
        for (_, skill) in skill_set.skills.iter_mut() {
            if skill.lock_state == SkillLockState::Down && skill.value > 0.0 {
                let decay_amount = config.skill_decay_rate * skill.value;
                skill.lose(decay_amount);
            }
        }
    }
}

/// 玩家向訓練師發出的訓練請求，由語音指令路由排入佇列，由 `skill_training_system` 依序處理。
#[derive(Resource, Default)]
pub struct PendingTrainRequest {
    pub requests: VecDeque<TrainRequest>,
}

/// 單筆訓練請求。
pub struct TrainRequest {
    pub player_entity: Entity,
    pub session_id: SessionId,
    pub player_serial: u32,
    /// `None` 表示列出附近訓練師可教授的技能；`Some(名稱)` 表示指定技能付費訓練。
    pub skill_name: Option<String>,
}

/// 訓練錯誤：不 Panic，由呼叫者記錄並回送系統訊息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrainError {
    UnknownSkill,
    NoTrainerNearby,
    AlreadyAtCap,
    InsufficientGold { have: u32, need: u32 },
    SkillNotLearned,
}

impl std::fmt::Display for TrainError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TrainError::UnknownSkill => write!(f, "未知的技能名稱"),
            TrainError::NoTrainerNearby => write!(f, "附近沒有可教授該技能的訓練師"),
            TrainError::AlreadyAtCap => write!(f, "該技能已達訓練上限 30.0"),
            TrainError::InsufficientGold { have, need } => {
                write!(f, "金幣不足：需要 {need}，身上只有 {have}")
            }
            TrainError::SkillNotLearned => write!(f, "尚未習得該技能"),
        }
    }
}

/// 訓練結果。
#[derive(Debug, Clone, PartialEq)]
pub enum TrainOutcome {
    Listed {
        count: usize,
    },
    Trained {
        skill_id: u16,
        new_value: f32,
        cost: u32,
    },
}

/// 訓練上限：訓練師僅能將技能提升至 30.0。
pub const TRAIN_SKILL_CAP: f32 = 30.0;
/// 訓練單價：每提升 1 點技能消耗 10 金幣。
pub const TRAIN_COST_PER_POINT: u32 = 10;
/// 訓練師可交互的最大磚塊距離。
pub const TRAIN_RANGE: i32 = 2;

/// 計算將技能從 `current` 提升至上限 30.0 所需的點數與金幣費用。
pub fn training_cost_for_cap(current: f32) -> (u32, u32) {
    let points = if current >= TRAIN_SKILL_CAP {
        0
    } else {
        (TRAIN_SKILL_CAP - current).ceil().max(0.0) as u32
    };
    (points, points.saturating_mul(TRAIN_COST_PER_POINT))
}

/// 解析 `train` 語音指令。
/// - `train` 單獨使用 → 列出附近訓練師可教授的技能（`skill_name = None`）。
/// - `train <名稱>` → 付費訓練指定技能（`skill_name = Some(名稱)`）。
/// 非 `train` 開頭的輸入回傳 `None`，由呼叫者繼續廣播。
pub fn parse_train_command(text: &str) -> Option<(Option<String>, bool)> {
    let mut words = text.split_whitespace();
    match (words.next(), words.next(), words.next()) {
        (Some(first), None, _) if first.eq_ignore_ascii_case("train") => Some((None, true)),
        (Some(first), Some(skill), None) if first.eq_ignore_ascii_case("train") => {
            Some((Some(skill.to_string()), false))
        }
        _ => None,
    }
}

/// 從 `SkillSet` 建構 `0x3A SendSkills` 封包（僅同步該角色已習得的技能）。
pub fn build_send_skills_packet(skill_set: &SkillSet) -> UoPacket {
    let mut skills: Vec<SkillEntryInfo> = Vec::with_capacity(skill_set.skills.len());
    for skill in skill_set.skills.values() {
        let scaled = (skill.value.clamp(0.0, 6553.5) * 10.0).round() as u16;
        let cap_scaled = (skill.cap.clamp(0.0, 6553.5) * 10.0).round() as u16;
        let lock = match skill.lock_state {
            SkillLockState::Up => 0,
            SkillLockState::Down => 1,
            SkillLockState::Locked => 2,
        };
        skills.push(SkillEntryInfo {
            skill_id: skill_id_to_u16(skill.id),
            value: scaled,
            base_value: scaled,
            lock,
            cap: cap_scaled,
        });
    }
    UoPacket::SendSkills { skills }
}

/// 下發技能同步封包給指定會話（重新讀取玩家 `SkillSet` 建構 `0x3A`；無橋接資源則靜默略過）。
fn send_skills_sync(world: &mut World, session_id: SessionId, player_entity: Entity) {
    let packet = world
        .get::<SkillSet>(player_entity)
        .map(build_send_skills_packet);
    if let Some(packet) = packet {
        if let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>() {
            let _ = bridge.send_event(session_id, EcsToNetEvent::SendPacket(packet));
        }
    }
}

/// 列出附近訓練師可教授的技能與費用，並回送系統訊息。
fn list_nearby_trainer_skills(world: &mut World, session_id: SessionId, player_entity: Entity) {
    let player_pos = world.get::<Transform>(player_entity).map(|t| {
        (
            t.map_id,
            t.position.x.round() as i32,
            t.position.y.round() as i32,
        )
    });
    let Some((map_id, px, py)) = player_pos else {
        let _ = send_sys_message(world, session_id, "無法取得你的位置或技能資料。");
        return;
    };

    // 複製玩家技能現值，避免在查詢訓練師期間長期借用世界
    let mut skill_values: HashMap<SkillId, f32> = HashMap::new();
    if let Some(skill_set) = world.get::<SkillSet>(player_entity) {
        for (id, skill) in &skill_set.skills {
            skill_values.insert(*id, skill.value);
        }
    }

    let mut entries: Vec<(SkillId, u32)> = Vec::new();
    for (trainer, trainer_transform) in world
        .query_filtered::<(&SkillTrainer, &Transform), With<SkillTrainer>>()
        .iter(world)
    {
        if trainer_transform.map_id != map_id {
            continue;
        }
        let tx = trainer_transform.position.x.round() as i32;
        let ty = trainer_transform.position.y.round() as i32;
        if (tx - px).abs() > TRAIN_RANGE || (ty - py).abs() > TRAIN_RANGE {
            continue;
        }
        for &skill_id in &trainer.available_skills {
            // 僅列出玩家已習得且尚未達訓練上限的技能
            let Some(&current) = skill_values.get(&skill_id) else {
                continue;
            };
            if current >= TRAIN_SKILL_CAP {
                continue;
            }
            let (_points, cost) = training_cost_for_cap(current);
            if !entries.iter().any(|(id, _)| *id == skill_id) {
                entries.push((skill_id, cost));
            }
        }
    }

    if entries.is_empty() {
        let _ = send_sys_message(world, session_id, "附近沒有訓練師可教授尚未達上限的技能。");
        return;
    }

    let mut text = "附近訓練師可教授的技能（每點 10 金幣，上限 30.0）：\n".to_string();
    for (skill_id, cost) in entries {
        text.push_str(&format!(
            "- {}：約需 {} 金幣\n",
            uo_skill_name(skill_id_to_u16(skill_id)),
            cost
        ));
    }
    text.push_str("使用 `train <技能名稱>` 付費訓練。");
    let _ = send_sys_message(world, session_id, &text);
}

/// 執行單筆付費技能訓練：扣款、提升技能至上限 30.0、同步 `0x3A`。
/// 費用 = 需補足點數（向上取整）× 每點 10 金幣；金幣不足時不扣款、直接失敗，不 Panic。
pub fn process_train_request(
    world: &mut World,
    session_id: SessionId,
    player_entity: Entity,
    player_serial: u32,
    skill_name: &str,
) -> Result<TrainOutcome, TrainError> {
    let skill_id = skill_id_from_name(skill_name).ok_or(TrainError::UnknownSkill)?;

    // 1. 讀取玩家位置（借用即取即放）
    let player_pos = world.get::<Transform>(player_entity).map(|t| {
        (
            t.map_id,
            t.position.x.round() as i32,
            t.position.y.round() as i32,
        )
    });
    let Some((map_id, px, py)) = player_pos else {
        return Err(TrainError::SkillNotLearned);
    };

    // 2. 附近必須有訓練師教授此技能
    let trainer_available = world
        .query_filtered::<(&SkillTrainer, &Transform), With<SkillTrainer>>()
        .iter(world)
        .any(|(trainer, trainer_transform)| {
            if trainer_transform.map_id != map_id {
                return false;
            }
            let tx = trainer_transform.position.x.round() as i32;
            let ty = trainer_transform.position.y.round() as i32;
            if (tx - px).abs() > TRAIN_RANGE || (ty - py).abs() > TRAIN_RANGE {
                return false;
            }
            trainer.available_skills.contains(&skill_id)
        });
    if !trainer_available {
        return Err(TrainError::NoTrainerNearby);
    }

    // 3. 技能必須已習得且未達訓練上限
    let current = match world.get::<SkillSet>(player_entity) {
        Some(set) => set.get_skill_value(skill_id),
        None => return Err(TrainError::SkillNotLearned),
    };
    let learned = world
        .get::<SkillSet>(player_entity)
        .is_some_and(|set| set.get_skill(skill_id).is_some());
    if !learned {
        return Err(TrainError::SkillNotLearned);
    }
    if current >= TRAIN_SKILL_CAP {
        return Err(TrainError::AlreadyAtCap);
    }
    let (_points, cost) = training_cost_for_cap(current);

    // 4. 金幣不足直接失敗，不扣款
    let available = player_carried_gold(world, player_entity);
    if available < cost {
        return Err(TrainError::InsufficientGold {
            have: available,
            need: cost,
        });
    }

    // 5. 扣款（deduct_gold 隨身優先、失敗自動回滾、不 Panic）
    if deduct_gold(world, player_entity, player_serial, cost).is_err() {
        return Err(TrainError::InsufficientGold {
            have: available,
            need: cost,
        });
    }

    // 6. 將技能提升至上限；若技能表異常遺失則退回已扣金幣
    let trained = world
        .get_mut::<SkillSet>(player_entity)
        .and_then(|mut set| {
            set.get_skill_mut(skill_id).map(|skill| {
                skill.value = TRAIN_SKILL_CAP;
                skill.value
            })
        });
    let Some(new_value) = trained else {
        let _ = deposit_carried_gold(world, player_entity, cost as u16);
        return Err(TrainError::SkillNotLearned);
    };

    // 7. 同步 0x3A 技能封包
    send_skills_sync(world, session_id, player_entity);

    Ok(TrainOutcome::Trained {
        skill_id: skill_id_to_u16(skill_id),
        new_value,
        cost,
    })
}

/// 空殼補完：依序處理待處理的訓練請求。
pub fn skill_training_system(world: &mut World) {
    let mut requests: VecDeque<TrainRequest> = VecDeque::new();
    if let Some(mut queue) = world.get_resource_mut::<PendingTrainRequest>() {
        requests = std::mem::take(&mut queue.requests);
    }

    for req in requests {
        match req.skill_name {
            Some(ref skill_name) => {
                match process_train_request(
                    world,
                    req.session_id,
                    req.player_entity,
                    req.player_serial,
                    skill_name,
                ) {
                    Ok(TrainOutcome::Trained {
                        skill_id,
                        new_value,
                        cost,
                    }) => {
                        let _ = send_sys_message(
                            world,
                            req.session_id,
                            &format!(
                                "訓練完成：{} 已提升至 {:.1}，花費 {} 金幣。",
                                uo_skill_name(skill_id),
                                new_value,
                                cost
                            ),
                        );
                    }
                    Ok(TrainOutcome::Listed { .. }) => {}
                    Err(e) => {
                        let _ =
                            send_sys_message(world, req.session_id, &format!("訓練失敗：{}", e));
                    }
                }
            }
            None => {
                list_nearby_trainer_skills(world, req.session_id, req.player_entity);
            }
        }
    }
}

pub fn skill_book_usage_system(mut commands: Commands, books: Query<(Entity, &SkillBook)>) {
    for (entity, book) in books.iter() {
        if book.uses_remaining == 0 {
            commands.entity(entity).despawn();
            continue;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ecs::components::Item;
    use crate::core::ecs::systems::inventory::Container;
    use crate::core::entity_mapping::EntityMappingManager;
    use crate::core::item_network::{ITEM_ID_GOLD, PlayerEquipment};
    use glam::{Quat, Vec3};

    fn training_world(
        gold_amount: u16,
        skill_value: f32,
        with_trainer: bool,
        with_skill: bool,
    ) -> (World, Entity) {
        let mut world = World::new();
        world.insert_resource(EntityMappingManager::default());

        let player = world
            .spawn((
                Transform {
                    position: Vec3::new(1400.0, 1640.0, 0.0),
                    rotation: Quat::IDENTITY,
                    scale: 1.0,
                    map_id: 0,
                    facing: 0,
                },
                SkillSet::new(),
                PlayerEquipment::default(),
            ))
            .id();

        let bp = world
            .spawn(Container {
                items: Vec::new(),
                max_items: u16::MAX,
                max_weight: u16::MAX,
                current_weight: 0,
                is_locked: false,
            })
            .id();
        let gold = world
            .spawn(Item {
                item_id: ITEM_ID_GOLD,
                amount: gold_amount,
                weight: gold_amount,
                name: "Gold".to_string(),
                ..Item::default()
            })
            .id();
        world.get_mut::<Container>(bp).unwrap().items.push(gold);
        world.entity_mut(player).insert(PlayerEquipment {
            backpack_entity: Some(bp),
            backpack_serial: 0,
            layers: Vec::new(),
        });

        if with_skill {
            let mut skill_set = world.get_mut::<SkillSet>(player).unwrap();
            skill_set.add_skill(Skill::new(SkillId::Swordsmanship, "劍術"));
            let skill = skill_set
                .get_skill_mut(SkillId::Swordsmanship)
                .expect("劍術技能應已加入");
            skill.value = skill_value;
            skill.cap = 100.0;
        }

        if with_trainer {
            world.spawn((
                SkillTrainer {
                    trainer_id: 1,
                    available_skills: vec![SkillId::Swordsmanship],
                    training_cost_multiplier: 1.0,
                    max_skill_level: 100.0,
                },
                Transform {
                    position: Vec3::new(1401.0, 1641.0, 0.0),
                    rotation: Quat::IDENTITY,
                    scale: 1.0,
                    map_id: 0,
                    facing: 0,
                },
            ));
        }

        (world, player)
    }

    #[test]
    fn test_skill_learning_experience() {
        let mut learning = SkillLearning::new();
        assert_eq!(learning.experience, 0.0);

        // 重置冷却时间，确保可以立即获得经验
        learning.reset_cooldown();

        learning.add_experience(50.0);
        assert!(learning.experience > 0.0);

        let progress = learning.get_progress();
        assert!(progress >= 0.0 && progress <= 1.0);
    }

    #[test]
    fn test_skill_learning_level_up() {
        let mut learning = SkillLearning::new();
        learning.experience = 150.0;
        learning.next_level_threshold = 100.0;

        assert!(learning.check_level_up());
        assert!(learning.experience < 100.0);
        assert!(learning.next_level_threshold > 100.0);
    }

    #[test]
    fn test_skill_trainer_calculation() {
        let mut trainer = SkillTrainer::new(1);
        trainer.available_skills.push(SkillId::Swordsmanship);

        assert!(trainer.can_train_skill(SkillId::Swordsmanship, 50.0));
        assert!(!trainer.can_train_skill(SkillId::Magery, 50.0));

        let cost = trainer.calculate_training_cost(SkillId::Swordsmanship, 50.0);
        assert!(cost > 0);
    }

    #[test]
    fn test_skill_book_usage() {
        let mut book = SkillBook::new(1, SkillId::Magery);
        book.skill_level_required = 20.0;

        assert!(book.can_use(25.0));
        assert!(!book.can_use(15.0));

        assert!(book.use_book());
        assert_eq!(book.uses_remaining, 0);
        assert!(!book.use_book());
    }

    #[test]
    fn test_train_skill_to_cap_syncs_gold_and_skill() {
        let (mut world, player) = training_world(500, 10.0, true, true);

        let res = process_train_request(&mut world, SessionId(1), player, 1, "swordsmanship");
        let TrainOutcome::Trained {
            cost, new_value, ..
        } = res.unwrap()
        else {
            panic!("訓練應成功");
        };
        assert_eq!(cost, 200); // (30.0 - 10.0).ceil() = 20 點 × 10 金幣
        assert_eq!(new_value, 30.0);
        assert_eq!(
            world
                .get::<SkillSet>(player)
                .unwrap()
                .get_skill_value(SkillId::Swordsmanship),
            30.0
        );
        assert_eq!(player_carried_gold(&world, player), 300); // 500 - 200
    }

    #[test]
    fn test_train_insufficient_gold_no_deduction() {
        let (mut world, player) = training_world(50, 10.0, true, true);

        let res = process_train_request(&mut world, SessionId(1), player, 1, "swordsmanship");
        assert_eq!(
            res,
            Err(TrainError::InsufficientGold {
                have: 50,
                need: 200
            })
        );
        assert_eq!(player_carried_gold(&world, player), 50); // 未扣款
    }

    #[test]
    fn test_train_already_at_cap() {
        let (mut world, player) = training_world(500, 30.0, true, true);

        let res = process_train_request(&mut world, SessionId(1), player, 1, "swordsmanship");
        assert_eq!(res, Err(TrainError::AlreadyAtCap));
        assert_eq!(player_carried_gold(&world, player), 500);
    }

    #[test]
    fn test_train_unknown_skill() {
        let (mut world, player) = training_world(500, 10.0, true, true);

        let res = process_train_request(&mut world, SessionId(1), player, 1, "不存在的技能");
        assert_eq!(res, Err(TrainError::UnknownSkill));
    }

    #[test]
    fn test_train_no_trainer_nearby() {
        let (mut world, player) = training_world(500, 10.0, false, true);

        let res = process_train_request(&mut world, SessionId(1), player, 1, "swordsmanship");
        assert_eq!(res, Err(TrainError::NoTrainerNearby));
    }

    #[test]
    fn test_train_skill_not_learned() {
        let (mut world, player) = training_world(500, 0.0, true, false);

        let res = process_train_request(&mut world, SessionId(1), player, 1, "swordsmanship");
        assert_eq!(res, Err(TrainError::SkillNotLearned));
    }

    #[test]
    fn test_skill_training_system_runs_pending_request() {
        let (mut world, player) = training_world(500, 10.0, true, true);
        world.insert_resource(PendingTrainRequest {
            requests: VecDeque::from([TrainRequest {
                player_entity: player,
                session_id: SessionId(1),
                player_serial: 1,
                skill_name: Some("swordsmanship".to_string()),
            }]),
        });

        skill_training_system(&mut world);

        assert_eq!(
            world
                .get::<SkillSet>(player)
                .unwrap()
                .get_skill_value(SkillId::Swordsmanship),
            30.0
        );
    }

    #[test]
    fn test_skill_training_system_list_request_does_not_panic() {
        let (mut world, player) = training_world(500, 10.0, true, true);
        world.insert_resource(PendingTrainRequest {
            requests: VecDeque::from([TrainRequest {
                player_entity: player,
                session_id: SessionId(1),
                player_serial: 1,
                skill_name: None,
            }]),
        });

        // `train` 列表路徑僅回送系統訊息，不得 Panic。
        skill_training_system(&mut world);
    }
}
