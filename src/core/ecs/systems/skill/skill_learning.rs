use bevy_ecs::message::MessageReader;
use bevy_ecs::prelude::*;
use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use crate::core::ecs::components::{
    ABSOLUTE_STAT_MAX, Player, StatKind, StatLockState, Transform, calculate_max_hp,
    calculate_max_mana, calculate_max_stamina, calculate_max_weight,
};
use crate::core::ecs::events::{SkillUsedEvent, StatGainedEvent};
use crate::core::ecs::systems::skill::*;
use crate::core::ecs::systems::vendor::{deduct_gold, deposit_carried_gold, player_carried_gold};
use crate::core::ecs::systems::world_objects::send_sys_message;
use crate::core::network_bridge::{EcsNetworkBridge, EcsToNetEvent, SessionId, SessionLink};
use crate::infra::game_config::GameRuntimeConfig;
use crate::network::codec::{SkillEntryInfo, SkillLockUpdateKind, UoPacket};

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

/// 三圍屬性成長參數（對標 ServUO `StatGainDelay` 與屬性成長機率）。
#[derive(Resource, Debug, Clone)]
pub struct StatGainConfig {
    /// 每次技能檢定的屬性成長機率（0.0～1.0）。
    pub chance: f32,
    /// 成功成長後的最小間隔，避免單次連擊瞬間灌滿三圍。
    pub delay: Duration,
}

impl Default for StatGainConfig {
    fn default() -> Self {
        Self {
            chance: 0.2,
            delay: Duration::from_secs(15),
        }
    }
}

impl StatGainConfig {
    pub fn new() -> Self {
        Self::default()
    }
}

/// 技能對應的 Str/Dex/Int 成長權重。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StatGainWeights {
    pub strength: f32,
    pub dexterity: f32,
    pub intelligence: f32,
}

impl StatGainWeights {
    pub const fn new(strength: f32, dexterity: f32, intelligence: f32) -> Self {
        Self {
            strength,
            dexterity,
            intelligence,
        }
    }
}

/// 單次屬性成長造成的三圍增減量（目標 `+1`，必要時扣減 `Down` 屬性 `-1`）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StatGainDelta {
    pub strength: i16,
    pub dexterity: i16,
    pub intelligence: i16,
}

/// 屬性成長結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatGainOutcome {
    pub kind: StatKind,
    pub new_value: u16,
    pub delta: StatGainDelta,
}

/// 依技能類別回傳三圍成長權重：近戰偏 Str/Dex、遠程／潛行偏 Dex、法術系偏 Int。
pub fn stat_gain_weights(skill: SkillId) -> StatGainWeights {
    use SkillId::*;
    match skill {
        // 近戰武器、戰術與格擋：Str/Dex 並重
        Swordsmanship | MaceFighting | Fencing | Wrestling | Tactics | Parrying => {
            StatGainWeights::new(0.5, 0.5, 0.0)
        }
        // 遠程、潛行與敏捷系
        Archery | Throwing | Hiding | Stealth | Snooping | Stealing | RemoveTrap | Lockpicking => {
            StatGainWeights::new(0.2, 0.7, 0.1)
        }
        // 法術系：以 Int 為主
        Magery
        | EvaluatingIntelligence
        | Meditation
        | Necromancy
        | Chivalry
        | Bushido
        | Ninjitsu
        | Spellweaving
        | Mysticism
        | Imbuing
        | Inscription
        | Focus
        | ResistingSpells
        | SpiritSpeak => StatGainWeights::new(0.1, 0.2, 0.7),
        // 重體力生產技能：以 Str 為主
        Mining | Blacksmithy | Lumberjacking | Carpentry | Tinkering => {
            StatGainWeights::new(0.6, 0.3, 0.1)
        }
        // 其餘技能維持均衡成長
        _ => StatGainWeights::new(0.4, 0.4, 0.2),
    }
}

