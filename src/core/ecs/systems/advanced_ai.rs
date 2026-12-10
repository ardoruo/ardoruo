//! 進階 AI 系統
//!
//! 提供更複雜的戰鬥 AI，包括隊伍協同、技能使用、位置策略和目標優先級。

use bevy_ecs::prelude::*;
use std::collections::HashMap;

use super::{
    ai::{AIController, AIType},
    combat::{AttackTarget, CombatStats},
    guards::GuardedRegions,
    region_notice::{
        RegionRegistryResource, is_pair_in_protected_zone, is_position_in_protected_zone,
    },
    sensing::{AlertState, ThreatLevel},
};
use crate::core::ecs::components::{Mobile, Transform};

/// 進階 AI 控制器組件
#[derive(Component, Debug, Clone)]
pub struct AdvancedAIController {
    /// 基礎 AI 控制器
    pub base_controller: AIController,
    /// AI 模式
    pub mode: AIMode,
    /// 隊伍 ID（0 表示無隊伍）
    pub team_id: u32,
    /// 技能冷卻映射
    pub skill_cooldowns: HashMap<u16, f32>,
    /// 此控制器已知的技能（由技能系統或生成流程注入；空集合代表無技能資料）
    pub known_skills: Vec<SkillInfo>,
    /// 位置偏好
    pub position_preference: PositionPreference,
    /// 目標優先級列表
    pub target_priorities: Vec<TargetPriority>,
    /// 上次策略評估時間
    pub last_strategy_eval: f32,
    /// 當前策略
    pub current_strategy: Strategy,
}

/// AI 模式
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AIMode {
    /// 基礎 Utility AI
    Basic,
    /// 隊伍協同模式
    TeamTactical,
    /// 技能專家模式
    SkillExpert,
    /// 防禦專家模式
    DefenseExpert,
    /// 游擊戰模式
    Guerrilla,
}

/// 位置偏好
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PositionPreference {
    /// 前線（近戰）
    Frontline,
    /// 後排（遠程/法師）
    Backline,
    /// 側翼（刺客）
    Flank,
    /// 支援（治療/輔助）
    Support,
    /// 無偏好
    Any,
}

/// 目標優先級
#[derive(Debug, Clone)]
pub struct TargetPriority {
    /// 目標類型
    pub target_type: TargetType,
    /// 優先級權重（0.0-1.0）
    pub weight: f32,
    /// 條件函數
    pub condition: TargetCondition,
}

/// 目標類型
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetType {
    /// 最近目標
    Closest,
    /// 最弱目標（血量最低）
    Weakest,
    /// 最強目標（威脅最高）
    Strongest,
    /// 治療者
    Healer,
    /// 法師
    Mage,
    /// 遠程單位
    Ranged,
    /// 特定隊伍成員
    TeamMember(u32),
}

/// 目標條件
#[derive(Debug, Clone)]
pub enum TargetCondition {
    /// 總是有效
    Always,
    /// 血量低於百分比
    HealthBelow(f32),
    /// 血量高於百分比
    HealthAbove(f32),
    /// 距離小於
    DistanceLessThan(f32),
    /// 距離大於
    DistanceGreaterThan(f32),
    /// 有特定技能冷卻
    SkillAvailable(u16),
    /// 隊伍成員需要幫助
    TeamNeedsHelp,
}

/// 戰鬥策略
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Strategy {
    /// 進攻策略
    Offensive,
    /// 防禦策略
    Defensive,
    /// 游擊策略
    Guerrilla,
    /// 支援策略
    Support,
    /// 撤退策略
    Retreat,
    /// 待命策略
    HoldPosition,
}

impl Default for AdvancedAIController {
    fn default() -> Self {
        Self {
            base_controller: AIController::default(),
            mode: AIMode::Basic,
            team_id: 0,
            skill_cooldowns: HashMap::new(),
            known_skills: Vec::new(),
            position_preference: PositionPreference::Any,
            target_priorities: vec![
                TargetPriority {
                    target_type: TargetType::Closest,
                    weight: 0.7,
                    condition: TargetCondition::Always,
                },
                TargetPriority {
                    target_type: TargetType::Weakest,
                    weight: 0.5,
                    condition: TargetCondition::HealthBelow(0.3),
                },
            ],
            last_strategy_eval: 0.0,
            current_strategy: Strategy::Offensive,
        }
    }
}

/// 進階 AI 上下文
#[derive(Debug, Clone)]
pub struct AdvancedAIContext {
    /// 基礎 AI 上下文
    pub base_context: super::ai::AIContext,
    /// 隊伍成員信息
    pub team_members: Vec<TeamMemberInfo>,
    /// 敵人信息
    pub enemy_info: Vec<EnemyInfo>,
    /// 環境信息
    pub environment: EnvironmentInfo,
    /// 技能可用性
    pub skills_available: Vec<SkillInfo>,
}

/// 隊伍成員信息
#[derive(Debug, Clone)]
pub struct TeamMemberInfo {
    /// 成員實體
    pub entity: Entity,
    /// 位置
    pub position: (f32, f32),
    /// 血量百分比
    pub health_percent: f32,
    /// 角色類型
    pub role: AIType,
    /// 是否需要幫助
    pub needs_help: bool,
    /// 距離
    pub distance: f32,
}

/// 敵人信息
#[derive(Debug, Clone)]
pub struct EnemyInfo {
    /// 敵人實體
    pub entity: Entity,
    /// 位置
    pub position: (f32, f32),
    /// 血量百分比
    pub health_percent: f32,
    /// 威脅等級
    pub threat_level: ThreatLevel,
    /// 角色類型
    pub role: AIType,
    /// 距離
    pub distance: f32,
    /// 是否在攻擊範圍內
    pub in_range: bool,
}

