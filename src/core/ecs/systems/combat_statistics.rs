//! 戰鬥統計系統
//!
//! 追蹤戰鬥數據，包括傷害輸出、治療量、擊殺數、死亡數等統計信息。

use bevy_ecs::message::MessageReader;
use bevy_ecs::prelude::*;
use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::core::ecs::components::Player;
use crate::core::ecs::events::{DamageEvent, EntityDiedEvent, HealEvent};

/// 戰鬥統計組件
#[derive(Component, Debug, Clone)]
pub struct CombatStatistics {
    /// 總傷害輸出
    pub total_damage_dealt: u64,
    /// 總傷害承受
    pub total_damage_taken: u64,
    /// 總治療量
    pub total_healing: u64,
    /// 擊殺數
    pub kills: u32,
    /// 死亡數
    pub deaths: u32,
    /// 助攻數
    pub assists: u32,
    /// 最大單次傷害
    pub max_single_damage: u16,
    /// 最大連擊數
    pub max_combo: u16,
    /// 當前連擊數
    pub current_combo: u16,
    /// 最後攻擊時間
    pub last_attack_time: Option<Instant>,
    /// 傷害類型統計
    pub damage_by_type: HashMap<String, u64>,
    /// 目標統計
    pub target_stats: HashMap<Entity, TargetStatistics>,
    /// 戰鬥開始時間
    pub combat_start_time: Option<Instant>,
    /// 總戰鬥時間
    pub total_combat_time: Duration,
    /// 效率統計
    pub efficiency: EfficiencyStats,
}

/// 目標統計
#[derive(Debug, Clone)]
pub struct TargetStatistics {
    /// 對該目標造成的總傷害
    pub damage_dealt: u64,
    /// 從該目標承受的傷害
    pub damage_taken: u64,
    /// 攻擊次數
    pub attack_count: u32,
    /// 命中次數
    pub hit_count: u32,
    /// 最後攻擊時間
    pub last_attack_time: Instant,
    /// 是否擊殺
    pub killed: bool,
}

/// 效率統計
#[derive(Debug, Clone)]
pub struct EfficiencyStats {
    /// 命中率
    pub accuracy: f32,
    /// 暴擊率
    pub critical_rate: f32,
    /// 傷害效率（傷害/時間）
    pub damage_per_second: f32,
    /// 生存時間
    pub survival_time: Duration,
    /// K/D 比率
    pub kill_death_ratio: f32,
}

impl Default for CombatStatistics {
    fn default() -> Self {
        Self {
            total_damage_dealt: 0,
            total_damage_taken: 0,
            total_healing: 0,
            kills: 0,
            deaths: 0,
            assists: 0,
            max_single_damage: 0,
            max_combo: 0,
            current_combo: 0,
            last_attack_time: None,
            damage_by_type: HashMap::new(),
            target_stats: HashMap::new(),
            combat_start_time: None,
            total_combat_time: Duration::default(),
            efficiency: EfficiencyStats {
                accuracy: 0.0,
                critical_rate: 0.0,
                damage_per_second: 0.0,
                survival_time: Duration::default(),
                kill_death_ratio: 0.0,
            },
        }
    }
}

impl CombatStatistics {
    /// 記錄傷害輸出
    pub fn record_damage_dealt(&mut self, damage: u16, damage_type: &str, target: Entity) {
        self.total_damage_dealt += damage as u64;

        // 更新最大單次傷害
        if damage > self.max_single_damage {
            self.max_single_damage = damage;
        }

        // 更新傷害類型統計
        *self
            .damage_by_type
            .entry(damage_type.to_string())
            .or_insert(0) += damage as u64;

        // 更新目標統計
        let target_stat = self
            .target_stats
            .entry(target)
            .or_insert_with(|| TargetStatistics {
                damage_dealt: 0,
                damage_taken: 0,
                attack_count: 0,
                hit_count: 0,
                last_attack_time: Instant::now(),
                killed: false,
            });

        target_stat.damage_dealt += damage as u64;
        target_stat.attack_count += 1;
        target_stat.hit_count += 1;
        target_stat.last_attack_time = Instant::now();

        // 更新連擊
        self.update_combo();

        // 更新最後攻擊時間
        self.last_attack_time = Some(Instant::now());

        // 如果不在戰鬥中，開始戰鬥計時
        if self.combat_start_time.is_none() {
            self.combat_start_time = Some(Instant::now());
        }
    }

