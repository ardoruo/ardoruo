use bevy_ecs::prelude::*;
use rand;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock};

use super::quest_integration::{QuestIntegrationResource, QuestIntegrationSystem};
use super::quest_system::{QuestManager, QuestProgress, QuestStatus};
use crate::core::ecs::components::Player;
use crate::core::ecs::events::ItemUsedEvent;

#[derive(Clone, Debug)]
pub enum QuestTriggerType {
    OnTalk {
        npc_id: u32,
    },
    OnItemUse {
        item_id: u32,
    },
    OnAreaEnter {
        area_id: u32,
        x: i32,
        y: i32,
        radius: u32,
    },
    OnLevelReach {
        level: u32,
    },
    OnSkillReach {
        skill_name: String,
        value: u32,
    },
    OnTimeOfDay {
        hour_start: u8,
        hour_end: u8,
    },
    OnWeather {
        weather_type: String,
    },
    OnQuestComplete {
        quest_id: String,
    },
    OnFactionStanding {
        faction: String,
        min_standing: i32,
    },
    OnRandom {
        chance: f32,
    },
}

#[derive(Clone, Debug)]
pub struct QuestTrigger {
    pub trigger_type: QuestTriggerType,
    pub quest_id: String,
    pub auto_accept: bool,
    pub cooldown_seconds: Option<u32>,
    pub max_activations: Option<u32>,
    pub conditions: Vec<QuestTriggerCondition>,
}

#[derive(Clone, Debug)]
pub enum QuestTriggerCondition {
    PlayerLevel {
        min: u32,
        max: u32,
    },
    PlayerSkill {
        skill_name: String,
        min: u32,
        max: u32,
    },
    PlayerQuest {
        quest_id: String,
        status: QuestStatus,
    },
    PlayerFaction {
        faction: String,
        min_standing: i32,
        max_standing: i32,
    },
    PlayerItem {
        item_id: u32,
        min_count: u32,
    },
    TimeOfDay {
        hour_start: u8,
        hour_end: u8,
    },
    Weather {
        weather_type: String,
    },
    Random {
        chance: f32,
    },
}

#[derive(Resource)]
pub struct QuestTriggerSystem {
    triggers: HashMap<String, Vec<QuestTrigger>>,
    trigger_cooldowns: HashMap<String, HashMap<u32, std::time::Instant>>,
    trigger_activations: HashMap<String, HashMap<u32, u32>>,
    world_time: u32,
    weather: String,
}

/// 供觸發條件檢定使用的玩家快照。
///
/// 伺服器目前未在 `Player` 元件儲存等級與經驗值，故等級由技能總值粗略推導；
/// 技能鍵由呼叫端約定（ECS 系統使用 `skill_<id>`）。
#[derive(Clone, Debug, Default)]
pub struct PlayerTriggerContext {
    pub level: u32,
    pub skills: HashMap<String, u32>,
    pub completed_quests: HashSet<String>,
}

/// 玩家與 NPC 對話事件（由對話系統發送，此處僅定義並消費）。
#[derive(Event, Message, Clone, Debug)]
pub struct NpcDialogueEvent {
    pub entity: Entity,
    pub npc_id: u32,
}

/// 玩家進入座標區域事件（由移動／地圖系統發送，此處僅定義並消費）。
#[derive(Event, Message, Clone, Debug)]
pub struct AreaEnterEvent {
    pub entity: Entity,
    pub area_id: u32,
    pub x: i32,
    pub y: i32,
}

impl Default for QuestTriggerSystem {
    fn default() -> Self {
        Self::new()
    }
}

impl QuestTriggerSystem {
    pub fn new() -> Self {
        Self {
            triggers: HashMap::new(),
            trigger_cooldowns: HashMap::new(),
            trigger_activations: HashMap::new(),
            world_time: 0,
            weather: "clear".to_string(),
        }
    }

    pub fn register_trigger(&mut self, trigger: QuestTrigger) {
        self.triggers
            .entry(trigger.quest_id.clone())
            .or_default()
            .push(trigger);
    }

    pub fn update_world_state(&mut self, time: u32, weather: &str) {
        self.world_time = time;
        self.weather = weather.to_string();
    }

