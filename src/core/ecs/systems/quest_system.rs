//!
//! 任務系統 (Quest System) - 支持動態任務生成和進度追蹤
//!
//! 本系統與 Rhai 腳本系統深度整合，支持使用腳本定義任務邏輯、目標和獎勵。
//! 任務系統支持多種類型的任務目標，包括殺怪、收集、探索、對話等。
//!

use bevy_ecs::prelude::*;
use chrono;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tracing::{debug, info, warn};

use crate::core::ecs::systems::virtues::Virtue;
use crate::persistence::QuestStore;
use crate::persistence::quest_persistence::QuestPlayerData;

/// 任務類型枚舉
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum QuestType {
    /// 殺怪任務：擊殺指定數量的怪物
    KillQuest,
    /// 收集任務：收集指定數量的物品
    CollectQuest,
    /// 探索任務：到達指定地點
    ExploreQuest,
    /// 對話任務：與指定 NPC 對話
    TalkQuest,
    /// 遞交任務：將物品遞交給指定 NPC
    DeliverQuest,
    /// 護送任務：護送 NPC 到指定地點
    EscortQuest,
    /// 製作任務：製作指定物品
    CraftQuest,
    /// 採集任務：採集指定資源
    GatherQuest,
    /// 聲望任務：提升指定陣營聲望
    ReputationQuest,
    /// 劇情任務：推進主線劇情
    StoryQuest,
    /// 日常任務：每日可完成的任務
    DailyQuest,
    /// 週常任務：每週可完成的任務
    WeeklyQuest,
    /// 成就任務：一次性完成的成就
    AchievementQuest,
    /// 隱藏任務：需要特定條件觸發
    HiddenQuest,
    /// 連鎖任務：多個任務組成的任務鏈
    ChainQuest,
}

/// 任務目標類型
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum QuestObjectiveType {
    /// 擊殺目標：擊殺指定類型的怪物
    Kill {
        monster_id: u32,
        required_count: u32,
    },
    /// 收集目標：收集指定類型的物品
    Collect { item_id: u32, required_count: u32 },
    /// 探索目標：到達指定座標
    Explore { x: u16, y: u16, range: u8 },
    /// 對話目標：與指定 NPC 對話
    Talk { npc_id: u32 },
    /// 遞交目標：將物品遞交給指定 NPC
    Deliver {
        item_id: u32,
        npc_id: u32,
        required_count: u32,
    },
    /// 護送目標：護送 NPC 到指定地點
    Escort {
        npc_id: u32,
        target_x: u16,
        target_y: u16,
        range: u8,
    },
    /// 製作目標：製作指定物品
    Craft { item_id: u32, required_count: u32 },
    /// 採集目標：採集指定資源
    Gather {
        resource_id: u32,
        required_count: u32,
    },
    /// 聲望目標：達到指定聲望等級
    Reputation { faction_id: u32, required_level: u8 },
    /// 劇情目標：完成指定劇情節點
    Story { story_node_id: u32 },
}

impl QuestObjectiveType {
    /// 取得此目標類型所需的目標完成數量（非計數型目標預設為 1）`[待確認規格]`
    pub fn required_count(&self) -> u32 {
        match self {
            Self::Kill { required_count, .. }
            | Self::Collect { required_count, .. }
            | Self::Deliver { required_count, .. }
            | Self::Craft { required_count, .. }
            | Self::Gather { required_count, .. } => *required_count,
            Self::Explore { .. }
            | Self::Talk { .. }
            | Self::Escort { .. }
            | Self::Reputation { .. }
            | Self::Story { .. } => 1,
        }
    }

    /// 檢查指定進度值是否已滿足目標需求
    pub fn is_satisfied(&self, current: u32) -> bool {
        current >= self.required_count()
    }
}

/// 任務目標
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuestObjective {
    /// 目標 ID
    pub objective_id: String,
    /// 目標類型
    pub objective_type: QuestObjectiveType,
    /// 目標描述
    pub description: String,
    /// 是否為可選目標
    pub optional: bool,
    /// 目標順序（用於連鎖目標）
    pub order: u8,
    /// 前置目標 ID（必須先完成這些目標）
    pub prerequisites: Vec<String>,
    /// 目標完成條件（可選的腳本條件）
    pub condition: Option<String>,
}

/// 任務獎勵
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct QuestRewards {
    /// 經驗值獎勵
    pub experience: u32,
    /// 金幣獎勵
    pub gold: u32,
    /// 物品獎勵列表 (物品ID, 數量)
    pub items: Vec<(u32, u32)>,
    /// 聲望獎勵列表 (陣營ID, 聲望值)
    pub reputation: Vec<(u32, i32)>,
    /// 技能點獎勵
    pub skill_points: u32,
    /// 稱號獎勵
    pub titles: Vec<String>,
    /// 特殊獎勵（腳本定義）
    pub special_rewards: Vec<String>,
}

const VIRTUE_REWARD_PREFIX: &str = "virtue:";

impl QuestRewards {
    /// 新增美德進度獎勵鉤子（序列化於 `special_rewards`，保留既有結構相容性）`[待確認規格]`
    pub fn add_virtue_reward(&mut self, virtue: Virtue, points: i32) {
        let name = virtue_to_key(virtue);
        self.special_rewards
            .push(format!("{VIRTUE_REWARD_PREFIX}{name}:{points}"));
    }

    /// 解析所有美德進度獎勵鉤子 `[待確認規格]`
    pub fn virtue_rewards(&self) -> Vec<(Virtue, i32)> {
        self.special_rewards
            .iter()
            .filter_map(|entry| {
                let rest = entry.strip_prefix(VIRTUE_REWARD_PREFIX)?;
                let (name, points_str) = rest.split_once(':')?;
                let virtue = virtue_from_key(name)?;
                let points = points_str.parse::<i32>().ok()?;
                Some((virtue, points))
            })
            .collect()
    }
}

fn virtue_to_key(virtue: Virtue) -> &'static str {
    match virtue {
        Virtue::Honesty => "Honesty",
        Virtue::Compassion => "Compassion",
        Virtue::Valor => "Valor",
        Virtue::Justice => "Justice",
        Virtue::Sacrifice => "Sacrifice",
        Virtue::Honor => "Honor",
        Virtue::Spirituality => "Spirituality",
        Virtue::Humility => "Humility",
    }
}