fn stat_value(player: &Player, kind: StatKind) -> u16 {
    match kind {
        StatKind::Strength => player.strength,
        StatKind::Dexterity => player.dexterity,
        StatKind::Intelligence => player.intelligence,
    }
}

fn set_stat_value(player: &mut Player, kind: StatKind, value: u16) {
    match kind {
        StatKind::Strength => player.strength = value,
        StatKind::Dexterity => player.dexterity = value,
        StatKind::Intelligence => player.intelligence = value,
    }
}

fn stat_lock(player: &Player, kind: StatKind) -> StatLockState {
    match kind {
        StatKind::Strength => player.strength_lock,
        StatKind::Dexterity => player.dexterity_lock,
        StatKind::Intelligence => player.intelligence_lock,
    }
}

/// 嘗試依權重提升一項三圍屬性。
///
/// 規則：
/// - 僅 `Up` 且未達單項上限的屬性可成長。
/// - 總三圍達 `stat_cap` 時，必須存在另一項 `Down` 且大於 `10` 的屬性作為扣減來源。
/// - 成功時目標 `+1`，來源（若有）`-1`，回傳成長結果（含增減量）。
pub fn try_gain_stat(
    player: &mut Player,
    weights: StatGainWeights,
    chance: f32,
    gain_roll: f32,
    selection_roll: f32,
) -> Option<StatGainOutcome> {
    if gain_roll >= chance.clamp(0.0, 1.0) {
        return None;
    }

    let per_stat_cap = player.stat_max.clamp(1, ABSOLUTE_STAT_MAX);
    let candidates = [
        (StatKind::Strength, weights.strength),
        (StatKind::Dexterity, weights.dexterity),
        (StatKind::Intelligence, weights.intelligence),
    ];

    let mut total_weight = 0.0_f32;
    for (kind, weight) in candidates {
        if stat_lock(player, kind) == StatLockState::Up
            && stat_value(player, kind) < per_stat_cap
            && weight > 0.0
        {
            total_weight += weight;
        }
    }
    if total_weight <= f32::EPSILON {
        return None;
    }

    let mut threshold = selection_roll.clamp(0.0, 1.0) * total_weight;
    let mut chosen = None;
    for (kind, weight) in candidates {
        let eligible = stat_lock(player, kind) == StatLockState::Up
            && stat_value(player, kind) < per_stat_cap
            && weight > 0.0;
        if !eligible {
            continue;
        }
        if threshold < weight {
            chosen = Some(kind);
            break;
        }
        threshold -= weight;
    }
    let kind = chosen?;

    let stat_cap = player.stat_cap.max(1);
    let current_total = u32::from(player.strength)
        .saturating_add(u32::from(player.dexterity))
        .saturating_add(u32::from(player.intelligence));

    let donor = if current_total >= u32::from(stat_cap) {
        let mut selected: Option<(StatKind, u16)> = None;
        for donor_kind in [
            StatKind::Strength,
            StatKind::Dexterity,
            StatKind::Intelligence,
        ] {
            if donor_kind == kind {
                continue;
            }
            let value = stat_value(player, donor_kind);
            if stat_lock(player, donor_kind) == StatLockState::Down
                && value > 10
                && selected.is_none_or(|(_, best)| value > best)
            {
                selected = Some((donor_kind, value));
            }
        }
        match selected {
            Some((donor_kind, value)) => Some((donor_kind, value)),
            None => return None,
        }
    } else {
        None
    };

    let new_value = stat_value(player, kind).saturating_add(1);
    set_stat_value(player, kind, new_value);
    let mut delta = StatGainDelta::default();
    match kind {
        StatKind::Strength => delta.strength = 1,
        StatKind::Dexterity => delta.dexterity = 1,
        StatKind::Intelligence => delta.intelligence = 1,
    }
    if let Some((donor_kind, donor_value)) = donor {
        set_stat_value(player, donor_kind, donor_value.saturating_sub(1));
        match donor_kind {
            StatKind::Strength => delta.strength -= 1,
            StatKind::Dexterity => delta.dexterity -= 1,
            StatKind::Intelligence => delta.intelligence -= 1,
        }
    }

    Some(StatGainOutcome {
        kind,
        new_value,
        delta,
    })
}