/// 環境信息
#[derive(Debug, Clone)]
pub struct EnvironmentInfo {
    /// 是否有掩體
    pub has_cover: bool,
    /// 是否在有利位置
    pub in_advantage_position: bool,
    /// 是否被包圍
    pub is_surrounded: bool,
    /// 撤退路線可用性
    pub retreat_path_available: bool,
    /// 隊伍陣型完整性
    pub team_formation_integrity: f32,
}

/// 技能信息
#[derive(Debug, Clone)]
pub struct SkillInfo {
    /// 技能 ID
    pub skill_id: u16,
    /// 技能名稱
    pub name: String,
    /// 是否可用
    pub available: bool,
    /// 冷卻剩餘時間
    pub cooldown_remaining: f32,
    /// 技能類型
    pub skill_type: SkillType,
    /// 效果範圍
    pub range: f32,
    /// 魔力消耗
    pub mana_cost: u16,
}

/// 技能類型
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillType {
    /// 攻擊技能
    Attack,
    /// 防禦技能
    Defense,
    /// 治療技能
    Heal,
    /// 輔助技能
    Support,
    /// 控制技能
    Control,
    /// 移動技能
    Movement,
}

/// 進階 AI 系統
pub fn advanced_ai_system(
    mut commands: Commands,
    time: Res<bevy_time::Time>,
    registry: Option<Res<RegionRegistryResource>>,
    guarded_regions: Option<Res<GuardedRegions>>,
    mut controllers: Query<(
        Entity,
        &mut AdvancedAIController,
        &Transform,
        &mut Mobile,
        &CombatStats,
    )>,
    all_entities: Query<(
        Entity,
        &Transform,
        Option<&CombatStats>,
        Option<&AIController>,
    )>,
) {
    // 以 Bevy Time 為唯一時間來源，避免固定 60 FPS 假設造成策略節流失真
    let delta_time = time.delta_secs().clamp(0.0, 0.25);
    let current_time = time.elapsed_secs();
    let registry_ref = registry.as_deref();
    let guarded_ref = guarded_regions.as_deref();

    for (entity, mut controller, transform, mut mobile, stats) in controllers.iter_mut() {
        if is_position_in_protected_zone(
            registry_ref,
            guarded_ref,
            transform.map_id,
            transform.position.x,
            transform.position.y,
        ) {
            mobile.stop_moving();
            commands.entity(entity).remove::<AttackTarget>();
            continue;
        }

        // 更新冷卻時間
        controller.update_cooldowns(delta_time);

        // 檢查是否需要重新評估策略
        if controller.should_evaluate_strategy() {
            // 收集上下文信息
            let context = controller.collect_context(entity, transform, stats, &all_entities);

            // 評估並選擇策略
            controller.evaluate_strategy(&context);

            // 選擇目標
            if let Some(target) = controller.select_target(&context) {
                let target_in_protected =
                    all_entities.get(target).is_ok_and(|(_, target_tf, _, _)| {
                        is_pair_in_protected_zone(
                            registry_ref,
                            guarded_ref,
                            transform.map_id,
                            transform.position.x,
                            transform.position.y,
                            target_tf.map_id,
                            target_tf.position.x,
                            target_tf.position.y,
                        )
                    });
                if target_in_protected {
                    mobile.stop_moving();
                    commands.entity(entity).remove::<AttackTarget>();
                } else {
                    // 執行策略
                    controller.execute_strategy(
                        &context,
                        target,
                        &mut mobile,
                        stats,
                        (transform.position.x, transform.position.y),
                        &mut commands,
                        entity,
                    );
                }
            }

            controller.last_strategy_eval = 0.0;
            controller.base_controller.last_decision_time = current_time;
        } else {
            controller.last_strategy_eval += delta_time;
        }
    }
}

impl AdvancedAIController {
    /// 更新技能冷卻
    pub fn update_cooldowns(&mut self, delta_time: f32) {
        for cooldown in self.skill_cooldowns.values_mut() {
            *cooldown = (*cooldown - delta_time).max(0.0);
        }

        // 清理已結束的冷卻
        self.skill_cooldowns.retain(|_, cooldown| *cooldown > 0.0);
    }

    /// 檢查是否需要重新評估策略
    pub fn should_evaluate_strategy(&self) -> bool {
        // 基礎冷卻時間
        if self.last_strategy_eval < 0.5 {
            return false;
        }

        // 根據模式調整評估頻率
        match self.mode {
            AIMode::Basic => self.last_strategy_eval >= 1.0,
            AIMode::TeamTactical => self.last_strategy_eval >= 0.8,
            AIMode::SkillExpert => self.last_strategy_eval >= 0.6,
            AIMode::DefenseExpert => self.last_strategy_eval >= 0.7,
            AIMode::Guerrilla => self.last_strategy_eval >= 0.5,
        }
    }