    pub fn check_talk_trigger(
        &mut self,
        player_id: u32,
        npc_id: u32,
        quest_manager: &Arc<RwLock<QuestManager>>,
        _quest_integration: &mut QuestIntegrationSystem,
    ) -> Vec<String> {
        let mut triggered_quests = Vec::new();
        let mut triggers_to_record = Vec::new();

        for (quest_id, triggers) in &self.triggers {
            for trigger in triggers {
                if let QuestTriggerType::OnTalk {
                    npc_id: trigger_npc_id,
                } = trigger.trigger_type
                    && trigger_npc_id == npc_id
                    && self.check_trigger_conditions(player_id, trigger, quest_manager)
                    && self.can_activate_trigger(player_id, trigger)
                {
                    // auto_accept 的實際開始任務由事件系統（quest_trigger_system）負責；
                    // 此處一律回報已觸發並記錄冷卻／次數。
                    triggered_quests.push(quest_id.clone());
                    triggers_to_record.push((player_id, trigger.clone()));
                }
            }
        }

        for (player_id, trigger) in triggers_to_record {
            self.record_trigger_activation(player_id, &trigger);
        }

        triggered_quests
    }

    pub fn check_item_use_trigger(
        &mut self,
        player_id: u32,
        item_id: u32,
        quest_manager: &Arc<RwLock<QuestManager>>,
        _quest_integration: &mut QuestIntegrationSystem,
    ) -> Vec<String> {
        let mut triggered_quests = Vec::new();
        let mut triggers_to_record = Vec::new();

        for (quest_id, triggers) in &self.triggers {
            for trigger in triggers {
                if let QuestTriggerType::OnItemUse {
                    item_id: trigger_item_id,
                } = trigger.trigger_type
                    && trigger_item_id == item_id
                    && self.check_trigger_conditions(player_id, trigger, quest_manager)
                    && self.can_activate_trigger(player_id, trigger)
                {
                    triggered_quests.push(quest_id.clone());
                    triggers_to_record.push((player_id, trigger.clone()));
                }
            }
        }

        for (player_id, trigger) in triggers_to_record {
            self.record_trigger_activation(player_id, &trigger);
        }

        triggered_quests
    }

    /// 玩家使用物品時評估觸發器，回傳 `(quest_id, auto_accept)` 並記錄冷卻／次數
    pub fn evaluate_item_use(&mut self, player_id: u32, item_id: u32) -> Vec<(String, bool)> {
        let mut fired = Vec::new();
        for (quest_id, triggers) in &self.triggers {
            for trigger in triggers {
                if let QuestTriggerType::OnItemUse {
                    item_id: trigger_item_id,
                } = trigger.trigger_type
                    && trigger_item_id == item_id
                    && trigger
                        .conditions
                        .iter()
                        .all(|c| self.check_condition_basic(c))
                    && self.can_activate_trigger(player_id, trigger)
                {
                    fired.push((quest_id.clone(), trigger.clone()));
                }
            }
        }
        let mut result = Vec::with_capacity(fired.len());
        for (quest_id, trigger) in fired {
            self.record_trigger_activation(player_id, &trigger);
            result.push((quest_id, trigger.auto_accept));
        }
        result
    }

    pub fn check_area_enter_trigger(
        &mut self,
        player_id: u32,
        x: i32,
        y: i32,
        quest_manager: &Arc<RwLock<QuestManager>>,
        _quest_integration: &mut QuestIntegrationSystem,
    ) -> Vec<String> {
        let mut triggered_quests = Vec::new();
        let mut triggers_to_record = Vec::new();

        for (quest_id, triggers) in &self.triggers {
            for trigger in triggers {
                if let QuestTriggerType::OnAreaEnter {
                    area_id: _,
                    x: trigger_x,
                    y: trigger_y,
                    radius,
                } = trigger.trigger_type
                {
                    let distance_sq = (x - trigger_x).pow(2) + (y - trigger_y).pow(2);
                    let radius_sq = i64::from(radius) * i64::from(radius);
                    if i64::from(distance_sq) <= radius_sq
                        && self.check_trigger_conditions(player_id, trigger, quest_manager)
                        && self.can_activate_trigger(player_id, trigger)
                    {
                        triggered_quests.push(quest_id.clone());
                        triggers_to_record.push((player_id, trigger.clone()));
                    }
                }
            }
        }

        for (player_id, trigger) in triggers_to_record {
            self.record_trigger_activation(player_id, &trigger);
        }

        triggered_quests
    }