/// 屬性變動後重算 `HitsMax` / `StamMax` / `ManaMax`，並以「增量」方式同步至 `CombatStats`，
/// 避免覆蓋 Buff／變身對 `CombatStats` 的暫時性加成。
pub fn recalculate_derived_stats(
    player: &mut Player,
    combat_stats: Option<&mut CombatStats>,
    delta: StatGainDelta,
) {
    let old_strength = apply_stat_delta_u16(player.strength, -i32::from(delta.strength));
    let old_dexterity = apply_stat_delta_u16(player.dexterity, -i32::from(delta.dexterity));
    let old_intelligence =
        apply_stat_delta_u16(player.intelligence, -i32::from(delta.intelligence));

    let old_max_hp = calculate_max_hp(old_strength);
    let old_max_stamina = calculate_max_stamina(old_dexterity);
    let old_max_mana = calculate_max_mana(old_intelligence);

    let max_hp = calculate_max_hp(player.strength);
    let max_stamina = calculate_max_stamina(player.dexterity);
    let max_mana = calculate_max_mana(player.intelligence);

    player.max_hit_points = max_hp;
    player.hit_points = player.hit_points.min(max_hp);
    player.max_stamina = max_stamina;
    player.stamina = player.stamina.min(max_stamina);
    player.max_mana = max_mana;
    player.mana = player.mana.min(max_mana);
    player.backpack_capacity = calculate_max_weight(player.strength);

    if let Some(stats) = combat_stats {
        stats.strength = apply_stat_delta_u16(stats.strength, i32::from(delta.strength));
        stats.dexterity = apply_stat_delta_u16(stats.dexterity, i32::from(delta.dexterity));
        stats.intelligence =
            apply_stat_delta_u16(stats.intelligence, i32::from(delta.intelligence));

        stats.max_hit_points = apply_stat_delta_u16(
            stats.max_hit_points,
            i32::from(max_hp) - i32::from(old_max_hp),
        );
        stats.max_stamina = apply_stat_delta_u16(
            stats.max_stamina,
            i32::from(max_stamina) - i32::from(old_max_stamina),
        );
        stats.max_mana = apply_stat_delta_u16(
            stats.max_mana,
            i32::from(max_mana) - i32::from(old_max_mana),
        );

        stats.hit_points = stats.hit_points.min(stats.max_hit_points);
        stats.stamina = stats.stamina.min(stats.max_stamina);
        stats.mana = stats.mana.min(stats.max_mana);
    }
}

fn apply_stat_delta_u16(value: u16, delta: i32) -> u16 {
    (i32::from(value) + delta).clamp(0, i32::from(u16::MAX)) as u16
}