    /// 收集上下文信息
    pub fn collect_context(
        &self,
        entity: Entity,
        transform: &Transform,
        stats: &CombatStats,
        all_entities: &Query<(
            Entity,
            &Transform,
            Option<&CombatStats>,
            Option<&AIController>,
        )>,
    ) -> AdvancedAIContext {
        let team_members = Vec::new();
        let mut enemy_info = Vec::new();

        for (other_entity, other_transform, other_stats, other_ai) in all_entities.iter() {
            if other_entity == entity {
                continue;
            }

            let distance = Self::calculate_distance(
                (transform.position.x, transform.position.y),
                (other_transform.position.x, other_transform.position.y),
            );

            if let Some(other_ai) = other_ai {
                // 隊伍成員判定需要 AdvancedAIController::team_id；此查詢僅持有唯讀
                // AIController，若同時可變借用 AdvancedAIController 會觸發 Bevy 查詢衝突，
                // 因此隊友集合由外部隊伍系統注入 AdvancedAIContext。
                if let Some(stats) = other_stats {
                    enemy_info.push(EnemyInfo {
                        entity: other_entity,
                        position: (other_transform.position.x, other_transform.position.y),
                        health_percent: stats.health_percent(),
                        threat_level: Self::calculate_enemy_threat(
                            distance,
                            stats.health_percent(),
                            other_ai.ai_type,
                        ),
                        role: other_ai.ai_type,
                        distance,
                        in_range: distance < 5.0,
                    });
                }
            }
        }

        let is_surrounded =
            self.check_surrounded((transform.position.x, transform.position.y), &enemy_info);

        // 創建基礎上下文
        let base_context = super::ai::AIContext {
            health_percent: stats.health_percent(),
            stamina_percent: 1.0,
            mana_percent: 1.0,
            target_distance: enemy_info
                .iter()
                .map(|e| e.distance)
                .filter(|distance| distance.is_finite())
                .min_by(f32::total_cmp),
            target_health_percent: enemy_info
                .iter()
                .filter(|e| matches!(e.threat_level, ThreatLevel::High | ThreatLevel::Critical))
                .max_by(|a, b| {
                    Self::threat_rank(a.threat_level).total_cmp(&Self::threat_rank(b.threat_level))
                })
                .map(|e| e.health_percent),
            threat_level: self.calculate_overall_threat(&enemy_info),
            enemy_count: enemy_info.len(),
            distance_to_home: 0.0,
            alert_state: AlertState::Idle,
        };

        let team_formation_integrity = Self::calculate_team_integrity(&team_members);

        AdvancedAIContext {
            base_context,
            team_members,
            enemy_info: enemy_info.clone(),
            environment: EnvironmentInfo {
                // 目前 AI 層沒有 TileData／視線查詢來源，遮擋資訊由移動與地形系統補足
                has_cover: false,
                in_advantage_position: self.check_advantage_position(transform, &enemy_info),
                is_surrounded,
                retreat_path_available: !is_surrounded,
                team_formation_integrity,
            },
            skills_available: self.get_available_skills(),
        }
    }

    /// 計算距離
    fn calculate_distance(pos1: (f32, f32), pos2: (f32, f32)) -> f32 {
        let dx = pos1.0 - pos2.0;
        let dy = pos1.1 - pos2.1;
        (dx * dx + dy * dy).sqrt()
    }

    /// 威脅等級的數值權重，供比較與平均使用
    fn threat_rank(level: ThreatLevel) -> f32 {
        match level {
            ThreatLevel::Critical => 1.0,
            ThreatLevel::High => 0.8,
            ThreatLevel::Medium => 0.5,
            ThreatLevel::Low => 0.2,
            ThreatLevel::None => 0.0,
        }
    }