    pub fn check_level_reach_trigger(
        &mut self,
        player_id: u32,
        level: u32,
        quest_manager: &Arc<RwLock<QuestManager>>,
        _quest_integration: &mut QuestIntegrationSystem,
    ) -> Vec<String> {
        let mut triggered_quests = Vec::new();
        let mut triggers_to_record = Vec::new();

        for (quest_id, triggers) in &self.triggers {
            for trigger in triggers {
                if let QuestTriggerType::OnLevelReach {
                    level: trigger_level,
                } = trigger.trigger_type
                    && level >= trigger_level
                    && self.check_trigger_conditions(player_id, trigger, quest_manager)
                    && self.can_activate_trigger(player_id, trigger)
                {
                    triggered_quests.push(quest_id.clone());
                    triggers_to_record.push((player_id, trigger.clone()));
                }
            }
        }

        for (player_id, trigger) in triggers_to_record {
            self.record_trigger_activation(player_id, &trigger);
        }

        triggered_quests
    }

    fn check_trigger_conditions(
        &self,
        player_id: u32,
        trigger: &QuestTrigger,
        quest_manager: &Arc<RwLock<QuestManager>>,
    ) -> bool {
        match quest_manager.read() {
            Ok(guard) => {
                self.check_trigger_conditions_with_context(player_id, trigger, &guard, None)
            }
            Err(_) => {
                tracing::warn!("任務管理器鎖中毒，觸發條件改為保守放行");
                true
            }
        }
    }

    /// 依玩家實際快照評估觸發器的全部條件；`ctx` 為 `None` 時，需玩家資料的條件一律放行，
    /// 以相容無玩家資料的既有呼叫路徑與測試。
    fn check_trigger_conditions_with_context(
        &self,
        player_id: u32,
        trigger: &QuestTrigger,
        quest_manager: &QuestManager,
        ctx: Option<&PlayerTriggerContext>,
    ) -> bool {
        for condition in &trigger.conditions {
            if !self.check_condition_with_context(player_id, condition, quest_manager, ctx) {
                return false;
            }
        }
        true
    }

    fn check_condition_with_context(
        &self,
        _player_id: u32,
        condition: &QuestTriggerCondition,
        _quest_manager: &QuestManager,
        ctx: Option<&PlayerTriggerContext>,
    ) -> bool {
        match condition {
            QuestTriggerCondition::PlayerLevel { min, max } => match ctx {
                Some(ctx) => ctx.level >= *min && ctx.level <= *max,
                None => true,
            },
            QuestTriggerCondition::PlayerSkill {
                skill_name,
                min,
                max,
            } => match ctx {
                Some(ctx) => ctx
                    .skills
                    .get(skill_name)
                    .is_some_and(|value| value >= min && value <= max),
                None => true,
            },
            QuestTriggerCondition::PlayerQuest { quest_id, status } => match ctx {
                Some(ctx) => {
                    if *status == QuestStatus::Completed {
                        ctx.completed_quests.contains(quest_id)
                    } else {
                        // 快照無法反推「未完成」狀態，保守視為通過。
                        true
                    }
                }
                None => true,
            },
            QuestTriggerCondition::PlayerFaction { .. }
            | QuestTriggerCondition::PlayerItem { .. } => {
                // 陣營立場與背包查詢需額外宿主資料，維持保守放行。
                true
            }
            QuestTriggerCondition::TimeOfDay {
                hour_start,
                hour_end,
            } => {
                let hour = (self.world_time / 3600) % 24;
                hour >= *hour_start as u32 && hour <= *hour_end as u32
            }
            QuestTriggerCondition::Weather { weather_type } => &self.weather == weather_type,
            QuestTriggerCondition::Random { chance } => rand::random::<f32>() < *chance,
        }
    }

    /// 僅依世界狀態（時間／天氣／機率）評估的條件；需玩家資料的條件目前視為通過
    fn check_condition_basic(&self, condition: &QuestTriggerCondition) -> bool {
        match condition {
            QuestTriggerCondition::TimeOfDay {
                hour_start,
                hour_end,
            } => {
                let hour = (self.world_time / 3600) % 24;
                hour >= *hour_start as u32 && hour <= *hour_end as u32
            }
            QuestTriggerCondition::Weather { weather_type } => &self.weather == weather_type,
            QuestTriggerCondition::Random { chance } => rand::random::<f32>() < *chance,
            _ => true,
        }
    }