/// [W-26] 技能熟練度成長系統：消費 `SkillUsedEvent`，依「技能鎖定（Up）／單項上限／
/// 總技能上限（700）／成長機率隨技能值遞減／可選 SkillLearning 冷卻」規則結算漲點，
/// 每次漲點即下發 `0x3A` 單項更新（type `0xFF`）與 `0xAE` 左下角系統提示，
/// 並於每次技能使用後下發 `0x3A SendSkills` 即時同步客戶端技能表。
/// 僅掛有 `SessionLink` 的玩家實體參與結算（NPC 不漲點）。
pub fn skill_gain_system(
    mut skill_users: Query<(&mut SkillSet, Option<&mut SkillLearning>, &SessionLink)>,
    mut skill_events: MessageReader<SkillUsedEvent>,
    config: Option<Res<SkillLearningConfig>>,
    runtime_config: Option<Res<GameRuntimeConfig>>,
    // 網路橋接為可選資源：未插入（例如純腳本／後台測試世界）時僅跳過封包同步，
    // 不得讓排程期參數驗證 panic（B1：5 個 script_bridge/quest/rhai 測試因此全紅）。
    mut bridge: Option<ResMut<EcsNetworkBridge>>,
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
                // 每次成功檢定固定 +0.1（千分比 +1），確保整數點提示不被跳過
                let base_amount = config.min_skill_gain_per_use.max(0.1);
                let before = skill_set.get_skill_value(skill_id);
                // 走 SkillSet::gain_skill：尊重單項鎖定／上限與總技能上限
                if skill_set.gain_skill(skill_id, base_amount * gain_multiplier) {
                    if let Some(learning) = learning.as_deref_mut() {
                        learning.add_experience(base_amount * 10.0);
                        if learning.check_level_up() {
                            let _ = skill_set.gain_skill(skill_id, 0.1);
                        }
                    }
                    // 依實際漲幅（扣除上限截斷）同步 0x3A 單項更新與 0xAE 左下角提示
                    if let Some(bridge) = bridge.as_deref_mut() {
                        send_skill_gain_feedback(
                            bridge,
                            link.session_id,
                            &skill_set,
                            skill_id,
                            before,
                        );
                    }
                }
            }
        }

        // 任何技能使用後同步 0x3A，確保客戶端技能表即時反映（含法術直加的漲點）
        if let Some(bridge) = bridge.as_deref_mut() {
            let packet = build_send_skills_packet(&*skill_set);
            let _ = bridge.send_event(link.session_id, EcsToNetEvent::SendPacket(packet));
        }
    }
}

/// 三圍屬性成長系統：消費 `SkillUsedEvent`，依技能對應權重檢定 Str/Dex/Int，
/// 受單項上限、總量上限、鎖定狀態與 `StatGainDelay` 冷卻約束。
///
/// 與 `skill_gain_system` 共用同一批技能檢定事件（各自持有 `MessageReader` 游標），
/// 維持既有 `skill_gain_system` 簽名不變。
pub fn stat_gain_system(
    mut players: Query<(&mut Player, Option<&mut CombatStats>)>,
    mut skill_events: MessageReader<SkillUsedEvent>,
    stat_config: Option<Res<StatGainConfig>>,
    mut stat_gained_events: MessageWriter<StatGainedEvent>,
) {
    let default_stat_config = StatGainConfig::new();
    let stat_config = stat_config.as_deref().unwrap_or(&default_stat_config);

    for event in skill_events.read() {
        let Ok((mut player, mut combat_stats)) = players.get_mut(event.caster) else {
            continue;
        };

        let cooldown_ready = player
            .last_stat_gain
            .is_none_or(|last| last.elapsed() >= stat_config.delay);
        if !cooldown_ready {
            continue;
        }

        let skill_id = SkillId::from(event.skill_id);
        let Some(outcome) = try_gain_stat(
            &mut player,
            stat_gain_weights(skill_id),
            stat_config.chance,
            rand::random::<f32>(),
            rand::random::<f32>(),
        ) else {
            continue;
        };

        player.last_stat_gain = Some(Instant::now());
        recalculate_derived_stats(&mut player, combat_stats.as_deref_mut(), outcome.delta);
        stat_gained_events.write(StatGainedEvent {
            entity: event.caster,
            kind: outcome.kind,
            new_value: outcome.new_value,
            timestamp: Instant::now(),
        });
    }
}