    /// 依距離、血量與 AI 類型計算單一敵人的威脅等級
    fn calculate_enemy_threat(distance: f32, health_percent: f32, role: AIType) -> ThreatLevel {
        let distance_factor = if distance.is_finite() {
            (1.0 - (distance / 20.0)).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let health_factor = if health_percent.is_finite() {
            (1.0 - health_percent).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let role_factor = match role {
            AIType::Aggressive => 1.0,
            AIType::Guard => 0.9,
            AIType::Neutral => 0.5,
            AIType::Wanderer => 0.35,
            AIType::Merchant => 0.2,
            AIType::Passive => 0.1,
        };

        let score = distance_factor * 0.5 + health_factor * 0.25 + role_factor * 0.25;
        if score >= 0.8 {
            ThreatLevel::Critical
        } else if score >= 0.6 {
            ThreatLevel::High
        } else if score >= 0.35 {
            ThreatLevel::Medium
        } else if score >= 0.15 {
            ThreatLevel::Low
        } else {
            ThreatLevel::None
        }
    }

    /// 計算總體威脅
    fn calculate_overall_threat(&self, enemies: &[EnemyInfo]) -> ThreatLevel {
        if enemies.is_empty() {
            return ThreatLevel::None;
        }

        let total_threat: f32 = enemies
            .iter()
            .map(|e| Self::threat_rank(e.threat_level))
            .sum();
        let avg_threat = total_threat / enemies.len() as f32;

        if avg_threat > 0.8 {
            ThreatLevel::Critical
        } else if avg_threat > 0.6 {
            ThreatLevel::High
        } else if avg_threat > 0.3 {
            ThreatLevel::Medium
        } else if avg_threat > 0.1 {
            ThreatLevel::Low
        } else {
            ThreatLevel::None
        }
    }

    /// 檢查是否在有利位置：具高度優勢且未被近距離壓制
    fn check_advantage_position(&self, transform: &Transform, enemies: &[EnemyInfo]) -> bool {
        if enemies.is_empty() || !transform.position.z.is_finite() {
            return false;
        }

        let elevated = transform.position.z > 0.0;
        let not_pressed = enemies
            .iter()
            .all(|enemy| !enemy.distance.is_finite() || enemy.distance >= 3.0);
        elevated && not_pressed
    }

    /// 檢查是否被包圍：近距離敵人覆蓋至少三個方位象限
    fn check_surrounded(&self, origin: (f32, f32), enemies: &[EnemyInfo]) -> bool {
        if enemies.len() < 3 {
            return false;
        }

        let mut quadrants = [false; 4];
        let mut close_enemies = 0usize;

        for enemy in enemies {
            if !enemy.distance.is_finite()
                || !enemy.position.0.is_finite()
                || !enemy.position.1.is_finite()
                || enemy.distance > 8.0
            {
                continue;
            }

            close_enemies += 1;
            let dx = enemy.position.0 - origin.0;
            let dy = enemy.position.1 - origin.1;
            if dx == 0.0 && dy == 0.0 {
                continue;
            }

            let angle = (dy.atan2(dx) + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU);
            // 以四捨五入避開 2.9999998 這類浮點邊界被 floor 到相鄰象限
            let quadrant = ((angle / std::f32::consts::FRAC_PI_2).round() as usize) % 4;
            quadrants[quadrant] = true;
        }

        close_enemies >= 3 && quadrants.iter().filter(|covered| **covered).count() >= 3
    }

    /// 計算隊伍陣型完整度（0.0～1.0）
    fn calculate_team_integrity(team_members: &[TeamMemberInfo]) -> f32 {
        if team_members.is_empty() {
            return 1.0;
        }

        let total: f32 = team_members
            .iter()
            .map(|member| {
                let proximity = if member.distance.is_finite() {
                    (1.0 - (member.distance / 20.0)).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let health = if member.health_percent.is_finite() {
                    member.health_percent.clamp(0.0, 1.0)
                } else {
                    0.0
                };
                proximity * 0.6 + health * 0.4
            })
            .sum();

        (total / team_members.len() as f32).clamp(0.0, 1.0)
    }

    /// 獲取目前可用的技能（過濾仍在冷卻中的技能）
    fn get_available_skills(&self) -> Vec<SkillInfo> {
        self.known_skills
            .iter()
            .filter_map(|skill| {
                let cooldown = self
                    .skill_cooldowns
                    .get(&skill.skill_id)
                    .copied()
                    .unwrap_or(0.0)
                    .max(0.0);
                let mut available = skill.clone();
                available.cooldown_remaining = cooldown;
                available.available = skill.available && cooldown <= f32::EPSILON;
                available.available.then_some(available)
            })
            .collect()
    }

    /// 評估並選擇策略
    pub fn evaluate_strategy(&mut self, context: &AdvancedAIContext) {
        let scores = self.calculate_strategy_scores(context);

        self.current_strategy = scores
            .iter()
            .filter(|(_, score)| !score.is_nan())
            .max_by(|a, b| a.1.total_cmp(b.1))
            .map(|(strategy, _)| *strategy)
            .unwrap_or(Strategy::Offensive);
    }

    /// 計算策略得分
    fn calculate_strategy_scores(&self, context: &AdvancedAIContext) -> HashMap<Strategy, f32> {
        let mut scores = HashMap::new();

        // 進攻策略得分
        let offensive_score = self.calculate_offensive_score(context);
        scores.insert(Strategy::Offensive, offensive_score);

        // 防禦策略得分
        let defensive_score = self.calculate_defensive_score(context);
        scores.insert(Strategy::Defensive, defensive_score);

        // 游擊策略得分
        let guerrilla_score = self.calculate_guerrilla_score(context);
        scores.insert(Strategy::Guerrilla, guerrilla_score);

        // 支援策略得分
        let support_score = self.calculate_support_score(context);
        scores.insert(Strategy::Support, support_score);

        // 撤退策略得分
        let retreat_score = self.calculate_retreat_score(context);
        scores.insert(Strategy::Retreat, retreat_score);

        // 待命策略得分
        let hold_score = self.calculate_hold_score(context);
        scores.insert(Strategy::HoldPosition, hold_score);

        scores
    }

    /// 計算進攻策略得分
    fn calculate_offensive_score(&self, context: &AdvancedAIContext) -> f32 {
        if context.enemy_info.is_empty() {
            return 0.0;
        }

        let health_factor = context.base_context.health_percent;
        let threat_factor = match context.base_context.threat_level {
            ThreatLevel::Critical => 0.2,
            ThreatLevel::High => 0.4,
            ThreatLevel::Medium => 0.7,
            ThreatLevel::Low => 0.9,
            ThreatLevel::None => 1.0,
        };

        let team_factor = if context.team_members.is_empty() {
            0.5
        } else {
            let avg_team_health: f32 = context
                .team_members
                .iter()
                .map(|m| m.health_percent)
                .sum::<f32>()
                / context.team_members.len() as f32;
            avg_team_health
        };

        (health_factor * 0.4 + threat_factor * 0.3 + team_factor * 0.3).min(1.0)
    }

    /// 計算防禦策略得分
    fn calculate_defensive_score(&self, context: &AdvancedAIContext) -> f32 {
        let health_factor = 1.0 - context.base_context.health_percent;
        let threat_factor = match context.base_context.threat_level {
            ThreatLevel::Critical => 0.9,
            ThreatLevel::High => 0.7,
            ThreatLevel::Medium => 0.4,
            ThreatLevel::Low => 0.2,
            ThreatLevel::None => 0.0,
        };

        let team_need_factor = context.team_members.iter().filter(|m| m.needs_help).count() as f32
            / (context.team_members.len() as f32 + 1.0);

        (health_factor * 0.5 + threat_factor * 0.3 + team_need_factor * 0.2).min(1.0)
    }

    /// 計算游擊策略得分
    fn calculate_guerrilla_score(&self, context: &AdvancedAIContext) -> f32 {
        if context.enemy_info.len() < 2 {
            return 0.2;
        }

        let health_factor = context.base_context.health_percent;
        let enemy_count_factor = (context.enemy_info.len() as f32 / 5.0).min(1.0);
        // 以耐力比例作為機動性代理值；實際移動速度由 Mobile 元件負責
        let mobility_factor = context.base_context.stamina_percent.clamp(0.0, 1.0);

        (health_factor * 0.3 + enemy_count_factor * 0.4 + mobility_factor * 0.3).min(1.0)
    }

    /// 計算支援策略得分
    fn calculate_support_score(&self, context: &AdvancedAIContext) -> f32 {
        if context.team_members.is_empty() {
            return 0.1;
        }

        let team_need_factor = context.team_members.iter().filter(|m| m.needs_help).count() as f32
            / context.team_members.len() as f32;

        let skill_factor = if self.has_support_skills(context) {
            0.8
        } else {
            0.2
        };

        (team_need_factor * 0.6 + skill_factor * 0.4).min(1.0)
    }

    /// 計算撤退策略得分
    fn calculate_retreat_score(&self, context: &AdvancedAIContext) -> f32 {
        let health_factor = 1.0 - context.base_context.health_percent;
        let threat_factor = match context.base_context.threat_level {
            ThreatLevel::Critical => 0.9,
            ThreatLevel::High => 0.7,
            ThreatLevel::Medium => 0.4,
            ThreatLevel::Low => 0.1,
            ThreatLevel::None => 0.0,
        };

        let escape_factor = if context.environment.retreat_path_available {
            0.8
        } else {
            0.2
        };

        (health_factor * 0.5 + threat_factor * 0.3 + escape_factor * 0.2).min(1.0)
    }

    /// 計算待命策略得分
    fn calculate_hold_score(&self, context: &AdvancedAIContext) -> f32 {
        if !context.enemy_info.is_empty() {
            return 0.1;
        }

        let position_factor = if context.environment.in_advantage_position {
            0.9
        } else {
            0.5
        };

        let team_factor = context.environment.team_formation_integrity;

        (position_factor * 0.6 + team_factor * 0.4).min(1.0)
    }

    /// 檢查是否有可用的治療或輔助技能
    fn has_support_skills(&self, context: &AdvancedAIContext) -> bool {
        context.skills_available.iter().any(|skill| {
            skill.available && matches!(skill.skill_type, SkillType::Heal | SkillType::Support)
        })
    }

    /// 選擇目標
    pub fn select_target(&self, context: &AdvancedAIContext) -> Option<Entity> {
        if context.enemy_info.is_empty() {
            return None;
        }

        // 計算每個敵人的優先級得分
        let mut target_scores = Vec::new();

        for enemy in &context.enemy_info {
            let mut score = 0.0;
            let mut total_weight = 0.0;

            for priority in &self.target_priorities {
                if priority.matches(enemy, context) {
                    score += priority.weight;
                    total_weight += priority.weight;
                }
            }

            if total_weight > 0.0 {
                let normalized_score = score / total_weight;
                target_scores.push((enemy.entity, normalized_score));
            }
        }

        // 選擇得分最高的目標
        target_scores
            .iter()
            .filter(|(_, score)| !score.is_nan())
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(entity, _)| *entity)
    }

    /// 執行策略
    #[allow(clippy::too_many_arguments)]
    pub fn execute_strategy(
        &mut self,
        context: &AdvancedAIContext,
        target: Entity,
        mobile: &mut Mobile,
        stats: &CombatStats,
        current_position: (f32, f32),
        commands: &mut Commands,
        attacker: Entity,
    ) {
        match self.current_strategy {
            Strategy::Offensive => {
                self.execute_offensive_strategy(context, target, mobile, commands, attacker)
            }
            Strategy::Defensive => {
                self.execute_defensive_strategy(context, mobile, current_position)
            }
            Strategy::Guerrilla => {
                self.execute_guerrilla_strategy(context, target, mobile, commands, attacker)
            }
            Strategy::Support => self.execute_support_strategy(context, mobile, stats),
            Strategy::Retreat => self.execute_retreat_strategy(context, mobile, current_position),
            Strategy::HoldPosition => self.execute_hold_strategy(mobile),
        }
    }

    /// 執行進攻策略
    fn execute_offensive_strategy(
        &mut self,
        context: &AdvancedAIContext,
        target: Entity,
        mobile: &mut Mobile,
        commands: &mut Commands,
        attacker: Entity,
    ) {
        // 找到目標位置
        if let Some(target_info) = context.enemy_info.iter().find(|e| e.entity == target) {
            if target_info.in_range {
                // 在攻擊範圍內：停止移動並向戰鬥系統表達攻擊意圖
                mobile.stop_moving();
                commands.entity(attacker).insert(AttackTarget { target });
            } else {
                // 移動到目標
                mobile.start_moving_to(glam::Vec3::new(
                    target_info.position.0,
                    target_info.position.1,
                    0.0,
                ));
            }
        }
    }

    /// 執行防禦策略：與最近敵人保持距離，避免被貼身
    fn execute_defensive_strategy(
        &mut self,
        context: &AdvancedAIContext,
        mobile: &mut Mobile,
        current_position: (f32, f32),
    ) {
        let Some(closest_enemy) = context
            .enemy_info
            .iter()
            .filter(|enemy| enemy.distance.is_finite())
            .min_by(|a, b| a.distance.total_cmp(&b.distance))
        else {
            mobile.stop_moving();
            return;
        };

        if closest_enemy.distance < 3.0 {
            let dx = current_position.0 - closest_enemy.position.0;
            let dy = current_position.1 - closest_enemy.position.1;
            let length = (dx * dx + dy * dy).sqrt();
            let (direction_x, direction_y) = if length > f32::EPSILON {
                (dx / length, dy / length)
            } else {
                (1.0, 0.0)
            };
            mobile.start_moving_to(glam::Vec3::new(
                current_position.0 + direction_x * 4.0,
                current_position.1 + direction_y * 4.0,
                0.0,
            ));
        } else {
            mobile.stop_moving();
        }
    }

    /// 執行游擊策略
    fn execute_guerrilla_strategy(
        &mut self,
        context: &AdvancedAIContext,
        target: Entity,
        mobile: &mut Mobile,
        commands: &mut Commands,
        attacker: Entity,
    ) {
        // 游擊戰：攻擊後移動
        if let Some(target_info) = context.enemy_info.iter().find(|e| e.entity == target) {
            if target_info.in_range {
                // 在攻擊範圍內：表達攻擊意圖後立刻脫離
                mobile.stop_moving();
                commands.entity(attacker).insert(AttackTarget { target });

                // 攻擊後移動到隨機位置
                let random_x = target_info.position.0 + (rand::random::<f32>() - 0.5) * 10.0;
                let random_y = target_info.position.1 + (rand::random::<f32>() - 0.5) * 10.0;
                mobile.start_moving_to(glam::Vec3::new(random_x, random_y, 0.0));
            } else {
                mobile.start_moving_to(glam::Vec3::new(
                    target_info.position.0,
                    target_info.position.1,
                    0.0,
                ));
            }
        }
    }

    /// 執行支援策略
    fn execute_support_strategy(
        &mut self,
        context: &AdvancedAIContext,
        mobile: &mut Mobile,
        _stats: &CombatStats,
    ) {
        // 找到需要幫助的隊友
        if let Some(teammate) = context.team_members.iter().find(|m| m.needs_help) {
            mobile.start_moving_to(glam::Vec3::new(
                teammate.position.0,
                teammate.position.1,
                0.0,
            ));
            // 技能施放由 skill/combat 系統處理；AI 僅負責接近需要支援的隊友
        } else {
            mobile.stop_moving();
        }
    }

    /// 執行撤退策略
    fn execute_retreat_strategy(
        &mut self,
        context: &AdvancedAIContext,
        mobile: &mut Mobile,
        current_position: (f32, f32),
    ) {
        // 遠離最近的敵人
        if let Some(closest_enemy) = context
            .enemy_info
            .iter()
            .filter(|e| !e.distance.is_nan())
            .min_by(|a, b| a.distance.total_cmp(&b.distance))
        {
            let retreat_x = current_position.0 - (closest_enemy.position.0 - current_position.0);
            let retreat_y = current_position.1 - (closest_enemy.position.1 - current_position.1);

            mobile.start_moving_to(glam::Vec3::new(retreat_x, retreat_y, 0.0));
        }
    }

    /// 執行待命策略
    fn execute_hold_strategy(&mut self, mobile: &mut Mobile) {
        mobile.stop_moving();
    }
}

impl TargetPriority {
    /// 檢查條件是否匹配
    pub fn matches(&self, enemy: &EnemyInfo, context: &AdvancedAIContext) -> bool {
        // 檢查目標類型匹配
        let type_matches = match self.target_type {
            TargetType::Closest => {
                // 檢查是否為最近目標
                context
                    .enemy_info
                    .iter()
                    .filter(|e| !e.distance.is_nan())
                    .min_by(|a, b| a.distance.total_cmp(&b.distance))
                    .map(|closest| closest.entity == enemy.entity)
                    .unwrap_or(false)
            }
            TargetType::Weakest => {
                // 檢查是否為最弱目標
                context
                    .enemy_info
                    .iter()
                    .filter(|e| !e.health_percent.is_nan())
                    .min_by(|a, b| a.health_percent.total_cmp(&b.health_percent))
                    .map(|weakest| weakest.entity == enemy.entity)
                    .unwrap_or(false)
            }
            TargetType::Strongest => {
                // 檢查是否為最強目標
                context
                    .enemy_info
                    .iter()
                    .filter(|e| !e.health_percent.is_nan())
                    .max_by(|a, b| a.health_percent.total_cmp(&b.health_percent))
                    .map(|strongest| strongest.entity == enemy.entity)
                    .unwrap_or(false)
            }
            TargetType::Healer => enemy.role == AIType::Merchant, // 假設商人為治療者
            TargetType::Mage => enemy.role == AIType::Aggressive, // 假設侵略者為法師
            TargetType::Ranged => enemy.role == AIType::Guard,    // 假設守衛為遠程
            TargetType::TeamMember(_) => false,                   // 隊伍成員不是敵人
        };

        if !type_matches {
            return false;
        }

        // 檢查附加條件
        match &self.condition {
            TargetCondition::Always => true,
            TargetCondition::HealthBelow(threshold) => enemy.health_percent < *threshold,
            TargetCondition::HealthAbove(threshold) => enemy.health_percent > *threshold,
            TargetCondition::DistanceLessThan(distance) => enemy.distance < *distance,
            TargetCondition::DistanceGreaterThan(distance) => enemy.distance > *distance,
            TargetCondition::SkillAvailable(skill_id) => context
                .skills_available
                .iter()
                .any(|skill| skill.skill_id == *skill_id && skill.available),
            TargetCondition::TeamNeedsHelp => context.team_members.iter().any(|m| m.needs_help),
        }
    }
}

/// 隊伍策略投票：回傳票數最高的策略；平手時依固定順序取前者
fn select_team_strategy(strategies: &[Strategy]) -> Option<Strategy> {
    const PRIORITY: [Strategy; 6] = [
        Strategy::Offensive,
        Strategy::Defensive,
        Strategy::Guerrilla,
        Strategy::Support,
        Strategy::Retreat,
        Strategy::HoldPosition,
    ];

    let mut best = None;
    let mut best_count = 0usize;
    for candidate in PRIORITY {
        let count = strategies
            .iter()
            .filter(|strategy| **strategy == candidate)
            .count();
        if count > best_count {
            best = Some(candidate);
            best_count = count;
        }
    }
    best
}

/// 隊伍管理系統：以多數決收斂同隊成員的策略，避免各自為戰
pub fn team_management_system(mut teams: Query<&mut AdvancedAIController>) {
    let mut team_strategies: HashMap<u32, Vec<Strategy>> = HashMap::new();
    for controller in teams.iter() {
        if controller.team_id != 0 {
            team_strategies
                .entry(controller.team_id)
                .or_default()
                .push(controller.current_strategy);
        }
    }

    let team_majorities: HashMap<u32, Strategy> = team_strategies
        .into_iter()
        .filter_map(|(team_id, strategies)| {
            select_team_strategy(&strategies).map(|strategy| (team_id, strategy))
        })
        .collect();

    for mut controller in teams.iter_mut() {
        if let Some(strategy) = team_majorities.get(&controller.team_id) {
            controller.current_strategy = *strategy;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_enemy(bits: u64, distance: f32, health_percent: f32) -> EnemyInfo {
        EnemyInfo {
            entity: Entity::from_bits(bits),
            position: (distance, 0.0),
            health_percent,
            threat_level: ThreatLevel::Medium,
            role: AIType::Aggressive,
            distance,
            in_range: distance < 5.0,
        }
    }

    #[test]
    fn test_advanced_ai_handles_nan_metrics_without_panic() {
        let mut controller = AdvancedAIController::default();
        let nan_enemy = make_enemy(1, f32::NAN, f32::NAN);
        let weak_close_enemy = make_enemy(2, 2.0, 0.2);
        let strong_far_enemy = make_enemy(3, 8.0, 0.9);

        let context = AdvancedAIContext {
            base_context: super::super::ai::AIContext {
                health_percent: f32::NAN,
                stamina_percent: 1.0,
                mana_percent: 1.0,
                target_distance: Some(f32::NAN),
                target_health_percent: None,
                threat_level: ThreatLevel::High,
                enemy_count: 3,
                distance_to_home: 0.0,
                alert_state: AlertState::Combat,
            },
            team_members: Vec::new(),
            enemy_info: vec![
                nan_enemy.clone(),
                weak_close_enemy.clone(),
                strong_far_enemy.clone(),
            ],
            environment: EnvironmentInfo {
                has_cover: false,
                in_advantage_position: false,
                is_surrounded: false,
                retreat_path_available: true,
                team_formation_integrity: 1.0,
            },
            skills_available: Vec::new(),
        };

        // evaluate_strategy、select_target 與 execute_retreat_strategy 在含 NaN 時不得 panic
        controller.evaluate_strategy(&context);
        let selected = controller.select_target(&context);
        assert_eq!(selected, Some(weak_close_enemy.entity));

        let mut mobile = Mobile::default();
        controller.execute_retreat_strategy(&context, &mut mobile, (0.0, 0.0));
        assert!(mobile.is_moving);

        let closest_priority = TargetPriority {
            target_type: TargetType::Closest,
            weight: 1.0,
            condition: TargetCondition::Always,
        };
        assert!(closest_priority.matches(&weak_close_enemy, &context));
        assert!(!closest_priority.matches(&nan_enemy, &context));

        let weakest_priority = TargetPriority {
            target_type: TargetType::Weakest,
            weight: 1.0,
            condition: TargetCondition::Always,
        };
        assert!(weakest_priority.matches(&weak_close_enemy, &context));
        assert!(!weakest_priority.matches(&nan_enemy, &context));

        let strongest_priority = TargetPriority {
            target_type: TargetType::Strongest,
            weight: 1.0,
            condition: TargetCondition::Always,
        };
        assert!(strongest_priority.matches(&strong_far_enemy, &context));
        assert!(!strongest_priority.matches(&nan_enemy, &context));
    }

    fn make_enemy_at(bits: u64, x: f32, y: f32, distance: f32) -> EnemyInfo {
        EnemyInfo {
            entity: Entity::from_bits(bits),
            position: (x, y),
            health_percent: 0.5,
            threat_level: ThreatLevel::Medium,
            role: AIType::Aggressive,
            distance,
            in_range: distance < 5.0,
        }
    }

    fn make_context(
        enemies: Vec<EnemyInfo>,
        team_members: Vec<TeamMemberInfo>,
        skills_available: Vec<SkillInfo>,
    ) -> AdvancedAIContext {
        AdvancedAIContext {
            base_context: super::super::ai::AIContext {
                health_percent: 0.5,
                stamina_percent: 0.5,
                mana_percent: 0.5,
                target_distance: None,
                target_health_percent: None,
                threat_level: ThreatLevel::Medium,
                enemy_count: enemies.len(),
                distance_to_home: 0.0,
                alert_state: AlertState::Combat,
            },
            team_members,
            enemy_info: enemies,
            environment: EnvironmentInfo {
                has_cover: false,
                in_advantage_position: false,
                is_surrounded: false,
                retreat_path_available: true,
                team_formation_integrity: 1.0,
            },
            skills_available,
        }
    }

    fn skill(id: u16, skill_type: SkillType, available: bool) -> SkillInfo {
        SkillInfo {
            skill_id: id,
            name: format!("skill_{id}"),
            available,
            cooldown_remaining: 0.0,
            skill_type,
            range: 1.0,
            mana_cost: 0,
        }
    }

    #[test]
    fn test_threat_scales_with_proximity_health_and_role() {
        let close_weak = AdvancedAIController::calculate_enemy_threat(1.0, 0.1, AIType::Aggressive);
        let far_healthy = AdvancedAIController::calculate_enemy_threat(19.0, 0.9, AIType::Merchant);

        assert_eq!(close_weak, ThreatLevel::Critical);
        assert!(
            AdvancedAIController::threat_rank(close_weak)
                > AdvancedAIController::threat_rank(far_healthy)
        );

        let nan_threat =
            AdvancedAIController::calculate_enemy_threat(f32::NAN, f32::NAN, AIType::Passive);
        assert_eq!(nan_threat, ThreatLevel::None);
    }

    #[test]
    fn test_surrounded_requires_three_close_quadrants() {
        let controller = AdvancedAIController::default();

        let spread = vec![
            make_enemy_at(1, 5.0, 0.0, 5.0),
            make_enemy_at(2, 0.0, 5.0, 5.0),
            make_enemy_at(3, -5.0, 0.0, 5.0),
        ];
        assert!(controller.check_surrounded((0.0, 0.0), &spread));

        let same_direction = vec![
            make_enemy_at(4, 5.0, 0.0, 5.0),
            make_enemy_at(5, 6.0, 0.0, 6.0),
            make_enemy_at(6, 7.0, 0.0, 7.0),
        ];
        assert!(!controller.check_surrounded((0.0, 0.0), &same_direction));

        let too_few = vec![
            make_enemy_at(7, 5.0, 0.0, 5.0),
            make_enemy_at(8, 0.0, 5.0, 5.0),
        ];
        assert!(!controller.check_surrounded((0.0, 0.0), &too_few));
    }

    #[test]
    fn test_team_integrity_rewards_proximity_and_health() {
        assert_eq!(AdvancedAIController::calculate_team_integrity(&[]), 1.0);

        let close_healthy = vec![TeamMemberInfo {
            entity: Entity::from_bits(1),
            position: (1.0, 1.0),
            health_percent: 1.0,
            role: AIType::Guard,
            needs_help: false,
            distance: 1.0,
        }];
        let far_hurt = vec![TeamMemberInfo {
            entity: Entity::from_bits(2),
            position: (30.0, 30.0),
            health_percent: 0.1,
            role: AIType::Guard,
            needs_help: true,
            distance: 30.0,
        }];

        let healthy_score = AdvancedAIController::calculate_team_integrity(&close_healthy);
        let hurt_score = AdvancedAIController::calculate_team_integrity(&far_hurt);
        assert!(healthy_score > hurt_score);
        assert!((0.0..=1.0).contains(&healthy_score));
        assert!((0.0..=1.0).contains(&hurt_score));
    }

    #[test]
    fn test_available_skills_filter_active_cooldowns() {
        let mut controller = AdvancedAIController {
            known_skills: vec![
                skill(1, SkillType::Attack, true),
                skill(2, SkillType::Heal, true),
            ],
            ..Default::default()
        };
        assert_eq!(controller.get_available_skills().len(), 2);

        controller.skill_cooldowns.insert(1, 1.5);
        let available = controller.get_available_skills();
        assert_eq!(available.len(), 1);
        assert_eq!(available[0].skill_id, 2);

        controller.skill_cooldowns.clear();
        assert_eq!(controller.get_available_skills().len(), 2);
    }

    #[test]
    fn test_support_score_uses_available_support_skills() {
        let controller = AdvancedAIController::default();
        let teammate = TeamMemberInfo {
            entity: Entity::from_bits(9),
            position: (2.0, 0.0),
            health_percent: 0.2,
            role: AIType::Guard,
            needs_help: true,
            distance: 2.0,
        };

        let without_skill = make_context(vec![], vec![teammate.clone()], vec![]);
        let with_skill = make_context(
            vec![],
            vec![teammate],
            vec![skill(42, SkillType::Heal, true)],
        );

        assert!(
            controller.calculate_support_score(&with_skill)
                > controller.calculate_support_score(&without_skill)
        );
    }

    #[test]
    fn test_skill_available_target_condition() {
        let enemy = make_enemy(11, 2.0, 0.5);
        let priority = TargetPriority {
            target_type: TargetType::Closest,
            weight: 1.0,
            condition: TargetCondition::SkillAvailable(42),
        };

        let with_skill = make_context(
            vec![enemy.clone()],
            vec![],
            vec![skill(42, SkillType::Attack, true)],
        );
        assert!(priority.matches(&enemy, &with_skill));

        let without_skill = make_context(vec![enemy.clone()], vec![], vec![]);
        assert!(!priority.matches(&enemy, &without_skill));
    }

    #[test]
    fn test_defensive_strategy_moves_away_from_close_enemy() {
        let mut controller = AdvancedAIController::default();
        let context = make_context(vec![make_enemy_at(12, 1.0, 0.0, 1.0)], vec![], vec![]);
        let mut mobile = Mobile::default();

        controller.execute_defensive_strategy(&context, &mut mobile, (0.0, 0.0));

        assert!(mobile.is_moving);
        let target = mobile.target_position.expect("防禦策略應設定退避目標");
        assert!(target.x < 0.0);
    }

    #[test]
    fn test_team_strategy_majority_is_deterministic() {
        assert_eq!(
            select_team_strategy(&[
                Strategy::Defensive,
                Strategy::Defensive,
                Strategy::Offensive,
            ]),
            Some(Strategy::Defensive)
        );
        assert_eq!(
            select_team_strategy(&[Strategy::Retreat, Strategy::Support]),
            Some(Strategy::Support)
        );
        assert_eq!(select_team_strategy(&[]), None);
    }
}