    /// 記錄傷害承受
    pub fn record_damage_taken(&mut self, damage: u16, source: Entity) {
        self.total_damage_taken += damage as u64;

        // 更新目標統計
        let target_stat = self
            .target_stats
            .entry(source)
            .or_insert_with(|| TargetStatistics {
                damage_dealt: 0,
                damage_taken: 0,
                attack_count: 0,
                hit_count: 0,
                last_attack_time: Instant::now(),
                killed: false,
            });

        target_stat.damage_taken += damage as u64;
    }

    /// 記錄治療
    pub fn record_healing(&mut self, amount: u16) {
        self.total_healing += amount as u64;
    }

    /// 記錄擊殺
    pub fn record_kill(&mut self, target: Entity) {
        self.kills += 1;

        // 更新目標統計
        if let Some(target_stat) = self.target_stats.get_mut(&target) {
            target_stat.killed = true;
        }

        // 更新效率統計
        self.update_efficiency();
    }

    /// 記錄死亡
    pub fn record_death(&mut self) {
        self.deaths += 1;

        // 結束戰鬥計時
        if let Some(start_time) = self.combat_start_time {
            self.total_combat_time += start_time.elapsed();
            self.combat_start_time = None;
        }

        // 重置連擊
        self.current_combo = 0;

        // 更新效率統計
        self.update_efficiency();
    }

    /// 記錄助攻
    pub fn record_assist(&mut self) {
        self.assists += 1;
    }

    /// 記錄未命中
    pub fn record_miss(&mut self, target: Entity) {
        // 更新目標統計
        let target_stat = self
            .target_stats
            .entry(target)
            .or_insert_with(|| TargetStatistics {
                damage_dealt: 0,
                damage_taken: 0,
                attack_count: 0,
                hit_count: 0,
                last_attack_time: Instant::now(),
                killed: false,
            });

        target_stat.attack_count += 1;

        // 重置連擊
        self.current_combo = 0;
    }

    /// 更新連擊
    fn update_combo(&mut self) {
        self.current_combo += 1;
        if self.current_combo > self.max_combo {
            self.max_combo = self.current_combo;
        }
    }

    /// 更新效率統計
    fn update_efficiency(&mut self) {
        // 計算命中率
        let total_attacks: u32 = self.target_stats.values().map(|s| s.attack_count).sum();
        let total_hits: u32 = self.target_stats.values().map(|s| s.hit_count).sum();

        self.efficiency.accuracy = if total_attacks > 0 {
            total_hits as f32 / total_attacks as f32
        } else {
            0.0
        };

        // 計算K/D比率
        self.efficiency.kill_death_ratio = if self.deaths > 0 {
            self.kills as f32 / self.deaths as f32
        } else if self.kills > 0 {
            self.kills as f32
        } else {
            0.0
        };

        // 計算DPS
        let combat_time = if let Some(start_time) = self.combat_start_time {
            self.total_combat_time + start_time.elapsed()
        } else {
            self.total_combat_time
        };

        let combat_seconds = combat_time.as_secs_f32();
        self.efficiency.damage_per_second = if combat_seconds > 0.0 {
            self.total_damage_dealt as f32 / combat_seconds
        } else {
            0.0
        };

        // 更新生存時間
        self.efficiency.survival_time = combat_time;
    }

    /// 獲取統計摘要
    pub fn get_summary(&self) -> CombatSummary {
        CombatSummary {
            total_damage_dealt: self.total_damage_dealt,
            total_damage_taken: self.total_damage_taken,
            total_healing: self.total_healing,
            kills: self.kills,
            deaths: self.deaths,
            assists: self.assists,
            max_single_damage: self.max_single_damage,
            max_combo: self.max_combo,
            accuracy: self.efficiency.accuracy,
            damage_per_second: self.efficiency.damage_per_second,
            kill_death_ratio: self.efficiency.kill_death_ratio,
        }
    }