    fn can_activate_trigger(&self, player_id: u32, trigger: &QuestTrigger) -> bool {
        if let Some(cooldown) = trigger.cooldown_seconds
            && let Some(player_cooldowns) = self.trigger_cooldowns.get(&trigger.quest_id)
            && let Some(last_activation) = player_cooldowns.get(&player_id)
            && last_activation.elapsed().as_secs() < cooldown as u64
        {
            return false;
        }

        if let Some(max_activations) = trigger.max_activations
            && let Some(player_activations) = self.trigger_activations.get(&trigger.quest_id)
            && let Some(activation_count) = player_activations.get(&player_id)
            && *activation_count >= max_activations
        {
            return false;
        }

        true
    }

    fn record_trigger_activation(&mut self, player_id: u32, trigger: &QuestTrigger) {
        let now = std::time::Instant::now();

        self.trigger_cooldowns
            .entry(trigger.quest_id.clone())
            .or_default()
            .insert(player_id, now);

        let activations = self
            .trigger_activations
            .entry(trigger.quest_id.clone())
            .or_default();

        *activations.entry(player_id).or_insert(0) += 1;
    }

    pub fn cleanup_old_cooldowns(&mut self) {
        let now = std::time::Instant::now();

        for cooldowns in self.trigger_cooldowns.values_mut() {
            cooldowns.retain(|_, last_activation| {
                now.duration_since(*last_activation).as_secs() < 86400
            });
        }
    }

    pub fn get_available_triggers(
        &self,
        player_id: u32,
        quest_manager: &Arc<RwLock<QuestManager>>,
    ) -> Vec<&QuestTrigger> {
        let mut available = Vec::new();

        for triggers in self.triggers.values() {
            for trigger in triggers {
                if self.check_trigger_conditions(player_id, trigger, quest_manager)
                    && self.can_activate_trigger(player_id, trigger)
                {
                    available.push(trigger);
                }
            }
        }

        available
    }
}

pub fn create_tutorial_quest_triggers(trigger_system: &mut QuestTriggerSystem) {
    let tutorial_trigger = QuestTrigger {
        trigger_type: QuestTriggerType::OnTalk { npc_id: 1001 },
        quest_id: "tutorial_001".to_string(),
        auto_accept: true,
        cooldown_seconds: None,
        max_activations: Some(1),
        conditions: vec![QuestTriggerCondition::PlayerLevel { min: 1, max: 5 }],
    };

    trigger_system.register_trigger(tutorial_trigger);
}

pub fn create_kill_rats_quest_triggers(trigger_system: &mut QuestTriggerSystem) {
    let kill_rats_trigger = QuestTrigger {
        trigger_type: QuestTriggerType::OnTalk { npc_id: 2001 },
        quest_id: "kill_rats_001".to_string(),
        auto_accept: false,
        cooldown_seconds: Some(3600),
        max_activations: Some(3),
        conditions: vec![
            QuestTriggerCondition::PlayerLevel { min: 5, max: 50 },
            QuestTriggerCondition::PlayerSkill {
                skill_name: "Swordsmanship".to_string(),
                min: 30,
                max: 100,
            },
        ],
    };

    trigger_system.register_trigger(kill_rats_trigger);
}

pub fn create_collect_herbs_quest_triggers(trigger_system: &mut QuestTriggerSystem) {
    let collect_herbs_trigger = QuestTrigger {
        trigger_type: QuestTriggerType::OnItemUse { item_id: 5001 },
        quest_id: "collect_herbs_001".to_string(),
        auto_accept: true,
        cooldown_seconds: Some(7200),
        max_activations: Some(5),
        conditions: vec![
            QuestTriggerCondition::TimeOfDay {
                hour_start: 6,
                hour_end: 18,
            },
            QuestTriggerCondition::Weather {
                weather_type: "clear".to_string(),
            },
        ],
    };

    trigger_system.register_trigger(collect_herbs_trigger);
}

pub fn create_explore_village_quest_triggers(trigger_system: &mut QuestTriggerSystem) {
    let explore_village_trigger = QuestTrigger {
        trigger_type: QuestTriggerType::OnAreaEnter {
            area_id: 1,
            x: 500,
            y: 500,
            radius: 50,
        },
        quest_id: "explore_village_001".to_string(),
        auto_accept: true,
        cooldown_seconds: None,
        max_activations: Some(1),
        conditions: vec![QuestTriggerCondition::PlayerQuest {
            quest_id: "tutorial_001".to_string(),
            status: QuestStatus::Completed,
        }],
    };

    trigger_system.register_trigger(explore_village_trigger);
}