fn virtue_from_key(key: &str) -> Option<Virtue> {
    match key {
        "Honesty" => Some(Virtue::Honesty),
        "Compassion" => Some(Virtue::Compassion),
        "Valor" => Some(Virtue::Valor),
        "Justice" => Some(Virtue::Justice),
        "Sacrifice" => Some(Virtue::Sacrifice),
        "Honor" => Some(Virtue::Honor),
        "Spirituality" => Some(Virtue::Spirituality),
        "Humility" => Some(Virtue::Humility),
        _ => None,
    }
}

/// 任務要求
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct QuestRequirements {
    /// 最低等級要求
    pub min_level: u8,
    /// 最高等級要求
    pub max_level: Option<u8>,
    /// 需要的前置任務 ID
    pub prerequisite_quests: Vec<String>,
    /// 需要的技能要求
    pub required_skills: HashMap<u32, u8>, // 技能ID -> 最低等級
    /// 需要的陣營聲望
    pub required_reputation: HashMap<u32, i32>, // 陣營ID -> 最低聲望
    /// 需要的物品
    pub required_items: Vec<(u32, u32)>, // 物品ID, 數量
    /// 時間限制（秒，None 表示無限制）
    pub time_limit: Option<u64>,
    /// 每日可完成次數限制
    pub daily_limit: Option<u8>,
    /// 每週可完成次數限制
    pub weekly_limit: Option<u8>,
    /// 最大完成次數（None 表示無限）
    pub max_completions: Option<u32>,
    /// 其他腳本條件
    pub script_conditions: Vec<String>,
    /// 是否允許重複接取（預設為 false）`[待確認規格]`
    #[serde(default)]
    pub repeatable: bool,
    /// 重複接取冷卻時間（秒，None 表示無冷卻限制）`[待確認規格]`
    #[serde(default)]
    pub cooldown_seconds: Option<u64>,
    /// 目標地圖限制（可選，None 表示不限地圖）`[待確認規格]`
    #[serde(default)]
    pub target_map_id: Option<u8>,
}

impl QuestRequirements {
    /// 創建一個默認的任務要求
    pub fn new() -> Self {
        Self::default()
    }
}

/// 任務狀態轉移與接取驗證錯誤
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum QuestTransitionError {
    /// 非法的狀態轉移
    #[error("非法的任務狀態轉移：{from:?} -> {to:?}")]
    InvalidTransition { from: QuestStatus, to: QuestStatus },
    /// 任務目前未啟用
    #[error("任務 {quest_id} 目前未啟用")]
    QuestDisabled { quest_id: String },
    /// 前置任務尚未完成
    #[error("任務 {quest_id} 前置任務尚未完成：{missing:?}")]
    PrerequisitesNotMet {
        quest_id: String,
        missing: Vec<String>,
    },
    /// 任務不可重複接取
    #[error("任務 {quest_id} 不可重複接取")]
    NotRepeatable { quest_id: String },
    /// 任務仍在冷卻中
    #[error("任務 {quest_id} 冷卻中，剩餘 {remaining_seconds} 秒")]
    CooldownActive {
        quest_id: String,
        remaining_seconds: u64,
    },
    /// 已達完成次數上限
    #[error("任務 {quest_id} 已達限制：{reason}")]
    LimitReached {
        quest_id: String,
        reason: &'static str,
    },
    /// 任務目標尚未全部完成
    #[error("任務 {quest_id} 尚有未完成的必要目標")]
    ObjectivesIncomplete { quest_id: String },
    /// 找不到指定任務目標
    #[error("任務 {quest_id} 不存在目標 {objective_id}")]
    ObjectiveNotFound {
        quest_id: String,
        objective_id: String,
    },
    /// 任務已超過時間限制
    #[error("任務 {quest_id} 已過期")]
    Expired { quest_id: String },
}

/// 任務狀態
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum QuestStatus {
    /// 未接受
    NotStarted,
    /// 已接受，進行中
    InProgress,
    /// 目標已完成，可提交
    Completable,
    /// 已完成
    Completed,
    /// 已失敗
    Failed,
    /// 已放棄
    Abandoned,
}

impl QuestStatus {
    /// 檢查是否為進行中相關狀態（進行中或可回報）
    pub fn is_active(self) -> bool {
        matches!(self, Self::InProgress | Self::Completable)
    }

    /// 檢查狀態轉移是否合法 `[待確認規格]`
    pub fn can_transition_to(self, next: Self) -> bool {
        if self == next {
            return false;
        }
        match self {
            Self::NotStarted => matches!(next, Self::InProgress),
            Self::InProgress => matches!(
                next,
                Self::Completable | Self::Completed | Self::Failed | Self::Abandoned
            ),
            Self::Completable => matches!(
                next,
                Self::Completed | Self::InProgress | Self::Failed | Self::Abandoned
            ),
            Self::Completed | Self::Failed | Self::Abandoned => {
                matches!(next, Self::NotStarted | Self::InProgress)
            }
        }
    }
}

/// 任務數據組件（存儲任務定義）
#[derive(Component, Debug, Clone, Serialize, Deserialize)]
pub struct QuestData {
    /// 任務 ID（唯一標識符）
    pub quest_id: String,
    /// 任務名稱
    pub name: String,
    /// 任務描述
    pub description: String,
    /// 詳細任務描述（可包含多行）
    pub detailed_description: String,
    /// 任務類型
    pub quest_type: QuestType,
    /// 任務目標列表
    pub objectives: Vec<QuestObjective>,
    /// 任務獎勵
    pub rewards: QuestRewards,
    /// 任務要求
    pub requirements: QuestRequirements,
    /// 任務給予者 NPC ID（如果有的話）
    pub giver_npc_id: Option<u32>,
    /// 任務提交者 NPC ID（如果有的話）
    pub turn_in_npc_id: Option<u32>,
    /// 任務腳本路徑（可選）
    pub script_path: Option<String>,
    /// 任務版本（用於更新）
    pub version: u32,
    /// 任務創建時間
    pub created_at: u64,
    /// 任務最後更新時間
    pub updated_at: u64,
    /// 是否啟用
    pub enabled: bool,
}

impl QuestData {
    /// 創建一個新的任務數據
    pub fn new(quest_id: String, name: String, description: String, quest_type: QuestType) -> Self {
        Self {
            quest_id,
            name,
            description,
            detailed_description: String::new(),
            quest_type,
            objectives: Vec::new(),
            rewards: QuestRewards {
                experience: 0,
                gold: 0,
                items: Vec::new(),
                reputation: Vec::new(),
                skill_points: 0,
                titles: Vec::new(),
                special_rewards: Vec::new(),
            },
            requirements: QuestRequirements {
                min_level: 1,
                ..QuestRequirements::default()
            },
            giver_npc_id: None,
            turn_in_npc_id: None,
            script_path: None,
            version: 1,
            created_at: 0,
            updated_at: 0,
            enabled: true,
        }
    }