    /// 重置統計（保留某些數據）
    pub fn reset(&mut self, full_reset: bool) {
        if full_reset {
            *self = Self::default();
        } else {
            // 部分重置，保留總計數據
            self.current_combo = 0;
            self.last_attack_time = None;
            self.combat_start_time = None;
            self.target_stats.clear();
        }
    }
}

/// 戰鬥摘要
#[derive(Debug, Clone)]
pub struct CombatSummary {
    /// 總傷害輸出
    pub total_damage_dealt: u64,
    /// 總傷害承受
    pub total_damage_taken: u64,
    /// 總治療量
    pub total_healing: u64,
    /// 擊殺數
    pub kills: u32,
    /// 死亡數
    pub deaths: u32,
    /// 助攻數
    pub assists: u32,
    /// 最大單次傷害
    pub max_single_damage: u16,
    /// 最大連擊數
    pub max_combo: u16,
    /// 命中率
    pub accuracy: f32,
    /// 每秒傷害
    pub damage_per_second: f32,
    /// K/D 比率
    pub kill_death_ratio: f32,
}

/// 傷害統計系統
pub fn damage_statistics_system(
    mut damage_events: MessageReader<DamageEvent>,
    mut statistics: Query<&mut CombatStatistics>,
) {
    for event in damage_events.read() {
        // 記錄傷害輸出
        if let Ok(mut stats) = statistics.get_mut(event.source) {
            let damage_type = format!("{:?}", event.damage_type);
            stats.record_damage_dealt(event.damage, &damage_type, event.target);
        }

        // 記錄傷害承受
        if let Ok(mut stats) = statistics.get_mut(event.target) {
            stats.record_damage_taken(event.damage, event.source);
        }
    }
}

/// 死亡統計系統
pub fn death_statistics_system(
    mut death_events: MessageReader<EntityDiedEvent>,
    mut statistics: Query<&mut CombatStatistics>,
) {
    for event in death_events.read() {
        // 記錄死亡
        if let Ok(mut stats) = statistics.get_mut(event.entity) {
            stats.record_death();
        }

        // 記錄擊殺
        if let Some(killer) = event.killer {
            if let Ok(mut stats) = statistics.get_mut(killer) {
                stats.record_kill(event.entity);
            }
        }
    }
}

/// 治療統計系統
pub fn healing_statistics_system(
    mut heal_events: MessageReader<HealEvent>,
    mut statistics: Query<&mut CombatStatistics>,
) {
    for event in heal_events.read() {
        if event.amount == 0 {
            continue;
        }
        if let Ok(mut stats) = statistics.get_mut(event.healer) {
            stats.record_healing(event.amount);
        }
    }
}

/// 統計更新系統
pub fn statistics_update_system(mut statistics: Query<&mut CombatStatistics>) {
    for mut stats in statistics.iter_mut() {
        // 更新效率統計
        stats.update_efficiency();

        // 檢查連擊超時（例如：5秒內沒有攻擊則重置連擊）
        if let Some(last_attack) = stats.last_attack_time {
            if last_attack.elapsed().as_secs() > 5 {
                stats.current_combo = 0;
            }
        }

        // 檢查戰鬥超時（例如：10秒內沒有戰鬥活動則結束戰鬥）
        if let Some(start_time) = stats.combat_start_time {
            if start_time.elapsed().as_secs() > 10 {
                stats.total_combat_time += start_time.elapsed();
                stats.combat_start_time = None;
            }
        }
    }
}

/// 統計報告系統
///
/// 報告輸出屬於營運層職責；ECS 內僅保留查詢介面，由外部排程決定輸出時機。
pub fn statistics_report_system(_statistics: Query<(&CombatStatistics, Entity)>) {}

/// 統計持久化系統
///
/// 分層邊界：ECS 不直接持有 SQLite／快照控制柄，戰鬥統計的落盤由
/// `EntityStore` 快照或營運排程統一處理，避免在遊戲 Tick 中阻塞磁碟 I/O。
pub fn statistics_persistence_system(_statistics: Query<(&CombatStatistics, Entity)>) {}