/// 三圍屬性成長回饋：同步 `0x11` 狀態列並下發 `0xAE` 左下角提示（預設色 `0x03B2`）。
///
/// 以獨佔系統執行，確保在 `build_status_bar_packet` 讀取世界狀態前，
/// `stat_gain_system` 對三圍與衍生上限的寫入已完成。
pub fn stat_gain_feedback_system(world: &mut World) {
    let events: Vec<StatGainedEvent> = match world.get_resource_mut::<Messages<StatGainedEvent>>() {
        Some(mut messages) => messages.drain().collect(),
        None => return,
    };

    for event in events {
        let Some(link) = world.get::<SessionLink>(event.entity).copied() else {
            continue;
        };
        crate::core::network_bridge::send_player_status_bar_refresh(
            world,
            link.session_id,
            event.entity,
            link.player_serial,
        );
        let text = format!(
            "Your {} has increased by 1. It is now {}.",
            event.kind.label(),
            event.new_value
        );
        send_sys_message(world, link.session_id, &text);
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
/// 訓練師預設可教授的技能 ID 清單（單一真實來源；依序對應 Blacksmithy .. Glassblowing）。
pub const TRAINER_SKILL_IDS: &[u16] = &[
    skill_id_to_u16(SkillId::Blacksmithy),
    skill_id_to_u16(SkillId::Carpentry),
    skill_id_to_u16(SkillId::Tailoring),
    skill_id_to_u16(SkillId::Alchemy),
    skill_id_to_u16(SkillId::Inscription),
    skill_id_to_u16(SkillId::Tinkering),
    skill_id_to_u16(SkillId::BowcraftFletching),
    skill_id_to_u16(SkillId::Cooking),
    skill_id_to_u16(SkillId::Masonry),
    skill_id_to_u16(SkillId::Glassblowing),
];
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

/// 技能成長提示的預設系統訊息色（ClassicUO `0x03B2`）。
pub const SKILL_GAIN_DEFAULT_HUE: u16 = 0x03B2;
/// 技能跨越整數點（`1.0`、`2.0` …）時使用的亮藍色。
pub const SKILL_GAIN_INTEGER_HUE: u16 = 0x0058;

/// 將 f32 技能值轉為千分比整數（`0.1` -> `1`，`100.0` -> `1000`）。
pub fn skill_value_to_scaled(value: f32) -> u16 {
    (value.clamp(0.0, 6553.5) * 10.0).round() as u16
}

/// 建構 `0x3A` 單項技能更新封包（type `0xFF`），同步客戶端技能視窗數值。
pub fn build_skill_single_update_packet(skill: &Skill) -> UoPacket {
    let scaled = skill_value_to_scaled(skill.value);
    let lock = match skill.lock_state {
        SkillLockState::Up => 0,
        SkillLockState::Down => 1,
        SkillLockState::Locked => 2,
    };
    UoPacket::SkillLockUpdate {
        kind: SkillLockUpdateKind::SingleUpdate,
        skill_id: skill_id_to_u16(skill.id),
        lock,
        value: scaled,
        base_value: scaled,
        cap: skill_value_to_scaled(skill.cap),
    }
}

/// 建構技能成長的 `0xAE` 左下角系統提示；新基礎值跨越整數點時以亮藍色 `0x58` 顯示。
pub fn build_skill_gain_message_packet(skill_name: &str, gained: f32, new_value: f32) -> UoPacket {
    let scaled = skill_value_to_scaled(new_value);
    let hue = if scaled.is_multiple_of(10) {
        SKILL_GAIN_INTEGER_HUE
    } else {
        SKILL_GAIN_DEFAULT_HUE
    };
    UoPacket::MessageUnicode {
        serial: 0xFFFF_FFFF,
        body_type: 0xFFFF,
        speech_type: 0,
        hue,
        font: 3,
        language: "ENU".to_string(),
        name: "System".to_string(),
        text: format!(
            "Your skill in {skill_name} has increased by {damage:.1}. It is now {current:.1}.",
            damage = gained.max(0.0),
            current = f32::from(scaled) / 10.0
        ),
    }
}

/// 下發技能漲點回饋：`0x3A` 單項更新（type `0xFF`）與 `0xAE` 左下角提示。
fn send_skill_gain_feedback(
    bridge: &mut EcsNetworkBridge,
    session_id: SessionId,
    skill_set: &SkillSet,
    skill_id: SkillId,
    before: f32,
) {
    let Some(skill) = skill_set.get_skill(skill_id) else {
        return;
    };
    let gained = skill.value - before;
    if gained <= 0.0 {
        return;
    }
    let update = build_skill_single_update_packet(skill);
    let _ = bridge.send_event(session_id, EcsToNetEvent::SendPacket(update));
    let message = build_skill_gain_message_packet(skill_id.name(), gained, skill.value);
    let _ = bridge.send_event(session_id, EcsToNetEvent::SendPacket(message));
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
                stackable: true,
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
    fn test_stat_gain_weights_follow_skill_category() {
        let melee = stat_gain_weights(SkillId::Swordsmanship);
        assert!(melee.strength > 0.0 && melee.dexterity > 0.0);
        assert_eq!(melee.intelligence, 0.0);

        let ranged = stat_gain_weights(SkillId::Archery);
        assert!(ranged.dexterity > ranged.strength);

        let magic = stat_gain_weights(SkillId::Magery);
        assert!(magic.intelligence > magic.strength && magic.intelligence > magic.dexterity);
        let eval = stat_gain_weights(SkillId::EvaluatingIntelligence);
        assert!(eval.intelligence > 0.0);
        let meditation = stat_gain_weights(SkillId::Meditation);
        assert!(meditation.intelligence > 0.0);
    }

    #[test]
    fn test_try_gain_stat_respects_cap_and_down_transfer() {
        let mut player = Player {
            strength: 100,
            dexterity: 100,
            intelligence: 25,
            stat_cap: 225,
            strength_lock: StatLockState::Down,
            ..Player::default()
        };

        // 總量已達 225：Int +1 必須由 Str（Down）扣 1 補足。
        let gained = try_gain_stat(
            &mut player,
            StatGainWeights::new(0.0, 0.0, 1.0),
            1.0,
            0.0,
            0.5,
        )
        .expect("總量達上限且存在 Down 來源時應可成長");
        assert_eq!(gained.kind, StatKind::Intelligence);
        assert_eq!(gained.new_value, 26);
        assert_eq!(gained.delta.strength, -1);
        assert_eq!(gained.delta.intelligence, 1);
        assert_eq!(player.intelligence, 26);
        assert_eq!(player.strength, 99);
        assert_eq!(player.dexterity, 100);
    }

    #[test]
    fn test_try_gain_stat_blocked_at_cap_without_down_donor() {
        let mut player = Player {
            strength: 100,
            dexterity: 100,
            intelligence: 25,
            stat_cap: 225,
            ..Player::default()
        };

        assert_eq!(
            try_gain_stat(
                &mut player,
                StatGainWeights::new(0.0, 0.0, 1.0),
                1.0,
                0.0,
                0.5,
            ),
            None
        );
        assert_eq!(player.intelligence, 25);
    }

    #[test]
    fn test_try_gain_stat_respects_lock_and_per_stat_cap() {
        let mut locked = Player {
            intelligence: 50,
            intelligence_lock: StatLockState::Locked,
            ..Player::default()
        };
        assert_eq!(
            try_gain_stat(
                &mut locked,
                StatGainWeights::new(0.0, 0.0, 1.0),
                1.0,
                0.0,
                0.0,
            ),
            None
        );

        let mut capped = Player {
            intelligence: 100,
            stat_max: 100,
            ..Player::default()
        };
        assert_eq!(
            try_gain_stat(
                &mut capped,
                StatGainWeights::new(0.0, 0.0, 1.0),
                1.0,
                0.0,
                0.0,
            ),
            None
        );
    }

    #[test]
    fn test_recalculate_derived_stats_updates_caps() {
        let mut player = Player {
            strength: 60,
            dexterity: 40,
            intelligence: 80,
            ..Player::default()
        };
        recalculate_derived_stats(&mut player, None, StatGainDelta::default());

        assert_eq!(player.max_hit_points, calculate_max_hp(60));
        assert_eq!(player.max_stamina, calculate_max_stamina(40));
        assert_eq!(player.max_mana, calculate_max_mana(80));
        assert_eq!(player.backpack_capacity, calculate_max_weight(60));
    }

    #[test]
    fn test_stat_gain_preserves_combat_stat_buffs() {
        let mut player = Player {
            strength: 60,
            dexterity: 10,
            intelligence: 10,
            ..Player::default()
        };
        let buffed_max_hp = calculate_max_hp(player.strength).saturating_add(10);
        let mut combat_stats = CombatStats {
            strength: player.strength + 10,
            dexterity: player.dexterity,
            intelligence: player.intelligence,
            max_hit_points: buffed_max_hp,
            hit_points: buffed_max_hp,
            ..CombatStats::default()
        };

        let outcome = try_gain_stat(
            &mut player,
            StatGainWeights::new(1.0, 0.0, 0.0),
            1.0,
            0.0,
            0.0,
        )
        .expect("力量應可成長");
        recalculate_derived_stats(&mut player, Some(&mut combat_stats), outcome.delta);

        // Player 記錄基礎值，CombatStats 保留 +10 Buff 並同步 +1 基礎成長。
        assert_eq!(player.strength, 61);
        assert_eq!(combat_stats.strength, 71);
        assert_eq!(
            combat_stats.max_hit_points,
            calculate_max_hp(61).saturating_add(10)
        );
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
    fn test_skill_reward_gold_stackable() {
        let (world, player) = training_world(200, 10.0, true, true);

        let bp = world
            .get::<PlayerEquipment>(player)
            .and_then(|eq| eq.backpack_entity)
            .expect("背包應存在");
        let gold = world
            .get::<Container>(bp)
            .and_then(|container| container.items.first().copied())
            .expect("背包應有技能獎勵金幣");
        let item = world.get::<Item>(gold).expect("金幣實體應有 Item");
        assert_eq!(item.item_id, ITEM_ID_GOLD);
        assert!(item.stackable, "技能獎勵金幣必須可堆疊");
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
    fn test_skill_gain_message_hue_uses_blue_on_integer_point() {
        let pkt = build_skill_gain_message_packet("Swordsmanship", 0.1, 40.0);
        let UoPacket::MessageUnicode { hue, text, .. } = pkt else {
            panic!("技能成長提示應為 0xAE MessageUnicode");
        };
        assert_eq!(hue, SKILL_GAIN_INTEGER_HUE, "整數點應使用亮藍色 0x58");
        assert!(text.contains("40.0"), "提示應顯示新技能值: {text}");

        let pkt = build_skill_gain_message_packet("Swordsmanship", 0.1, 40.1);
        let UoPacket::MessageUnicode { hue, text, .. } = pkt else {
            panic!("技能成長提示應為 0xAE MessageUnicode");
        };
        assert_eq!(hue, SKILL_GAIN_DEFAULT_HUE, "非整數點應使用預設色 0x3B2");
        assert!(text.contains("40.1"), "提示應顯示新技能值: {text}");
    }

    #[test]
    fn test_skill_single_update_matches_scaled_values() {
        let mut skill = Skill::new(SkillId::Swordsmanship, "Swordsmanship");
        skill.value = 40.1;
        skill.cap = 100.0;
        let UoPacket::SkillLockUpdate {
            kind,
            skill_id,
            lock,
            value,
            base_value,
            cap,
        } = build_skill_single_update_packet(&skill)
        else {
            panic!("技能單項更新應為 0x3A SkillLockUpdate");
        };
        assert_eq!(kind, SkillLockUpdateKind::SingleUpdate);
        assert_eq!(skill_id, SkillId::Swordsmanship.as_u16());
        assert_eq!(lock, 0);
        assert_eq!(value, 401);
        assert_eq!(base_value, 401);
        assert_eq!(cap, 1000);
    }
}