    /// 添加目標
    pub fn add_objective(&mut self, objective: QuestObjective) {
        self.objectives.push(objective);
    }

    /// 設置獎勵
    pub fn set_rewards(&mut self, rewards: QuestRewards) {
        self.rewards = rewards;
    }

    /// 設置要求
    pub fn set_requirements(&mut self, requirements: QuestRequirements) {
        self.requirements = requirements;
    }

    /// 檢查任務是否可以完成
    pub fn can_complete(&self, progress: &QuestProgress) -> bool {
        let now = chrono::Utc::now().timestamp() as u64;
        self.can_complete_at(progress, now)
    }

    /// 於指定時間點檢查任務是否可以完成
    pub fn can_complete_at(&self, progress: &QuestProgress, now: u64) -> bool {
        if !progress.status.is_active() {
            return false;
        }

        // 檢查所有必要目標是否已完成
        for objective in &self.objectives {
            if !objective.optional && !progress.is_objective_completed(&objective.objective_id) {
                return false;
            }
        }

        !self.is_expired_at(progress, now)
    }

    /// 檢核玩家於指定時間點是否可接取此任務 `[待確認規格]`
    pub fn can_accept(
        &self,
        player_data: &QuestPlayerData,
        now: u64,
    ) -> Result<(), QuestTransitionError> {
        if !self.enabled {
            return Err(QuestTransitionError::QuestDisabled {
                quest_id: self.quest_id.clone(),
            });
        }

        let missing: Vec<String> = self
            .requirements
            .prerequisite_quests
            .iter()
            .filter(|prereq| !player_data.is_quest_completed(prereq))
            .cloned()
            .collect();
        if !missing.is_empty() {
            return Err(QuestTransitionError::PrerequisitesNotMet {
                quest_id: self.quest_id.clone(),
                missing,
            });
        }

        if let Some(max_comp) = self.requirements.max_completions {
            if player_data.completion_count(&self.quest_id) >= max_comp {
                return Err(QuestTransitionError::LimitReached {
                    quest_id: self.quest_id.clone(),
                    reason: "已達最大完成次數上限",
                });
            }
        }

        if let Some(daily_limit) = self.requirements.daily_limit {
            if player_data.has_exceeded_daily_limit(&self.quest_id, daily_limit) {
                return Err(QuestTransitionError::LimitReached {
                    quest_id: self.quest_id.clone(),
                    reason: "已達每日完成次數上限",
                });
            }
        }

        if let Some(weekly_limit) = self.requirements.weekly_limit {
            if player_data.has_exceeded_weekly_limit(&self.quest_id, weekly_limit) {
                return Err(QuestTransitionError::LimitReached {
                    quest_id: self.quest_id.clone(),
                    reason: "已達每週完成次數上限",
                });
            }
        }

        if let Some(existing) = player_data.get_quest_progress(&self.quest_id) {
            match existing.status {
                QuestStatus::InProgress | QuestStatus::Completable => {
                    return Err(QuestTransitionError::InvalidTransition {
                        from: existing.status,
                        to: QuestStatus::InProgress,
                    });
                }
                QuestStatus::Completed => {
                    if !self.requirements.repeatable {
                        return Err(QuestTransitionError::NotRepeatable {
                            quest_id: self.quest_id.clone(),
                        });
                    }
                    if let (Some(cooldown), Some(last_done)) =
                        (self.requirements.cooldown_seconds, existing.completion_time)
                    {
                        let elapsed = now.saturating_sub(last_done);
                        if elapsed < cooldown {
                            return Err(QuestTransitionError::CooldownActive {
                                quest_id: self.quest_id.clone(),
                                remaining_seconds: cooldown - elapsed,
                            });
                        }
                    }
                }
                QuestStatus::NotStarted | QuestStatus::Failed | QuestStatus::Abandoned => {}
            }
        }

        Ok(())
    }

    /// 獲取初始目標進度
    pub fn get_initial_progress(&self) -> HashMap<String, u32> {
        let mut progress = HashMap::new();
        for objective in &self.objectives {
            progress.insert(objective.objective_id.clone(), 0);
        }
        progress
    }

    /// 檢查任務是否已過期
    pub fn is_expired(&self, progress: &QuestProgress) -> bool {
        let now = chrono::Utc::now().timestamp() as u64;
        self.is_expired_at(progress, now)
    }

    /// 於指定時間點檢查任務是否已過期
    pub fn is_expired_at(&self, progress: &QuestProgress, now: u64) -> bool {
        if let Some(time_limit) = self.requirements.time_limit {
            let elapsed = now.saturating_sub(progress.start_time);
            return elapsed > time_limit;
        }

        false
    }
}

/// 任務進度組件（存儲玩家任務進度）
#[derive(Component, Debug, Clone, Serialize, Deserialize)]
pub struct QuestProgress {
    /// 任務 ID
    pub quest_id: String,
    /// 任務狀態
    pub status: QuestStatus,
    /// 目標進度映射（目標ID -> 進度值）
    pub progress: HashMap<String, u32>,
    /// 已完成的目標集合
    pub completed_objectives: HashSet<String>,
    /// 任務開始時間（Unix 時間戳，秒）
    pub start_time: u64,
    /// 任務完成時間（如果已完成，Unix 時間戳，秒）
    pub completion_time: Option<u64>,
    /// 任務失敗時間（如果已失敗，Unix 時間戳，秒）
    pub failure_time: Option<u64>,
    /// 任務放棄時間（如果已放棄，Unix 時間戳，秒）
    pub abandonment_time: Option<u64>,
    /// 任務版本
    pub quest_version: u32,
    /// 進度版本
    pub progress_version: u32,
    /// 自定義數據（用於腳本系統）
    pub custom_data: HashMap<String, String>,
}

impl QuestProgress {
    /// 創建新的任務進度
    pub fn new(quest_id: String, quest_version: u32) -> Self {
        let now = chrono::Utc::now().timestamp() as u64;
        Self {
            quest_id,
            status: QuestStatus::NotStarted,
            progress: HashMap::new(),
            completed_objectives: HashSet::new(),
            start_time: now,
            completion_time: None,
            failure_time: None,
            abandonment_time: None,
            quest_version,
            progress_version: 1,
            custom_data: HashMap::new(),
        }
    }