/// 統計工具函數
pub mod utils {
    use super::*;

    /// 計算戰鬥評分
    pub fn calculate_combat_score(statistics: &CombatStatistics) -> f32 {
        let damage_score = statistics.total_damage_dealt as f32 / 100.0;
        let kill_score = statistics.kills as f32 * 100.0;
        let survival_score = statistics.efficiency.survival_time.as_secs_f32() / 10.0;
        let accuracy_score = statistics.efficiency.accuracy * 50.0;
        let combo_score = statistics.max_combo as f32 * 10.0;

        damage_score + kill_score + survival_score + accuracy_score + combo_score
    }

    /// 比較兩個統計數據
    pub fn compare_statistics(a: &CombatStatistics, b: &CombatStatistics) -> ComparisonResult {
        ComparisonResult {
            damage_difference: a.total_damage_dealt as i64 - b.total_damage_dealt as i64,
            kill_difference: a.kills as i32 - b.kills as i32,
            death_difference: a.deaths as i32 - b.deaths as i32,
            accuracy_difference: a.efficiency.accuracy - b.efficiency.accuracy,
            dps_difference: a.efficiency.damage_per_second - b.efficiency.damage_per_second,
            kd_ratio_difference: a.efficiency.kill_death_ratio - b.efficiency.kill_death_ratio,
        }
    }

    /// 生成統計報告文本
    pub fn generate_report_text(statistics: &CombatStatistics, entity_name: &str) -> String {
        let summary = statistics.get_summary();

        format!(
            "=== 戰鬥統計報告: {} ===\n\
             傷害輸出: {}\n\
             傷害承受: {}\n\
             治療量: {}\n\
             擊殺/死亡/助攻: {}/{}/{}\n\
             最大單次傷害: {}\n\
             最大連擊: {}\n\
             命中率: {:.1}%\n\
             每秒傷害: {:.1}\n\
             K/D 比率: {:.2}\n\
             戰鬥時間: {:.1}秒",
            entity_name,
            summary.total_damage_dealt,
            summary.total_damage_taken,
            summary.total_healing,
            summary.kills,
            summary.deaths,
            summary.assists,
            summary.max_single_damage,
            summary.max_combo,
            summary.accuracy * 100.0,
            summary.damage_per_second,
            summary.kill_death_ratio,
            statistics.efficiency.survival_time.as_secs_f32()
        )
    }
}

/// 比較結果
#[derive(Debug, Clone)]
pub struct ComparisonResult {
    /// 傷害差異
    pub damage_difference: i64,
    /// 擊殺差異
    pub kill_difference: i32,
    /// 死亡差異
    pub death_difference: i32,
    /// 命中率差異
    pub accuracy_difference: f32,
    /// DPS差異
    pub dps_difference: f32,
    /// K/D比率差異
    pub kd_ratio_difference: f32,
}

/// 全局統計管理器
#[derive(Resource, Default)]
pub struct GlobalStatisticsManager {
    /// 玩家統計映射
    pub player_stats: HashMap<Entity, CombatStatistics>,
    /// 玩家顯示名稱（由 `Player.character_name` 同步；缺項時回退為實體除錯名稱）
    pub player_names: HashMap<Entity, String>,
    /// 全局統計
    pub global_stats: GlobalStats,
    /// 排行榜
    pub leaderboards: Leaderboards,
}

/// 全局統計
#[derive(Debug, Clone, Default)]
pub struct GlobalStats {
    /// 總傷害輸出
    pub total_damage_dealt: u64,
    /// 總擊殺數
    pub total_kills: u32,
    /// 總死亡數
    pub total_deaths: u32,
    /// 活躍玩家數
    pub active_players: u32,
    /// 當前在線玩家數
    pub online_players: u32,
}

/// 排行榜
#[derive(Debug, Clone, Default)]
pub struct Leaderboards {
    /// 傷害輸出排行榜
    pub damage_leaderboard: Vec<LeaderboardEntry>,
    /// 擊殺排行榜
    pub kill_leaderboard: Vec<LeaderboardEntry>,
    /// K/D比率排行榜
    pub kd_ratio_leaderboard: Vec<LeaderboardEntry>,
    /// 連擊排行榜
    pub combo_leaderboard: Vec<LeaderboardEntry>,
}

