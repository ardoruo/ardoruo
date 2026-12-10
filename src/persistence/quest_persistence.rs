//! 任務領域模型與 ECS 持久化資源 (Quest Persistence)
//!
//! 定義 `QuestPlayerData`、每日/每週週期解析工具與 `QuestPersistenceResource`；
//! 實際儲存操作已由 `SqliteQuestStore`（WAL 模式）承擔。

use std::collections::HashMap;
use std::sync::Arc;

use bevy_ecs::prelude::*;
use chrono;
use serde::{Deserialize, Serialize};

use crate::core::ecs::systems::quest_system::{
    QuestData, QuestProgress, QuestStatus, QuestTransitionError,
};

/// 任務玩家數據（用於持久化）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuestPlayerData {
    /// 玩家 ID
    pub player_id: u32,
    /// 任務進度列表
    pub quests: Vec<QuestProgress>,
    /// 最後保存時間
    pub last_save: u64,
    /// 任務完成次數統計
    pub completion_stats: HashMap<String, u32>,
    /// 每日任務完成記錄（日期 -> 任務ID列表）
    pub daily_completions: HashMap<String, Vec<String>>,
    /// 每週任務完成記錄（週數 -> 任務ID列表）
    pub weekly_completions: HashMap<String, Vec<String>>,
}

impl QuestPlayerData {
    /// 創建新的玩家任務數據
    pub fn new(player_id: u32) -> Self {
        Self {
            player_id,
            quests: Vec::new(),
            last_save: 0,
            completion_stats: HashMap::new(),
            daily_completions: HashMap::new(),
            weekly_completions: HashMap::new(),
        }
    }

    /// 獲取指定任務的進度
    pub fn get_quest_progress(&self, quest_id: &str) -> Option<&QuestProgress> {
        self.quests.iter().find(|q| q.quest_id == quest_id)
    }

    /// 獲取指定任務的進度（可變引用）
    pub fn get_quest_progress_mut(&mut self, quest_id: &str) -> Option<&mut QuestProgress> {
        self.quests.iter_mut().find(|q| q.quest_id == quest_id)
    }

    /// 查詢指定狀態的所有任務進度
    pub fn quests_by_status(&self, status: QuestStatus) -> Vec<&QuestProgress> {
        self.quests.iter().filter(|q| q.status == status).collect()
    }

    /// 查詢進行中任務（包含進行中與可回報）
    pub fn active_quests(&self) -> Vec<&QuestProgress> {
        self.quests
            .iter()
            .filter(|q| q.status.is_active())
            .collect()
    }

    /// 查詢可回報任務
    pub fn completable_quests(&self) -> Vec<&QuestProgress> {
        self.quests_by_status(QuestStatus::Completable)
    }

    /// 查詢已完成任務記錄
    pub fn completed_quests(&self) -> Vec<&QuestProgress> {
        self.quests_by_status(QuestStatus::Completed)
    }

    /// 查詢任務是否曾完成（含可重複任務歷史完成統計與當前完成狀態）
    pub fn is_quest_completed(&self, quest_id: &str) -> bool {
        self.completion_count(quest_id) > 0
            || self
                .get_quest_progress(quest_id)
                .is_some_and(|q| q.status == QuestStatus::Completed)
    }

    /// 查詢指定任務的累計完成次數
    pub fn completion_count(&self, quest_id: &str) -> u32 {
        self.completion_stats.get(quest_id).copied().unwrap_or(0)
    }

    /// 查詢指定任務最近一次完成時間（Unix 秒）
    pub fn last_completion_time(&self, quest_id: &str) -> Option<u64> {
        self.get_quest_progress(quest_id)
            .and_then(|q| q.completion_time)
    }

    /// 檢核並為玩家接取或重接指定任務
    pub fn accept_quest(
        &mut self,
        quest: &QuestData,
        now: u64,
    ) -> Result<&QuestProgress, QuestTransitionError> {
        quest.can_accept(self, now)?;
        let quest_id = quest.quest_id.clone();

        if let Some(existing) = self.get_quest_progress_mut(&quest_id) {
            match existing.status {
                QuestStatus::NotStarted => existing.try_start(now)?,
                QuestStatus::Completed | QuestStatus::Failed | QuestStatus::Abandoned => {
                    existing.try_restart(quest, now)?;
                }
                QuestStatus::InProgress | QuestStatus::Completable => {
                    return Err(QuestTransitionError::InvalidTransition {
                        from: existing.status,
                        to: QuestStatus::InProgress,
                    });
                }
            }
        } else {
            let mut progress = QuestProgress::new(quest_id.clone(), quest.version);
            progress.progress = quest.get_initial_progress();
            progress.try_start(now)?;
            self.quests.push(progress);
        }

        self.last_save = now;
        self.get_quest_progress(&quest_id)
            .ok_or(QuestTransitionError::InvalidTransition {
                from: QuestStatus::NotStarted,
                to: QuestStatus::InProgress,
            })
    }