    /// 開始任務
    pub fn start(&mut self) {
        self.status = QuestStatus::InProgress;
        self.start_time = chrono::Utc::now().timestamp() as u64;
        self.progress_version += 1;
    }

    /// 更新目標進度
    pub fn update_objective(&mut self, objective_id: &str, current_value: u32) -> bool {
        self.progress
            .insert(objective_id.to_string(), current_value);
        self.progress_version += 1;
        true
    }

    /// 完成目標
    pub fn complete_objective(&mut self, objective_id: &str) -> bool {
        if self.completed_objectives.insert(objective_id.to_string()) {
            self.progress_version += 1;
            true
        } else {
            false
        }
    }

    /// 檢查目標是否已完成
    pub fn is_objective_completed(&self, objective_id: &str) -> bool {
        self.completed_objectives.contains(objective_id)
    }

    /// 獲取目標進度值
    pub fn get_objective_progress(&self, objective_id: &str) -> u32 {
        self.progress.get(objective_id).copied().unwrap_or(0)
    }

    /// 完成任務
    pub fn complete(&mut self) {
        self.status = QuestStatus::Completed;
        self.completion_time = Some(chrono::Utc::now().timestamp() as u64);
        self.progress_version += 1;
    }

    /// 失敗任務
    pub fn fail(&mut self) {
        self.status = QuestStatus::Failed;
        self.failure_time = Some(chrono::Utc::now().timestamp() as u64);
        self.progress_version += 1;
    }

    /// 放棄任務
    pub fn abandon(&mut self) {
        self.status = QuestStatus::Abandoned;
        self.abandonment_time = Some(chrono::Utc::now().timestamp() as u64);
        self.progress_version += 1;
    }

    /// 重置任務進度
    pub fn reset(&mut self) {
        self.status = QuestStatus::NotStarted;
        self.progress.clear();
        self.completed_objectives.clear();
        self.start_time = chrono::Utc::now().timestamp() as u64;
        self.completion_time = None;
        self.failure_time = None;
        self.abandonment_time = None;
        self.progress_version += 1;
    }

    /// 執行受檢核的狀態轉移
    pub fn transition_to(
        &mut self,
        next: QuestStatus,
        now: u64,
    ) -> Result<(), QuestTransitionError> {
        if !self.status.can_transition_to(next) {
            return Err(QuestTransitionError::InvalidTransition {
                from: self.status,
                to: next,
            });
        }
        self.status = next;
        match next {
            QuestStatus::InProgress => {
                if self.start_time == 0 {
                    self.start_time = now;
                }
            }
            QuestStatus::Completed => {
                self.completion_time = Some(now);
            }
            QuestStatus::Failed => {
                self.failure_time = Some(now);
            }
            QuestStatus::Abandoned => {
                self.abandonment_time = Some(now);
            }
            QuestStatus::NotStarted => {
                self.progress.clear();
                self.completed_objectives.clear();
                self.start_time = now;
                self.failure_time = None;
                self.abandonment_time = None;
            }
            QuestStatus::Completable => {}
        }
        self.progress_version += 1;
        Ok(())
    }

    /// 嘗試開始任務（僅允許從 `NotStarted` 轉移）
    pub fn try_start(&mut self, now: u64) -> Result<(), QuestTransitionError> {
        if self.status != QuestStatus::NotStarted {
            return Err(QuestTransitionError::InvalidTransition {
                from: self.status,
                to: QuestStatus::InProgress,
            });
        }
        self.start_time = now;
        self.status = QuestStatus::InProgress;
        self.progress_version += 1;
        Ok(())
    }

    /// 嘗試標記任務為可回報（必須處於 `InProgress`、未過期且所有必要目標已完成）
    pub fn try_mark_completable(
        &mut self,
        quest: &QuestData,
        now: u64,
    ) -> Result<(), QuestTransitionError> {
        if self.status != QuestStatus::InProgress {
            return Err(QuestTransitionError::InvalidTransition {
                from: self.status,
                to: QuestStatus::Completable,
            });
        }
        if quest.is_expired_at(self, now) {
            return Err(QuestTransitionError::Expired {
                quest_id: self.quest_id.clone(),
            });
        }
        if !quest.can_complete_at(self, now) {
            return Err(QuestTransitionError::ObjectivesIncomplete {
                quest_id: self.quest_id.clone(),
            });
        }
        self.transition_to(QuestStatus::Completable, now)
    }

    /// 嘗試完成任務（必須處於 `InProgress` 或 `Completable`、未過期且所有必要目標已完成）
    pub fn try_complete(
        &mut self,
        quest: &QuestData,
        now: u64,
    ) -> Result<(), QuestTransitionError> {
        if !self.status.is_active() {
            return Err(QuestTransitionError::InvalidTransition {
                from: self.status,
                to: QuestStatus::Completed,
            });
        }
        if quest.is_expired_at(self, now) {
            return Err(QuestTransitionError::Expired {
                quest_id: self.quest_id.clone(),
            });
        }
        if !quest.can_complete_at(self, now) {
            return Err(QuestTransitionError::ObjectivesIncomplete {
                quest_id: self.quest_id.clone(),
            });
        }
        self.transition_to(QuestStatus::Completed, now)
    }

    /// 嘗試標記任務失敗
    pub fn try_fail(&mut self, now: u64) -> Result<(), QuestTransitionError> {
        self.transition_to(QuestStatus::Failed, now)
    }

    /// 嘗試放棄任務
    pub fn try_abandon(&mut self, now: u64) -> Result<(), QuestTransitionError> {
        self.transition_to(QuestStatus::Abandoned, now)
    }

    /// 重新接取任務（支援 `Completed` 可重複任務冷卻檢核，或 `Failed` / `Abandoned` 重接；保留 `completion_time` 作冷卻基準）
    pub fn try_restart(&mut self, quest: &QuestData, now: u64) -> Result<(), QuestTransitionError> {
        match self.status {
            QuestStatus::Completed => {
                if !quest.requirements.repeatable {
                    return Err(QuestTransitionError::NotRepeatable {
                        quest_id: self.quest_id.clone(),
                    });
                }
                if let (Some(cooldown), Some(last_done)) =
                    (quest.requirements.cooldown_seconds, self.completion_time)
                {
                    let elapsed = now.saturating_sub(last_done);
                    if elapsed < cooldown {
                        return Err(QuestTransitionError::CooldownActive {
                            quest_id: self.quest_id.clone(),
                            remaining_seconds: cooldown - elapsed,
                        });
                    }
                }
            }
            QuestStatus::Failed | QuestStatus::Abandoned => {}
            other => {
                return Err(QuestTransitionError::InvalidTransition {
                    from: other,
                    to: QuestStatus::InProgress,
                });
            }
        }

        self.status = QuestStatus::InProgress;
        self.progress.clear();
        self.completed_objectives.clear();
        self.start_time = now;
        self.failure_time = None;
        self.abandonment_time = None;
        self.quest_version = quest.version;
        self.progress_version += 1;
        Ok(())
    }