/// 排行榜條目
#[derive(Debug, Clone)]
pub struct LeaderboardEntry {
    /// 玩家實體
    pub entity: Entity,
    /// 玩家名稱
    pub player_name: String,
    /// 分數
    pub score: f32,
    /// 排名
    pub rank: u32,
}

/// 全局統計更新系統
pub fn global_statistics_system(
    mut manager: ResMut<GlobalStatisticsManager>,
    statistics: Query<(Entity, &CombatStatistics, Option<&Player>)>,
) {
    // 更新玩家統計與顯示名稱
    for (entity, stats, player) in statistics.iter() {
        manager.player_stats.insert(entity, stats.clone());
        if let Some(player) = player {
            manager
                .player_names
                .insert(entity, player.character_name.clone());
        }
    }

    // 更新全局統計
    manager.global_stats.total_damage_dealt = manager
        .player_stats
        .values()
        .map(|s| s.total_damage_dealt)
        .sum();
    manager.global_stats.total_kills = manager.player_stats.values().map(|s| s.kills).sum();
    manager.global_stats.total_deaths = manager.player_stats.values().map(|s| s.deaths).sum();
    manager.global_stats.active_players = manager.player_stats.len() as u32;

    // 更新排行榜
    manager.update_leaderboards();
}

impl GlobalStatisticsManager {
    /// 玩家顯示名稱；缺少 `Player` 元件時使用穩定的實體除錯名稱
    fn display_name(&self, entity: Entity) -> String {
        self.player_names
            .get(&entity)
            .cloned()
            .unwrap_or_else(|| format!("Player_{:?}", entity))
    }