    /// 檢核並完成玩家進行中或可回報的任務，同步記錄完成統計
    pub fn complete_quest(
        &mut self,
        quest: &QuestData,
        now: u64,
    ) -> Result<(), QuestTransitionError> {
        let existing = self.get_quest_progress_mut(&quest.quest_id).ok_or(
            QuestTransitionError::InvalidTransition {
                from: QuestStatus::NotStarted,
                to: QuestStatus::Completed,
            },
        )?;
        existing.try_complete(quest, now)?;
        self.record_quest_completion(&quest.quest_id);
        self.last_save = now;
        Ok(())
    }

    /// 添加或更新任務進度
    pub fn upsert_quest_progress(&mut self, progress: QuestProgress) {
        if let Some(existing) = self.get_quest_progress_mut(&progress.quest_id) {
            *existing = progress;
        } else {
            self.quests.push(progress);
        }
        self.last_save = chrono::Utc::now().timestamp() as u64;
    }

    /// 移除任務進度
    pub fn remove_quest_progress(&mut self, quest_id: &str) -> Option<QuestProgress> {
        let pos = self.quests.iter().position(|q| q.quest_id == quest_id)?;
        let removed = self.quests.remove(pos);
        self.last_save = chrono::Utc::now().timestamp() as u64;
        Some(removed)
    }

    /// 記錄任務完成
    pub fn record_quest_completion(&mut self, quest_id: &str) {
        let count = self
            .completion_stats
            .entry(quest_id.to_string())
            .or_insert(0);
        *count += 1;

        // 記錄每日完成
        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
        self.daily_completions
            .entry(today)
            .or_default()
            .push(quest_id.to_string());

        // 記錄每週完成
        let week = chrono::Local::now().format("%Y-W%W").to_string();
        self.weekly_completions
            .entry(week)
            .or_default()
            .push(quest_id.to_string());

        self.last_save = chrono::Utc::now().timestamp() as u64;
    }

    /// 檢查今日是否已超過每日限制
    pub fn has_exceeded_daily_limit(&self, quest_id: &str, daily_limit: u8) -> bool {
        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
        if let Some(completed_today) = self.daily_completions.get(&today) {
            completed_today.iter().filter(|&id| id == quest_id).count() >= daily_limit as usize
        } else {
            false
        }
    }

    /// 檢查本週是否已超過每週限制
    pub fn has_exceeded_weekly_limit(&self, quest_id: &str, weekly_limit: u8) -> bool {
        let week = chrono::Local::now().format("%Y-W%W").to_string();
        if let Some(completed_this_week) = self.weekly_completions.get(&week) {
            completed_this_week
                .iter()
                .filter(|&id| id == quest_id)
                .count()
                >= weekly_limit as usize
        } else {
            false
        }
    }

    /// 清理過期的每日/每週記錄
    pub fn cleanup_expired_records(&mut self) {
        // 保留最近30天的每日記錄
        let cutoff_date = (chrono::Local::now() - chrono::Duration::days(30)).date_naive();
        self.daily_completions
            .retain(|date_str, _| is_daily_key_recent(date_str, cutoff_date));

        // 保留最近12週的每週記錄
        let cutoff_week = (chrono::Local::now() - chrono::Duration::weeks(12)).date_naive();
        self.weekly_completions
            .retain(|week_str, _| is_weekly_key_recent(week_str, cutoff_week));
    }
}

/// 解析週數字符串 (格式: "YYYY-WNN")
pub(crate) fn parse_week_str(week_str: &str) -> Result<(i32, u32), String> {
    let (year_part, week_part) = week_str
        .split_once('-')
        .ok_or_else(|| format!("Invalid week format: {}", week_str))?;
    let week_digits = week_part
        .strip_prefix('W')
        .ok_or_else(|| format!("Invalid week format: {}", week_str))?;

    let year = year_part
        .parse::<i32>()
        .map_err(|e| format!("Invalid year: {}", e))?;
    let week_num = week_digits
        .parse::<u32>()
        .map_err(|e| format!("Invalid week number: {}", e))?;

    if week_num > 53 {
        return Err(format!("Week number out of range: {}", week_num));
    }

    Ok((year, week_num))
}