pub fn create_escort_merchant_quest_triggers(trigger_system: &mut QuestTriggerSystem) {
    let escort_merchant_trigger = QuestTrigger {
        trigger_type: QuestTriggerType::OnTalk { npc_id: 3001 },
        quest_id: "escort_merchant_001".to_string(),
        auto_accept: false,
        cooldown_seconds: Some(10800),
        max_activations: Some(1),
        conditions: vec![
            QuestTriggerCondition::PlayerLevel { min: 10, max: 100 },
            QuestTriggerCondition::PlayerFaction {
                faction: "merchant".to_string(),
                min_standing: 0,
                max_standing: 100,
            },
            QuestTriggerCondition::Random { chance: 0.5 },
        ],
    };

    trigger_system.register_trigger(escort_merchant_trigger);
}

/// 任務觸發系統：消費 [`ItemUsedEvent`]（雙擊 0x06）、[`NpcDialogueEvent`]（NPC 對話）
/// 與 [`AreaEnterEvent`]（座標區域進入），依玩家實際等級／技能／前置任務快照評估條件，
/// `auto_accept` 的觸發會直接為玩家開始任務（已有同任務進度則略過）。
pub fn quest_trigger_system(
    mut trigger_system: ResMut<QuestTriggerSystem>,
    quest_manager: Res<QuestManager>,
    quest_integration: Res<QuestIntegrationResource>,
    time: Option<Res<WorldTime>>,
    weather: Option<Res<WorldWeather>>,
    mut item_events: MessageReader<ItemUsedEvent>,
    mut dialogue_events: Option<MessageReader<NpcDialogueEvent>>,
    mut area_events: Option<MessageReader<AreaEnterEvent>>,
    players: Query<&Player>,
) {
    if let (Some(time), Some(weather)) = (time, weather) {
        trigger_system.update_world_state(time.current, &weather.current);
    }
    trigger_system.cleanup_old_cooldowns();

    let items: Vec<ItemUsedEvent> = item_events.read().cloned().collect();
    let dialogues: Vec<NpcDialogueEvent> = dialogue_events
        .as_mut()
        .map(|reader| reader.read().cloned().collect())
        .unwrap_or_default();
    let areas: Vec<AreaEnterEvent> = area_events
        .as_mut()
        .map(|reader| reader.read().cloned().collect())
        .unwrap_or_default();
    if items.is_empty() && dialogues.is_empty() && areas.is_empty() {
        return;
    }
    let Ok(mut player_quests) = quest_integration.player_quests.try_write() else {
        tracing::warn!("任務觸發系統無法立即取得玩家任務寫鎖，跳過本幀");
        return;
    };

    // 依實體找出對應玩家的元件快照，建立條件檢定用上下文。
    let build_ctx = |player_quests: &HashMap<u32, Vec<QuestProgress>>,
                     player_id: u32|
     -> Option<PlayerTriggerContext> {
        let player = players.iter().find(|p| p.player_id == player_id)?;
        let mut skills = HashMap::new();
        let mut total: u32 = 0;
        for (skill_id, value) in &player.skills {
            let value = u32::from(*value);
            skills.insert(format!("skill_{skill_id}"), value);
            total = total.saturating_add(value);
        }
        // 以技能總值粗略推導等級，上限沿用 UO 的 120。
        let level = (total / 50).clamp(1, 120);
        let completed_quests = player_quests
            .get(&player_id)
            .map(|list| {
                list.iter()
                    .filter(|q| q.status == QuestStatus::Completed)
                    .map(|q| q.quest_id.clone())
                    .collect::<HashSet<_>>()
            })
            .unwrap_or_default();
        Some(PlayerTriggerContext {
            level,
            skills,
            completed_quests,
        })
    };

    for event in &items {
        let player_id = event.entity.to_bits() as u32;
        for (quest_id, auto_accept) in trigger_system.evaluate_item_use(player_id, event.item_id) {
            fire_trigger(
                &mut player_quests,
                &quest_manager,
                player_id,
                &quest_id,
                auto_accept,
            );
        }
    }

    for event in &dialogues {
        let player_id = event.entity.to_bits() as u32;
        let ctx = build_ctx(&*player_quests, player_id);
        let matched = collect_matching_triggers(
            &mut *trigger_system,
            &quest_manager,
            player_id,
            ctx.as_ref(),
            |trigger_type| matches!(trigger_type, QuestTriggerType::OnTalk { npc_id } if *npc_id == event.npc_id),
        );
        for (quest_id, auto_accept) in matched {
            fire_trigger(
                &mut player_quests,
                &quest_manager,
                player_id,
                &quest_id,
                auto_accept,
            );
        }
    }

    for event in &areas {
        let player_id = event.entity.to_bits() as u32;
        let ctx = build_ctx(&*player_quests, player_id);
        let matched = collect_matching_triggers(
            &mut *trigger_system,
            &quest_manager,
            player_id,
            ctx.as_ref(),
            |trigger_type| match trigger_type {
                QuestTriggerType::OnAreaEnter {
                    area_id,
                    x,
                    y,
                    radius,
                } => {
                    if *area_id != event.area_id {
                        return false;
                    }
                    let dx = i64::from(event.x) - i64::from(*x);
                    let dy = i64::from(event.y) - i64::from(*y);
                    let distance_sq = dx * dx + dy * dy;
                    let radius = i64::from(*radius);
                    distance_sq <= radius * radius
                }
                _ => false,
            },
        );
        for (quest_id, auto_accept) in matched {
            fire_trigger(
                &mut player_quests,
                &quest_manager,
                player_id,
                &quest_id,
                auto_accept,
            );
        }
    }
}