    /// 依任務定義更新目標進度，夾限於目標需求上限並在達標時自動標記目標與任務可回報狀態
    pub fn update_objective_for_quest(
        &mut self,
        quest: &QuestData,
        objective_id: &str,
        value: u32,
        now: u64,
    ) -> Result<bool, QuestTransitionError> {
        if !self.status.is_active() {
            return Err(QuestTransitionError::InvalidTransition {
                from: self.status,
                to: QuestStatus::InProgress,
            });
        }
        if quest.is_expired_at(self, now) {
            return Err(QuestTransitionError::Expired {
                quest_id: self.quest_id.clone(),
            });
        }

        let objective = quest
            .objectives
            .iter()
            .find(|obj| obj.objective_id == objective_id)
            .ok_or_else(|| QuestTransitionError::ObjectiveNotFound {
                quest_id: self.quest_id.clone(),
                objective_id: objective_id.to_string(),
            })?;

        let required = objective.objective_type.required_count();
        let clamped = value.min(required);
        self.progress.insert(objective_id.to_string(), clamped);
        if objective.objective_type.is_satisfied(clamped) {
            self.completed_objectives.insert(objective_id.to_string());
        } else {
            self.completed_objectives.remove(objective_id);
        }
        self.progress_version += 1;

        if self.status == QuestStatus::InProgress && quest.can_complete_at(self, now) {
            self.status = QuestStatus::Completable;
            return Ok(true);
        }

        Ok(false)
    }
}

/// 任務管理器資源
#[derive(Resource, Debug)]
pub struct QuestManager {
    /// 已註冊的任務映射（任務ID -> 任務數據）
    pub registered_quests: HashMap<String, QuestData>,
    /// 任務分類映射（分類名稱 -> 任務ID列表）
    pub quest_categories: HashMap<String, Vec<String>>,
    /// 任務腳本目錄
    pub script_directory: String,
    /// 任務數據庫路徑
    pub database_path: String,
    /// 任務統計信息
    pub stats: QuestStats,
    /// 任務事件隊列
    pub event_queue: Vec<QuestEvent>,
    /// 任務更新隊列
    pub update_queue: Vec<QuestUpdate>,
    /// 持久化儲存抽象介面
    pub persistence: Option<Arc<dyn QuestStore>>,
}

/// 任務統計信息
#[derive(Debug, Clone)]
pub struct QuestStats {
    /// 總任務數量
    pub total_quests: u32,
    /// 活躍任務數量（正在進行的任務）
    pub active_quests: u32,
    /// 今日完成的任務數量
    pub completed_today: u32,
    /// 本週完成的任務數量
    pub completed_this_week: u32,
    /// 總完成次數
    pub total_completions: u32,
    /// 任務成功率（完成/開始）
    pub success_rate: f32,
    /// 平均完成時間（秒）
    pub avg_completion_time: f32,
    /// 最後更新時間
    pub last_update: Instant,
}

impl Default for QuestStats {
    fn default() -> Self {
        Self {
            total_quests: 0,
            active_quests: 0,
            completed_today: 0,
            completed_this_week: 0,
            total_completions: 0,
            success_rate: 0.0,
            avg_completion_time: 0.0,
            last_update: Instant::now(),
        }
    }
}

/// 任務事件
#[derive(Debug, Clone)]
pub enum QuestEvent {
    /// 任務已接受
    QuestAccepted {
        entity_id: u32,
        quest_id: String,
        timestamp: u64,
    },
    /// 任務進度更新
    QuestProgressUpdated {
        entity_id: u32,
        quest_id: String,
        objective_id: String,
        progress: u32,
        timestamp: u64,
    },
    /// 目標已完成
    ObjectiveCompleted {
        entity_id: u32,
        quest_id: String,
        objective_id: String,
        timestamp: u64,
    },
    /// 任務可完成
    QuestCompletable {
        entity_id: u32,
        quest_id: String,
        timestamp: u64,
    },
    /// 任務已完成
    QuestCompleted {
        entity_id: u32,
        quest_id: String,
        rewards: QuestRewards,
        completion_time: Duration,
        timestamp: u64,
    },
    /// 任務已失敗
    QuestFailed {
        entity_id: u32,
        quest_id: String,
        reason: String,
        timestamp: u64,
    },
    /// 任務已放棄
    QuestAbandoned {
        entity_id: u32,
        quest_id: String,
        timestamp: u64,
    },
}

/// 任務更新
#[derive(Debug, Clone)]
pub enum QuestUpdate {
    /// 註冊新任務
    RegisterQuest { quest_data: QuestData },
    /// 更新任務數據
    UpdateQuest {
        quest_id: String,
        quest_data: QuestData,
    },
    /// 卸載任務
    UnregisterQuest { quest_id: String },
    /// 重新加載所有任務
    ReloadAllQuests,
    /// 清理過期數據
    CleanupOldData { max_age_days: u32 },
}

impl Default for QuestManager {
    fn default() -> Self {
        Self {
            registered_quests: HashMap::new(),
            quest_categories: HashMap::new(),
            script_directory: "scripts/quests".to_string(),
            database_path: "data/quests".to_string(),
            stats: QuestStats::default(),
            event_queue: Vec::new(),
            update_queue: Vec::new(),
            persistence: None,
        }
    }
}

impl QuestManager {
    /// 設置持久化資源
    pub fn set_persistence(&mut self, persistence: Arc<dyn QuestStore>) {
        self.persistence = Some(persistence);
        info!("🔗 任務管理器已連接持久化資源");
    }

    /// 獲取持久化資源
    pub fn get_persistence(&self) -> Option<Arc<dyn QuestStore>> {
        self.persistence.clone()
    }

    /// 從持久化存儲加載玩家任務數據
    pub async fn load_player_quests(&self, player_id: u32) -> Result<Vec<QuestProgress>, String> {
        if let Some(persistence) = &self.persistence {
            match persistence.load_player_data(player_id).await {
                Ok(player_data) => Ok(player_data.quests),
                Err(e) => Err(format!("加載玩家 {} 任務數據失敗: {}", player_id, e)),
            }
        } else {
            Err("持久化資源未設置".to_string())
        }
    }