/// 判斷每日鍵值（`%Y-%m-%d`）是否未過期（大於等於截止日）
pub(crate) fn is_daily_key_recent(date_str: &str, cutoff: chrono::NaiveDate) -> bool {
    chrono::NaiveDate::parse_from_str(date_str, "%Y-%m-%d")
        .map(|date| date >= cutoff)
        .unwrap_or(false)
}

/// 判斷每週鍵值（`%Y-W%W`）是否未過期（大於等於截止日）
pub(crate) fn is_weekly_key_recent(week_str: &str, cutoff: chrono::NaiveDate) -> bool {
    let Ok((year, week_num)) = parse_week_str(week_str) else {
        return false;
    };

    let week_date = if week_num == 0 {
        chrono::NaiveDate::from_ymd_opt(year, 1, 1)
    } else {
        chrono::NaiveDate::from_isoywd_opt(year, week_num, chrono::Weekday::Mon)
            .or_else(|| chrono::NaiveDate::from_ymd_opt(year, 1, 1))
    };

    week_date.map(|date| date >= cutoff).unwrap_or(false)
}

/// 任務持久化資源（用於 ECS 系統）
#[derive(Resource)]
pub struct QuestPersistenceResource {
    /// 持久化儲存抽象介面
    pub persistence: Arc<dyn crate::persistence::traits::QuestStore>,
}

impl QuestPersistenceResource {
    /// 創建新的資源
    pub fn new(persistence: Arc<dyn crate::persistence::traits::QuestStore>) -> Self {
        Self { persistence }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ecs::systems::quest_system::QuestStatus;

    #[tokio::test]
    async fn test_quest_player_data_operations() {
        let mut player_data = QuestPlayerData::new(456);

        // 測試添加任務進度
        let mut progress1 = QuestProgress::new("quest1".to_string(), 1);
        progress1.status = QuestStatus::InProgress;
        progress1.start_time = 1234567890;

        player_data.upsert_quest_progress(progress1.clone());
        assert_eq!(player_data.quests.len(), 1);
        assert!(player_data.get_quest_progress("quest1").is_some());

        // 測試更新任務進度
        let mut progress2 = progress1.clone();
        progress2.status = QuestStatus::Completable;
        player_data.upsert_quest_progress(progress2);

        let updated = player_data.get_quest_progress("quest1").unwrap();
        assert_eq!(updated.status, QuestStatus::Completable);

        // 測試記錄任務完成
        player_data.record_quest_completion("quest1");
        assert_eq!(player_data.completion_stats.get("quest1"), Some(&1));

        // 測試移除任務進度
        let removed = player_data.remove_quest_progress("quest1");
        assert!(removed.is_some());
        assert!(player_data.quests.is_empty());
    }

    #[test]
    fn test_cleanup_expired_records_preserves_recent_and_handles_malformed() {
        let mut player_data = QuestPlayerData::new(789);

        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
        let old_day = (chrono::Local::now() - chrono::Duration::days(45))
            .format("%Y-%m-%d")
            .to_string();
        let this_week = chrono::Local::now().format("%Y-W%W").to_string();
        let old_week = (chrono::Local::now() - chrono::Duration::weeks(20))
            .format("%Y-W%W")
            .to_string();

        player_data
            .daily_completions
            .insert(today.clone(), vec!["q_today".to_string()]);
        player_data
            .daily_completions
            .insert(old_day.clone(), vec!["q_old_day".to_string()]);
        player_data
            .daily_completions
            .insert("bad-date".to_string(), vec!["q_bad".to_string()]);

        player_data
            .weekly_completions
            .insert(this_week.clone(), vec!["q_week".to_string()]);
        player_data
            .weekly_completions
            .insert(old_week.clone(), vec!["q_old_week".to_string()]);
        player_data
            .weekly_completions
            .insert("2026-W99".to_string(), vec!["q_invalid_week".to_string()]);
        player_data
            .weekly_completions
            .insert("badweek".to_string(), vec!["q_bad_week".to_string()]);

        player_data.cleanup_expired_records();

        assert!(player_data.daily_completions.contains_key(&today));
        assert!(!player_data.daily_completions.contains_key(&old_day));
        assert!(!player_data.daily_completions.contains_key("bad-date"));

        assert!(player_data.weekly_completions.contains_key(&this_week));
        assert!(!player_data.weekly_completions.contains_key(&old_week));
        assert!(!player_data.weekly_completions.contains_key("2026-W99"));
        assert!(!player_data.weekly_completions.contains_key("badweek"));
    }
}