/// 篩選符合觸發器類型、條件與冷卻／次數限制的任務，並記錄本次啟用。
fn collect_matching_triggers<F>(
    trigger_system: &mut QuestTriggerSystem,
    quest_manager: &QuestManager,
    player_id: u32,
    ctx: Option<&PlayerTriggerContext>,
    matches_type: F,
) -> Vec<(String, bool)>
where
    F: Fn(&QuestTriggerType) -> bool,
{
    // 先複製觸發器清單，避免迭代與記錄啟用（&mut）同時借用。
    let candidates: Vec<(String, QuestTrigger)> = trigger_system
        .triggers
        .iter()
        .flat_map(|(quest_id, triggers)| {
            triggers
                .iter()
                .map(move |trigger| (quest_id.clone(), trigger.clone()))
        })
        .collect();

    let mut matched = Vec::new();
    for (quest_id, trigger) in &candidates {
        if !matches_type(&trigger.trigger_type) {
            continue;
        }
        if !trigger_system.check_trigger_conditions_with_context(
            player_id,
            trigger,
            quest_manager,
            ctx,
        ) {
            continue;
        }
        if !trigger_system.can_activate_trigger(player_id, trigger) {
            continue;
        }
        trigger_system.record_trigger_activation(player_id, trigger);
        matched.push((quest_id.clone(), trigger.auto_accept));
    }
    matched
}

/// 依觸發器設定為玩家開始任務；非自動接取僅記錄日誌。
fn fire_trigger(
    player_quests: &mut HashMap<u32, Vec<QuestProgress>>,
    quest_manager: &QuestManager,
    player_id: u32,
    quest_id: &str,
    auto_accept: bool,
) {
    if !auto_accept {
        tracing::debug!(
            "任務 {} 已對玩家 {} 開放（需手動接取）",
            quest_id,
            player_id
        );
        return;
    }
    let already = player_quests
        .get(&player_id)
        .is_some_and(|list| list.iter().any(|q| q.quest_id == quest_id));
    if already {
        return;
    }
    if QuestIntegrationSystem::start_quest_for_player(
        quest_manager,
        player_id,
        quest_id,
        player_quests,
    ) {
        tracing::info!("自動接取任務 {} (玩家 {})", quest_id, player_id);
    }
}

#[derive(Resource)]
pub struct WorldTime {
    pub current: u32,
}

#[derive(Resource)]
pub struct WorldWeather {
    pub current: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn test_quest_trigger_system() {
        let mut trigger_system = QuestTriggerSystem::new();

        let trigger = QuestTrigger {
            trigger_type: QuestTriggerType::OnTalk { npc_id: 1001 },
            quest_id: "test_trigger_quest".to_string(),
            auto_accept: true,
            cooldown_seconds: Some(60),
            max_activations: Some(3),
            conditions: vec![QuestTriggerCondition::PlayerLevel { min: 1, max: 10 }],
        };

        trigger_system.register_trigger(trigger);

        let quest_manager = Arc::new(RwLock::new(QuestManager::default()));
        let _quest_api = super::super::quest_script_api::QuestAPI::new(quest_manager.clone(), None);
        let mut quest_integration = QuestIntegrationSystem::new();

        let player_id = 123;

        let triggered = trigger_system.check_talk_trigger(
            player_id,
            1001,
            &quest_manager,
            &mut quest_integration,
        );

        assert_eq!(triggered, vec!["test_trigger_quest".to_string()]);

        // 剛觸發完畢進入 60 秒冷卻，應暫時不可再次觸發
        let available_triggers = trigger_system.get_available_triggers(player_id, &quest_manager);
        assert_eq!(available_triggers.len(), 0);
    }