    /// 保存玩家任務數據到持久化存儲
    pub async fn save_player_quests(
        &self,
        player_id: u32,
        quests: &[QuestProgress],
    ) -> Result<(), String> {
        if let Some(persistence) = &self.persistence {
            let mut player_data = persistence
                .load_player_data(player_id)
                .await
                .map_err(|e| format!("加載玩家 {} 數據失敗: {}", player_id, e))?;

            // 更新任務列表
            player_data.quests = quests.to_vec();

            persistence
                .save_player_data(player_id, &player_data)
                .await
                .map_err(|e| format!("保存玩家 {} 任務數據失敗: {}", player_id, e))
        } else {
            Err("持久化資源未設置".to_string())
        }
    }

    /// 保存單個任務進度到持久化存儲
    pub async fn save_quest_progress(
        &self,
        player_id: u32,
        progress: &QuestProgress,
    ) -> Result<(), String> {
        if let Some(persistence) = &self.persistence {
            persistence
                .save_player_quest_progress(player_id, progress.clone())
                .await
                .map_err(|e| format!("保存任務進度失敗: {}", e))
        } else {
            Err("持久化資源未設置".to_string())
        }
    }

    /// 記錄任務完成到持久化存儲
    pub async fn record_quest_completion(
        &self,
        player_id: u32,
        quest_id: &str,
    ) -> Result<(), String> {
        if let Some(persistence) = &self.persistence {
            persistence
                .record_quest_completion(player_id, quest_id)
                .await
                .map_err(|e| format!("記錄任務完成失敗: {}", e))
        } else {
            Err("持久化資源未設置".to_string())
        }
    }

    /// 執行自動保存
    pub async fn auto_save(&self) -> Result<(), String> {
        if let Some(persistence) = &self.persistence {
            persistence
                .auto_save()
                .await
                .map_err(|e| format!("自動保存失敗: {}", e))
        } else {
            Err("持久化資源未設置".to_string())
        }
    }

    /// 檢查並執行自動保存
    pub async fn check_and_auto_save(&self) -> Result<bool, String> {
        if let Some(persistence) = &self.persistence {
            persistence
                .check_auto_save()
                .await
                .map_err(|e| format!("檢查自動保存失敗: {}", e))
        } else {
            Err("持久化資源未設置".to_string())
        }
    }

    /// 註冊新任務
    pub fn register_quest(&mut self, quest_data: QuestData) -> Result<(), String> {
        let quest_id = quest_data.quest_id.clone();

        if self.registered_quests.contains_key(&quest_id) {
            return Err(format!("任務已存在: {}", quest_id));
        }

        self.registered_quests.insert(quest_id.clone(), quest_data);
        self.stats.total_quests += 1;

        info!("📝 註冊新任務: {}", quest_id);
        Ok(())
    }

    /// 獲取任務數據
    pub fn get_quest(&self, quest_id: &str) -> Option<&QuestData> {
        self.registered_quests.get(quest_id)
    }

    /// 獲取任務數據的可變引用
    pub fn get_quest_mut(&mut self, quest_id: &str) -> Option<&mut QuestData> {
        self.registered_quests.get_mut(quest_id)
    }

    /// 卸載任務
    pub fn unregister_quest(&mut self, quest_id: &str) -> bool {
        if self.registered_quests.remove(quest_id).is_some() {
            self.stats.total_quests = self.stats.total_quests.saturating_sub(1);
            info!("🗑️ 卸載任務: {}", quest_id);
            true
        } else {
            false
        }
    }

    /// 添加任務到分類
    pub fn add_to_category(&mut self, category: &str, quest_id: &str) {
        self.quest_categories
            .entry(category.to_string())
            .or_default()
            .push(quest_id.to_string());
    }

    /// 從分類中移除任務
    pub fn remove_from_category(&mut self, category: &str, quest_id: &str) {
        if let Some(quests) = self.quest_categories.get_mut(category) {
            quests.retain(|id| id != quest_id);
            if quests.is_empty() {
                self.quest_categories.remove(category);
            }
        }
    }