    /// 依分數建立排行榜，分數相同時以實體 bits 排序確保穩定
    fn build_leaderboard<F>(&self, score: F) -> Vec<LeaderboardEntry>
    where
        F: Fn(&CombatStatistics) -> f32,
    {
        let mut entries: Vec<_> = self
            .player_stats
            .iter()
            .map(|(entity, stats)| LeaderboardEntry {
                entity: *entity,
                player_name: self.display_name(*entity),
                score: score(stats),
                rank: 0,
            })
            .filter(|entry| entry.score.is_finite())
            .collect();

        entries.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.entity.to_bits().cmp(&b.entity.to_bits()))
        });
        for (index, entry) in entries.iter_mut().enumerate() {
            entry.rank = index as u32 + 1;
        }
        entries
    }

    /// 更新排行榜
    pub fn update_leaderboards(&mut self) {
        self.leaderboards.damage_leaderboard =
            self.build_leaderboard(|stats| stats.total_damage_dealt as f32);
        self.leaderboards.kill_leaderboard = self.build_leaderboard(|stats| stats.kills as f32);
        self.leaderboards.kd_ratio_leaderboard =
            self.build_leaderboard(|stats| stats.efficiency.kill_death_ratio);
        self.leaderboards.combo_leaderboard =
            self.build_leaderboard(|stats| stats.max_combo as f32);
    }

    /// 獲取玩家排名
    pub fn get_player_rank(&self, entity: Entity, leaderboard_type: &str) -> Option<u32> {
        let leaderboard = match leaderboard_type {
            "damage" => &self.leaderboards.damage_leaderboard,
            "kills" => &self.leaderboards.kill_leaderboard,
            "kd_ratio" => &self.leaderboards.kd_ratio_leaderboard,
            "combo" => &self.leaderboards.combo_leaderboard,
            _ => return None,
        };

        leaderboard
            .iter()
            .find(|entry| entry.entity == entity)
            .map(|entry| entry.rank)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn statistics_with(
        damage: u64,
        kills: u32,
        deaths: u32,
        kd_ratio: f32,
        max_combo: u16,
    ) -> CombatStatistics {
        let mut stats = CombatStatistics::default();
        stats.total_damage_dealt = damage;
        stats.kills = kills;
        stats.deaths = deaths;
        stats.efficiency.kill_death_ratio = kd_ratio;
        stats.max_combo = max_combo;
        stats
    }

    #[test]
    fn test_healing_statistics_system_records_healer_output() {
        let mut world = World::new();
        world.init_resource::<Messages<HealEvent>>();
        let healer = world.spawn(CombatStatistics::default()).id();

        {
            let mut events = world.resource_mut::<Messages<HealEvent>>();
            events.write(HealEvent {
                healer,
                target: healer,
                amount: 25,
                timestamp: Instant::now(),
            });
        }

        let mut schedule = Schedule::default();
        schedule.add_systems(healing_statistics_system);
        schedule.run(&mut world);

        let statistics = world
            .entity(healer)
            .get::<CombatStatistics>()
            .expect("CombatStatistics 應存在");
        assert_eq!(statistics.total_healing, 25);
        assert_eq!(statistics.total_damage_dealt, 0);
    }

    #[test]
    fn test_combat_statistics_records_damage_and_target_breakdown() {
        let mut stats = CombatStatistics::default();
        let target = Entity::from_bits(7);

        stats.record_damage_dealt(120, "physical", target);
        stats.record_damage_dealt(80, "fire", target);

        assert_eq!(stats.total_damage_dealt, 200);
        assert_eq!(stats.max_single_damage, 120);
        assert_eq!(stats.damage_by_type.get("physical"), Some(&120));
        assert_eq!(stats.damage_by_type.get("fire"), Some(&80));

        let target_stats = stats.target_stats.get(&target);
        assert!(target_stats.is_some());
        if let Some(target_stats) = target_stats {
            assert_eq!(target_stats.damage_dealt, 200);
            assert_eq!(target_stats.hit_count, 2);
        }
    }

    #[test]
    fn test_global_leaderboards_fill_all_categories_with_names() {
        let first = Entity::from_bits(1);
        let second = Entity::from_bits(2);
        let mut manager = GlobalStatisticsManager::default();
        manager.player_names.insert(first, "Alice".to_string());
        manager.player_names.insert(second, "Bob".to_string());
        manager
            .player_stats
            .insert(first, statistics_with(100, 2, 1, 2.0, 5));
        manager
            .player_stats
            .insert(second, statistics_with(200, 1, 2, 0.5, 3));

        manager.update_leaderboards();

        assert_eq!(manager.leaderboards.damage_leaderboard[0].entity, second);
        assert_eq!(
            manager.leaderboards.damage_leaderboard[0].player_name,
            "Bob"
        );
        assert_eq!(manager.leaderboards.damage_leaderboard[0].rank, 1);
        assert_eq!(manager.leaderboards.kill_leaderboard[0].entity, first);
        assert_eq!(manager.leaderboards.kd_ratio_leaderboard[0].entity, first);
        assert_eq!(manager.leaderboards.combo_leaderboard[0].entity, first);
        assert_eq!(manager.get_player_rank(second, "damage"), Some(1));
        assert_eq!(manager.get_player_rank(first, "damage"), Some(2));
        assert_eq!(manager.get_player_rank(first, "unknown"), None);
    }

    #[test]
    fn test_leaderboard_tie_break_is_stable_by_entity_bits() {
        let low = Entity::from_bits(10);
        let high = Entity::from_bits(20);
        let mut manager = GlobalStatisticsManager::default();
        manager
            .player_stats
            .insert(high, statistics_with(50, 0, 0, 0.0, 0));
        manager
            .player_stats
            .insert(low, statistics_with(50, 0, 0, 0.0, 0));

        manager.update_leaderboards();

        assert_eq!(manager.leaderboards.damage_leaderboard[0].entity, low);
        assert_eq!(manager.leaderboards.damage_leaderboard[1].entity, high);
    }

    #[test]
    fn test_non_finite_leaderboard_scores_are_skipped() {
        let entity = Entity::from_bits(3);
        let mut manager = GlobalStatisticsManager::default();
        manager
            .player_stats
            .insert(entity, statistics_with(10, 1, 0, f32::NAN, 1));

        manager.update_leaderboards();

        assert!(manager.leaderboards.kd_ratio_leaderboard.is_empty());
        assert_eq!(manager.leaderboards.damage_leaderboard.len(), 1);
    }
}