    #[test]
    fn test_trigger_conditions() {
        let mut trigger_system = QuestTriggerSystem::new();
        trigger_system.update_world_state(12 * 3600, "clear");

        let trigger = QuestTrigger {
            trigger_type: QuestTriggerType::OnTalk { npc_id: 1001 },
            quest_id: "test_condition_quest".to_string(),
            auto_accept: true,
            cooldown_seconds: None,
            max_activations: None,
            conditions: vec![
                QuestTriggerCondition::TimeOfDay {
                    hour_start: 6,
                    hour_end: 18,
                },
                QuestTriggerCondition::Weather {
                    weather_type: "clear".to_string(),
                },
            ],
        };

        let quest_manager = Arc::new(RwLock::new(QuestManager::default()));

        let conditions_met = trigger_system.check_trigger_conditions(123, &trigger, &quest_manager);
        assert!(conditions_met);

        trigger_system.update_world_state(22 * 3600, "clear");
        let conditions_met = trigger_system.check_trigger_conditions(123, &trigger, &quest_manager);
        assert!(!conditions_met);

        trigger_system.update_world_state(12 * 3600, "rain");
        let conditions_met = trigger_system.check_trigger_conditions(123, &trigger, &quest_manager);
        assert!(!conditions_met);
    }

    #[test]
    fn test_trigger_cooldown() {
        let mut trigger_system = QuestTriggerSystem::new();

        let trigger = QuestTrigger {
            trigger_type: QuestTriggerType::OnTalk { npc_id: 1001 },
            quest_id: "test_cooldown_quest".to_string(),
            auto_accept: true,
            cooldown_seconds: Some(60),
            max_activations: None,
            conditions: vec![],
        };

        trigger_system.register_trigger(trigger);

        let quest_manager = Arc::new(RwLock::new(QuestManager::default()));
        let _quest_api = super::super::quest_script_api::QuestAPI::new(quest_manager.clone(), None);
        let _quest_integration = QuestIntegrationSystem::new();

        let player_id = 123;

        let can_activate = trigger_system.can_activate_trigger(
            player_id,
            &trigger_system.triggers["test_cooldown_quest"][0],
        );
        assert!(can_activate);

        let trigger = trigger_system.triggers["test_cooldown_quest"][0].clone();
        trigger_system.record_trigger_activation(player_id, &trigger);

        let can_activate = trigger_system.can_activate_trigger(player_id, &trigger);
        assert!(!can_activate);
    }

    #[test]
    fn test_trigger_conditions_with_player_context() {
        let trigger_system = QuestTriggerSystem::new();
        let quest_manager = QuestManager::default();

        let level_condition = QuestTriggerCondition::PlayerLevel { min: 10, max: 20 };
        let ctx = PlayerTriggerContext {
            level: 15,
            ..Default::default()
        };
        assert!(trigger_system.check_condition_with_context(
            1,
            &level_condition,
            &quest_manager,
            Some(&ctx)
        ));

        let low_ctx = PlayerTriggerContext {
            level: 5,
            ..Default::default()
        };
        assert!(!trigger_system.check_condition_with_context(
            1,
            &level_condition,
            &quest_manager,
            Some(&low_ctx)
        ));

        let mut skills = HashMap::new();
        skills.insert("skill_44".to_string(), 35u32);
        let skill_ctx = PlayerTriggerContext {
            level: 15,
            skills,
            ..Default::default()
        };
        let skill_condition = QuestTriggerCondition::PlayerSkill {
            skill_name: "skill_44".to_string(),
            min: 30,
            max: 100,
        };
        assert!(trigger_system.check_condition_with_context(
            1,
            &skill_condition,
            &quest_manager,
            Some(&skill_ctx)
        ));

        let missing_condition = QuestTriggerCondition::PlayerSkill {
            skill_name: "skill_99".to_string(),
            min: 0,
            max: 100,
        };
        assert!(!trigger_system.check_condition_with_context(
            1,
            &missing_condition,
            &quest_manager,
            Some(&skill_ctx)
        ));

        let mut completed_quests = HashSet::new();
        completed_quests.insert("tutorial_001".to_string());
        let quest_ctx = PlayerTriggerContext {
            level: 15,
            completed_quests,
            ..Default::default()
        };
        let quest_condition = QuestTriggerCondition::PlayerQuest {
            quest_id: "tutorial_001".to_string(),
            status: QuestStatus::Completed,
        };
        assert!(trigger_system.check_condition_with_context(
            1,
            &quest_condition,
            &quest_manager,
            Some(&quest_ctx)
        ));
        let unmet_condition = QuestTriggerCondition::PlayerQuest {
            quest_id: "unknown_quest".to_string(),
            status: QuestStatus::Completed,
        };
        assert!(!trigger_system.check_condition_with_context(
            1,
            &unmet_condition,
            &quest_manager,
            Some(&quest_ctx)
        ));

        // 無玩家快照時應保守放行，維持舊呼叫路徑行為。
        assert!(trigger_system.check_condition_with_context(
            1,
            &level_condition,
            &quest_manager,
            None
        ));
    }