    /// 獲取分類中的任務
    pub fn get_quests_in_category(&self, category: &str) -> Vec<&QuestData> {
        self.quest_categories
            .get(category)
            .map(|quest_ids| {
                quest_ids
                    .iter()
                    .filter_map(|id| self.registered_quests.get(id))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// 添加事件到隊列
    pub fn add_event(&mut self, event: QuestEvent) {
        self.event_queue.push(event);

        // 限制隊列大小
        if self.event_queue.len() > 1000 {
            self.event_queue.remove(0);
        }
    }

    /// 添加更新到隊列
    pub fn add_update(&mut self, update: QuestUpdate) {
        self.update_queue.push(update);
    }

    /// 處理更新隊列
    pub fn process_updates(&mut self) {
        let updates = std::mem::take(&mut self.update_queue);

        for update in updates {
            match update {
                QuestUpdate::RegisterQuest { quest_data } => {
                    let _ = self.register_quest(quest_data);
                }
                QuestUpdate::UpdateQuest {
                    quest_id,
                    quest_data,
                } => {
                    if let Some(existing_quest) = self.registered_quests.get_mut(&quest_id) {
                        *existing_quest = quest_data;
                        info!("🔄 更新任務: {}", quest_id);
                    }
                }
                QuestUpdate::UnregisterQuest { quest_id } => {
                    self.unregister_quest(&quest_id);
                }
                QuestUpdate::ReloadAllQuests => {
                    info!("🔄 重新加載所有任務");
                    // 這裡應該從文件系統重新加載任務
                }
                QuestUpdate::CleanupOldData { max_age_days } => {
                    self.cleanup_old_data(max_age_days);
                }
            }
        }
    }

    /// 清理舊數據
    pub fn cleanup_old_data(&mut self, _max_age_days: u32) {
        // 實現數據清理邏輯
        info!("🧹 清理任務數據");
    }

    /// 更新統計信息
    pub fn update_stats(&mut self) {
        self.stats.last_update = Instant::now();
    }
}

/// 任務系統
pub struct QuestSystem;

impl QuestSystem {
    /// 初始化任務系統
    pub fn init(mut commands: Commands) {
        info!("🚀 初始化任務系統...");

        // 創建任務管理器
        let quest_manager = QuestManager::default();
        commands.insert_resource(quest_manager);

        info!("✅ 任務系統初始化完成");
    }

    /// 處理任務更新隊列
    pub fn process_quest_updates(mut quest_manager: ResMut<QuestManager>) {
        quest_manager.process_updates();
    }

    /// 處理任務事件隊列
    pub fn process_quest_events(mut quest_manager: ResMut<QuestManager>) {
        let events = std::mem::take(&mut quest_manager.event_queue);

        for event in events {
            match event {
                QuestEvent::QuestAccepted {
                    entity_id,
                    quest_id,
                    timestamp: _,
                } => {
                    info!("📥 實體 {} 接受了任務: {}", entity_id, quest_id);
                }
                QuestEvent::QuestProgressUpdated {
                    entity_id,
                    quest_id,
                    objective_id,
                    progress,
                    timestamp: _,
                } => {
                    debug!(
                        "📊 實體 {} 任務 {} 目標 {} 進度更新: {}",
                        entity_id, quest_id, objective_id, progress
                    );
                }
                QuestEvent::ObjectiveCompleted {
                    entity_id,
                    quest_id,
                    objective_id,
                    timestamp: _,
                } => {
                    info!(
                        "✅ 實體 {} 任務 {} 目標 {} 已完成",
                        entity_id, quest_id, objective_id
                    );
                }
                QuestEvent::QuestCompletable {
                    entity_id,
                    quest_id,
                    timestamp: _,
                } => {
                    info!("🎯 實體 {} 任務 {} 可完成", entity_id, quest_id);
                }
                QuestEvent::QuestCompleted {
                    entity_id,
                    quest_id,
                    rewards: _,
                    completion_time,
                    timestamp: _,
                } => {
                    info!(
                        "🏆 實體 {} 完成了任務: {} (耗時: {:?})",
                        entity_id, quest_id, completion_time
                    );
                }
                QuestEvent::QuestFailed {
                    entity_id,
                    quest_id,
                    reason,
                    timestamp: _,
                } => {
                    warn!("❌ 實體 {} 任務 {} 失敗: {}", entity_id, quest_id, reason);
                }
                QuestEvent::QuestAbandoned {
                    entity_id,
                    quest_id,
                    timestamp: _,
                } => {
                    warn!("🚫 實體 {} 放棄了任務: {}", entity_id, quest_id);
                }
            }
        }
    }

    /// 更新任務統計信息
    pub fn update_quest_stats(mut quest_manager: ResMut<QuestManager>) {
        quest_manager.update_stats();
    }

    /// 檢查任務時間限制
    pub fn check_quest_time_limits(
        mut quest_manager: ResMut<QuestManager>,
        mut query: Query<(&mut QuestProgress, &QuestData)>,
    ) {
        let now = chrono::Utc::now().timestamp() as u64;

        for (mut progress, quest_data) in query.iter_mut() {
            if progress.status != QuestStatus::InProgress {
                continue;
            }

            // 檢查時間限制
            if let Some(time_limit) = quest_data.requirements.time_limit {
                let elapsed = now.saturating_sub(progress.start_time);
                if elapsed > time_limit {
                    progress.fail();

                    quest_manager.add_event(QuestEvent::QuestFailed {
                        entity_id: 0, // 需要從實體獲取
                        quest_id: quest_data.quest_id.clone(),
                        reason: format!("時間限制已過 ({}秒)", time_limit),
                        timestamp: now,
                    });
                }
            }
        }
    }

    /// 處理任務目標更新
    pub fn process_quest_objectives(
        mut quest_manager: ResMut<QuestManager>,
        mut query: Query<(&mut QuestProgress, &QuestData)>,
    ) {
        for (mut progress, quest_data) in query.iter_mut() {
            if progress.status != QuestStatus::InProgress {
                continue;
            }

            // 檢查所有目標是否已完成
            let mut all_required_completed = true;

            for objective in &quest_data.objectives {
                if !objective.optional && !progress.is_objective_completed(&objective.objective_id)
                {
                    all_required_completed = false;
                    break;
                }
            }

            // 如果所有必要目標都已完成，標記為可完成
            if all_required_completed && progress.status != QuestStatus::Completable {
                progress.status = QuestStatus::Completable;

                quest_manager.add_event(QuestEvent::QuestCompletable {
                    entity_id: 0, // 需要從實體獲取
                    quest_id: quest_data.quest_id.clone(),
                    timestamp: chrono::Utc::now().timestamp() as u64,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_quest_data_creation() {
        let quest_data = QuestData::new(
            "test_quest_001".to_string(),
            "測試任務".to_string(),
            "這是一個測試任務".to_string(),
            QuestType::KillQuest,
        );

        assert_eq!(quest_data.quest_id, "test_quest_001");
        assert_eq!(quest_data.name, "測試任務");
        assert_eq!(quest_data.description, "這是一個測試任務");
        assert_eq!(quest_data.quest_type, QuestType::KillQuest);
        assert!(quest_data.objectives.is_empty());
        assert_eq!(quest_data.rewards.experience, 0);
        assert_eq!(quest_data.requirements.min_level, 1);
        assert!(quest_data.enabled);
    }

    #[test]
    fn test_quest_progress_basic() {
        let mut progress = QuestProgress::new("test_quest_001".to_string(), 1);

        assert_eq!(progress.quest_id, "test_quest_001");
        assert_eq!(progress.status, QuestStatus::NotStarted);
        assert!(progress.progress.is_empty());
        assert!(progress.completed_objectives.is_empty());

        // 開始任務
        progress.start();
        assert_eq!(progress.status, QuestStatus::InProgress);

        // 更新目標進度
        progress.update_objective("kill_rats", 3);
        assert_eq!(progress.get_objective_progress("kill_rats"), 3);

        // 完成目標
        progress.complete_objective("kill_rats");
        assert!(progress.is_objective_completed("kill_rats"));

        // 完成任務
        progress.complete();
        assert_eq!(progress.status, QuestStatus::Completed);
        assert!(progress.completion_time.is_some());
    }

    #[test]
    fn test_quest_manager_basic() {
        let mut manager = QuestManager::default();

        // 創建測試任務
        let quest_data = QuestData::new(
            "test_quest_001".to_string(),
            "測試任務".to_string(),
            "這是一個測試任務".to_string(),
            QuestType::KillQuest,
        );

        // 註冊任務
        let result = manager.register_quest(quest_data);
        assert!(result.is_ok());
        assert_eq!(manager.stats.total_quests, 1);

        // 獲取任務
        let quest = manager.get_quest("test_quest_001");
        assert!(quest.is_some());
        assert_eq!(quest.unwrap().name, "測試任務");

        // 卸載任務
        let removed = manager.unregister_quest("test_quest_001");
        assert!(removed);
        assert_eq!(manager.stats.total_quests, 0);
    }

    #[test]
    fn test_quest_state_machine_transitions_and_validation() {
        let mut quest = QuestData::new(
            "kill_and_talk".to_string(),
            "清理鼠患".to_string(),
            "擊殺老鼠並回報".to_string(),
            QuestType::KillQuest,
        );
        quest.requirements.time_limit = Some(600);
        quest.add_objective(QuestObjective {
            objective_id: "kill_rats".to_string(),
            objective_type: QuestObjectiveType::Kill {
                monster_id: 101,
                required_count: 3,
            },
            description: "擊殺 3 隻巨鼠".to_string(),
            optional: false,
            order: 1,
            prerequisites: Vec::new(),
            condition: None,
        });

        let mut progress = QuestProgress::new(quest.quest_id.clone(), quest.version);
        // 禁止未接取直接完成或標記可回報
        assert!(matches!(
            progress.try_complete(&quest, 100),
            Err(QuestTransitionError::InvalidTransition {
                from: QuestStatus::NotStarted,
                to: QuestStatus::Completed,
            })
        ));
        assert!(matches!(
            progress.try_mark_completable(&quest, 100),
            Err(QuestTransitionError::InvalidTransition {
                from: QuestStatus::NotStarted,
                to: QuestStatus::Completable,
            })
        ));

        // 開始任務
        progress
            .try_start(100)
            .expect("NotStarted -> InProgress 應成功");
        assert_eq!(progress.status, QuestStatus::InProgress);

        // 目標未完成時不可標記可回報或完成
        assert!(matches!(
            progress.try_mark_completable(&quest, 120),
            Err(QuestTransitionError::ObjectivesIncomplete { .. })
        ));
        assert!(matches!(
            progress.try_complete(&quest, 120),
            Err(QuestTransitionError::ObjectivesIncomplete { .. })
        ));

        // 更新目標進度並夾限（超過 3 只計 3），達標後自動轉為 Completable
        let became_completable = progress
            .update_objective_for_quest(&quest, "kill_rats", 5, 130)
            .expect("更新目標應成功");
        assert!(became_completable);
        assert_eq!(progress.get_objective_progress("kill_rats"), 3);
        assert_eq!(progress.status, QuestStatus::Completable);

        // 過期後不可完成
        assert!(matches!(
            progress.try_complete(&quest, 800),
            Err(QuestTransitionError::Expired { .. })
        ));

        // 時限內可完成
        progress
            .try_complete(&quest, 200)
            .expect("應可正常完成任務");
        assert_eq!(progress.status, QuestStatus::Completed);
        assert_eq!(progress.completion_time, Some(200));
    }

    #[test]
    fn test_quest_accept_prerequisites_repeatable_and_cooldown() {
        let mut prereq = QuestData::new(
            "intro_talk".to_string(),
            "村長問候".to_string(),
            "與村長對話".to_string(),
            QuestType::TalkQuest,
        );
        prereq.add_objective(QuestObjective {
            objective_id: "talk_elder".to_string(),
            objective_type: QuestObjectiveType::Talk { npc_id: 1 },
            description: "與村長交談".to_string(),
            optional: false,
            order: 1,
            prerequisites: Vec::new(),
            condition: None,
        });
        prereq.rewards.add_virtue_reward(Virtue::Compassion, 15);
        assert_eq!(
            prereq.rewards.virtue_rewards(),
            vec![(Virtue::Compassion, 15)]
        );

        let mut repeatable_quest = QuestData::new(
            "daily_patrol".to_string(),
            "巡邏任務".to_string(),
            "抵達哨塔".to_string(),
            QuestType::ExploreQuest,
        );
        repeatable_quest.requirements.prerequisite_quests = vec!["intro_talk".to_string()];
        repeatable_quest.requirements.repeatable = true;
        repeatable_quest.requirements.cooldown_seconds = Some(300);
        repeatable_quest.add_objective(QuestObjective {
            objective_id: "reach_tower".to_string(),
            objective_type: QuestObjectiveType::Explore {
                x: 1500,
                y: 1600,
                range: 5,
            },
            description: "抵達北哨塔".to_string(),
            optional: false,
            order: 1,
            prerequisites: Vec::new(),
            condition: None,
        });

        let mut player = QuestPlayerData::new(77);
        // 前置未完成不可接取
        assert!(matches!(
            player.accept_quest(&repeatable_quest, 1000),
            Err(QuestTransitionError::PrerequisitesNotMet { .. })
        ));

        // 接取並完成前置任務
        player
            .accept_quest(&prereq, 1000)
            .expect("應可接取前置任務");
        player
            .get_quest_progress_mut("intro_talk")
            .unwrap()
            .update_objective_for_quest(&prereq, "talk_elder", 1, 1010)
            .unwrap();
        player
            .complete_quest(&prereq, 1020)
            .expect("應可完成前置任務");

        // 不可重複任務禁止重接
        assert!(matches!(
            player.accept_quest(&prereq, 1030),
            Err(QuestTransitionError::NotRepeatable { .. })
        ));

        // 可重複任務接取、完成後進入冷卻
        player
            .accept_quest(&repeatable_quest, 1050)
            .expect("前置完成後應可接取巡邏任務");
        // 進行中不可重複接取
        assert!(matches!(
            player.accept_quest(&repeatable_quest, 1060),
            Err(QuestTransitionError::InvalidTransition {
                from: QuestStatus::InProgress,
                to: QuestStatus::InProgress,
            })
        ));
        player
            .get_quest_progress_mut("daily_patrol")
            .unwrap()
            .update_objective_for_quest(&repeatable_quest, "reach_tower", 1, 1100)
            .unwrap();
        player
            .complete_quest(&repeatable_quest, 1200)
            .expect("應可完成巡邏任務");

        // 冷卻期間（1200 + 300 = 1500）拒絕重接
        assert!(matches!(
            player.accept_quest(&repeatable_quest, 1400),
            Err(QuestTransitionError::CooldownActive {
                remaining_seconds: 100,
                ..
            })
        ));

        // 冷卻結束後可重接，且保留歷史完成次數
        player
            .accept_quest(&repeatable_quest, 1500)
            .expect("冷卻結束後應可重接");
        assert_eq!(player.completion_count("daily_patrol"), 1);
        assert!(player.is_quest_completed("daily_patrol"));
        assert_eq!(
            player.get_quest_progress("daily_patrol").unwrap().status,
            QuestStatus::InProgress
        );
    }
}