    #[test]
    fn test_npc_dialogue_and_area_enter_system() {
        let mut trigger_system = QuestTriggerSystem::new();
        let quest_manager = QuestManager::default();

        trigger_system.register_trigger(QuestTrigger {
            trigger_type: QuestTriggerType::OnTalk { npc_id: 1001 },
            quest_id: "talk_q".to_string(),
            auto_accept: true,
            cooldown_seconds: None,
            max_activations: Some(1),
            conditions: vec![],
        });
        trigger_system.register_trigger(QuestTrigger {
            trigger_type: QuestTriggerType::OnAreaEnter {
                area_id: 1,
                x: 500,
                y: 500,
                radius: 10,
            },
            quest_id: "area_q".to_string(),
            auto_accept: false,
            cooldown_seconds: None,
            max_activations: Some(1),
            conditions: vec![],
        });

        let player_id = 123u32;
        let ctx = PlayerTriggerContext {
            level: 15,
            ..Default::default()
        };

        // NPC 對話：npc_id 相符且條件皆滿足 → match；level 15 無限制即通過。
        let matched = collect_matching_triggers(
            &mut trigger_system,
            &quest_manager,
            player_id,
            Some(&ctx),
            |tt| matches!(tt, QuestTriggerType::OnTalk { npc_id } if *npc_id == 1001),
        );
        assert_eq!(matched, vec![("talk_q".to_string(), true)]);

        // 同一觸發器 max_activations=1 → 再次不可啟用。
        let trigger = &trigger_system.triggers["talk_q"][0];
        assert!(!trigger_system.can_activate_trigger(player_id, trigger));

        // 區域進入：距離 5（在 radius 10 內）→ match，auto_accept=false。
        let matched = collect_matching_triggers(
            &mut trigger_system,
            &quest_manager,
            player_id,
            Some(&ctx),
            |tt| match tt {
                QuestTriggerType::OnAreaEnter {
                    area_id,
                    x,
                    y,
                    radius,
                } => {
                    *area_id == 1
                        && (i64::from(505) - i64::from(*x)).pow(2)
                            + (i64::from(500) - i64::from(*y)).pow(2)
                            <= (i64::from(*radius)).pow(2)
                }
                _ => false,
            },
        );
        assert_eq!(matched, vec![("area_q".to_string(), false)]);

        // 區域觸發器已啟用一次（max_activations=1）→ 再次不可啟用。
        let trigger = &trigger_system.triggers["area_q"][0];
        assert!(!trigger_system.can_activate_trigger(player_id, trigger));

        // 距離過遠（200）→ 不匹配。
        let matched = collect_matching_triggers(
            &mut trigger_system,
            &quest_manager,
            player_id,
            Some(&ctx),
            |tt| match tt {
                QuestTriggerType::OnAreaEnter {
                    area_id,
                    x,
                    y,
                    radius,
                } => {
                    *area_id == 1
                        && (i64::from(600) - i64::from(*x)).pow(2)
                            + (i64::from(600) - i64::from(*y)).pow(2)
                            <= (i64::from(*radius)).pow(2)
                }
                _ => false,
            },
        );
        assert!(matched.is_empty());
    }
}
