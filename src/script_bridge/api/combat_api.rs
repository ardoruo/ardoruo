use rhai::{Array, Dynamic, Engine, exported_module};

use crate::core::script_host_bridge::{
    ScriptHostHandle, set_script_host as set_global_script_host,
};
use crate::web_admin::bridge::SpawnerCategory;

#[derive(Clone)]
pub struct CombatAPI {
    host_handle: Option<ScriptHostHandle>,
}

impl Default for CombatAPI {
    fn default() -> Self {
        Self::new()
    }
}

impl CombatAPI {
    pub fn new() -> Self {
        Self { host_handle: None }
    }

    pub fn with_script_host(mut self, host_handle: ScriptHostHandle) -> Self {
        self.host_handle = Some(host_handle);
        self
    }

    pub fn register(&self, engine: &mut Engine) {
        let module = exported_module!(combat_module);
        engine.register_static_module("Combat", module.into());
    }

    /// 設定全域受控腳本宿主句柄（無鎖穿透，取代直接持有 WorldManager 寫鎖）
    pub fn set_script_host(host_handle: ScriptHostHandle) {
        set_global_script_host(host_handle);
    }
}

#[rhai::export_module]
mod combat_module {
    use crate::core::script_host_bridge::{
        ScriptHostCommand, WorldReadSnapshot, current_script_host,
    };
    use rhai::plugin::*;
    use rhai::{Array, Dynamic, FuncRegistration, Module, NativeCallContext};
    use std::any::TypeId;
    use std::mem;
    use tracing::{error, info, warn};

    fn with_snapshot<F, T>(operation: F) -> Dynamic
    where
        F: FnOnce(&WorldReadSnapshot) -> Result<T, String>,
        T: Into<Dynamic>,
    {
        let Some(host) = current_script_host() else {
            error!("CombatAPI: 尚未設定受控腳本宿主句柄");
            return Dynamic::UNIT;
        };
        let snap = host.snapshot();
        match operation(&snap) {
            Ok(res) => res.into(),
            Err(err) => {
                warn!("CombatAPI 唯讀查詢失敗: {}", err);
                Dynamic::UNIT
            }
        }
    }

    fn send_command(cmd: ScriptHostCommand) -> Dynamic {
        let Some(host) = current_script_host() else {
            error!("CombatAPI: 尚未設定受控腳本宿主句柄");
            return Dynamic::UNIT;
        };
        match host.try_send(cmd) {
            Ok(()) => true.into(),
            Err(err) => {
                error!("CombatAPI 命令送出失敗: {}", err);
                Dynamic::UNIT
            }
        }
    }

    // 戰鬥開始和結束
    pub fn start_combat(attacker_id: i64, defender_id: i64) -> Dynamic {
        if attacker_id < 0 || defender_id < 0 {
            return false.into();
        }
        send_command(ScriptHostCommand::StartCombat {
            attacker_id: attacker_id as u64,
            defender_id: defender_id as u64,
        })
    }

    pub fn end_combat(combat_id: i64) -> Dynamic {
        if combat_id < 0 {
            return false.into();
        }
        send_command(ScriptHostCommand::ClearCombatTarget {
            entity_id: combat_id as u64,
        })
    }

    pub fn is_in_combat(entity_id: i64) -> Dynamic {
        if entity_id < 0 {
            return false.into();
        }
        with_snapshot(|snap| {
            let entity = snap
                .get_entity(entity_id as u64)
                .ok_or_else(|| format!("實體 {} 不存在於快照中", entity_id))?;
            entity
                .in_combat
                .ok_or_else(|| format!("實體 {} 沒有戰鬥狀態組件", entity_id))
        })
    }

    pub fn get_combat_target(entity_id: i64) -> Dynamic {
        if entity_id < 0 {
            return Dynamic::UNIT;
        }
        with_snapshot(|snap| {
            let entity = snap
                .get_entity(entity_id as u64)
                .ok_or_else(|| format!("實體 {} 不存在於快照中", entity_id))?;
            if entity.in_combat.is_none() {
                return Err(format!("實體 {} 沒有戰鬥狀態組件", entity_id));
            }
            Ok(entity.combat_target.unwrap_or(0) as i64)
        })
    }

    pub fn set_combat_target(entity_id: i64, target_id: i64) -> Dynamic {
        if entity_id < 0 || target_id < 0 {
            return false.into();
        }
        send_command(ScriptHostCommand::SetCombatTarget {
            entity_id: entity_id as u64,
            target_id: target_id as u64,
        })
    }

    pub fn clear_combat_target(entity_id: i64) -> Dynamic {
        if entity_id < 0 {
            return false.into();
        }
        send_command(ScriptHostCommand::ClearCombatTarget {
            entity_id: entity_id as u64,
        })
    }

    // 攻擊和傷害系統
    pub fn attack(attacker_id: i64, defender_id: i64, attack_type: &str) -> Dynamic {
        if attacker_id < 0 || defender_id < 0 {
            return false.into();
        }
        send_command(ScriptHostCommand::Attack {
            attacker_id: attacker_id as u64,
            defender_id: defender_id as u64,
            attack_type: attack_type.to_string(),
        })
    }

    pub fn calculate_damage(attacker_id: i64, defender_id: i64, attack_type: &str) -> Dynamic {
        info!(
            "計算實體 {} 對實體 {} 的 {} 傷害: 50",
            attacker_id, defender_id, attack_type
        );
        50_i64.into()
    }

    pub fn apply_damage(
        defender_id: i64,
        damage: i64,
        damage_type: &str,
        attacker_id: i64,
    ) -> Dynamic {
        if defender_id < 0 || attacker_id < 0 {
            return false.into();
        }
        send_command(ScriptHostCommand::DamageEntity {
            entity_id: defender_id as u64,
            amount: damage as i32,
            damage_type: damage_type.to_string(),
            attacker_id: attacker_id as u64,
        })
    }

    pub fn get_damage_modifier(attacker_id: i64, defender_id: i64, damage_type: &str) -> Dynamic {
        info!(
            "📊 獲取實體 {} 對實體 {} 的 {} 傷害修正",
            attacker_id, defender_id, damage_type
        );
        1.2.into()
    }

    // 血量相關函數
    pub fn get_entity_health(entity_id: i64) -> Dynamic {
        if entity_id < 0 {
            return Dynamic::UNIT;
        }
        with_snapshot(|snap| {
            let entity = snap
                .get_entity(entity_id as u64)
                .ok_or_else(|| format!("實體 {} 不存在於快照中", entity_id))?;
            let (current, max) = entity
                .health
                .ok_or_else(|| format!("實體 {} 沒有血量組件", entity_id))?;
            let mut health = rhai::Map::new();
            health.insert("current".into(), Dynamic::from(current as i64));
            health.insert("max".into(), Dynamic::from(max as i64));
            Ok(Dynamic::from(health))
        })
    }

    pub fn heal_entity(entity_id: i64, amount: i64) -> Dynamic {
        if entity_id < 0 {
            return false.into();
        }
        send_command(ScriptHostCommand::HealEntity {
            entity_id: entity_id as u64,
            amount: amount as i32,
        })
    }

    pub fn set_damage_modifier(
        attacker_id: i64,
        defender_id: i64,
        damage_type: &str,
        modifier: f64,
    ) -> Dynamic {
        info!(
            "📊 設置實體 {} 對實體 {} 的 {} 傷害修正為 {}",
            attacker_id, defender_id, damage_type, modifier
        );
        true.into()
    }

    // 命中率和閃避系統
    pub fn calculate_hit_chance(attacker_id: i64, defender_id: i64) -> Dynamic {
        info!(
            "🎯 計算實體 {} 對實體 {} 的命中率",
            attacker_id, defender_id
        );
        75_i64.into()
    }

    pub fn set_hit_chance(attacker_id: i64, defender_id: i64, chance: i64) -> Dynamic {
        info!(
            "🎯 設置實體 {} 對實體 {} 的命中率為 {}%",
            attacker_id, defender_id, chance
        );
        true.into()
    }

    pub fn calculate_dodge_chance(attacker_id: i64, defender_id: i64) -> Dynamic {
        info!(
            "🔄 計算實體 {} 對實體 {} 的閃避率",
            attacker_id, defender_id
        );
        25_i64.into()
    }

    pub fn set_dodge_chance(attacker_id: i64, defender_id: i64, chance: i64) -> Dynamic {
        info!(
            "🔄 設置實體 {} 對實體 {} 的閃避率為 {}%",
            attacker_id, defender_id, chance
        );
        true.into()
    }

    pub fn check_hit(attacker_id: i64, defender_id: i64) -> Dynamic {
        info!("🎯 檢查實體 {} 是否命中實體 {}", attacker_id, defender_id);
        true.into()
    }

    pub fn check_dodge(attacker_id: i64, defender_id: i64) -> Dynamic {
        info!(
            "🔄 檢查實體 {} 是否閃避實體 {} 的攻擊",
            defender_id, attacker_id
        );
        false.into()
    }

    // 暴擊和特殊攻擊系統
    pub fn calculate_critical_chance(attacker_id: i64, defender_id: i64) -> Dynamic {
        info!(
            "💥 計算實體 {} 對實體 {} 的暴擊率",
            attacker_id, defender_id
        );
        10_i64.into()
    }

    pub fn set_critical_chance(attacker_id: i64, defender_id: i64, chance: i64) -> Dynamic {
        info!(
            "💥 設置實體 {} 對實體 {} 的暴擊率為 {}%",
            attacker_id, defender_id, chance
        );
        true.into()
    }

    pub fn get_critical_multiplier(attacker_id: i64, defender_id: i64) -> Dynamic {
        info!(
            "💥 獲取實體 {} 對實體 {} 的暴擊倍率",
            attacker_id, defender_id
        );
        2.0.into()
    }

    pub fn set_critical_multiplier(attacker_id: i64, defender_id: i64, multiplier: f64) -> Dynamic {
        info!(
            "💥 設置實體 {} 對實體 {} 的暴擊倍率為 {}",
            attacker_id, defender_id, multiplier
        );
        true.into()
    }

    pub fn check_critical(attacker_id: i64, defender_id: i64) -> Dynamic {
        info!(
            "💥 檢查實體 {} 對實體 {} 是否暴擊",
            attacker_id, defender_id
        );
        false.into()
    }

    pub fn apply_critical_damage(defender_id: i64, base_damage: i64, multiplier: f64) -> Dynamic {
        info!(
            "💥 對實體 {} 造成暴擊傷害: {} × {} = {}",
            defender_id,
            base_damage,
            multiplier,
            (base_damage as f64 * multiplier) as i64
        );
        true.into()
    }

    // 防禦和減傷系統
    pub fn calculate_defense(defender_id: i64, damage_type: &str) -> Dynamic {
        info!("🛡️ 計算實體 {} 對 {} 的防禦力", defender_id, damage_type);
        20_i64.into()
    }

    pub fn set_defense(defender_id: i64, damage_type: &str, defense: i64) -> Dynamic {
        info!(
            "🛡️ 設置實體 {} 對 {} 的防禦力為 {}",
            defender_id, damage_type, defense
        );
        true.into()
    }

    pub fn calculate_damage_reduction(defender_id: i64, damage_type: &str) -> Dynamic {
        info!("🛡️ 計算實體 {} 對 {} 的傷害減免", defender_id, damage_type);
        15_i64.into()
    }

    pub fn set_damage_reduction(defender_id: i64, damage_type: &str, reduction: i64) -> Dynamic {
        info!(
            "🛡️ 設置實體 {} 對 {} 的傷害減免為 {}%",
            defender_id, damage_type, reduction
        );
        true.into()
    }

    pub fn apply_damage_reduction(damage: i64, reduction: i64) -> Dynamic {
        let reduced_damage = damage * (100 - reduction) / 100;
        info!(
            "🛡️ 應用傷害減免: {} - {}% = {}",
            damage, reduction, reduced_damage
        );
        Dynamic::from(reduced_damage)
    }

    // 抗性和免疫系統
    pub fn get_resistance(entity_id: i64, damage_type: &str) -> Dynamic {
        info!("🛡️ 獲取實體 {} 對 {} 的抗性", entity_id, damage_type);
        30_i64.into()
    }

    pub fn set_resistance(entity_id: i64, damage_type: &str, resistance: i64) -> Dynamic {
        info!(
            "🛡️ 設置實體 {} 對 {} 的抗性為 {}%",
            entity_id, damage_type, resistance
        );
        true.into()
    }

    pub fn has_immunity(entity_id: i64, damage_type: &str) -> Dynamic {
        info!("🛡️ 檢查實體 {} 是否對 {} 免疫", entity_id, damage_type);
        false.into()
    }

    pub fn set_immunity(entity_id: i64, damage_type: &str, immune: bool) -> Dynamic {
        info!(
            "🛡️ 設置實體 {} 對 {} 免疫為 {}",
            entity_id, damage_type, immune
        );
        true.into()
    }

    pub fn get_vulnerability(entity_id: i64, damage_type: &str) -> Dynamic {
        info!("💔 獲取實體 {} 對 {} 的弱點", entity_id, damage_type);
        0_i64.into()
    }

    pub fn set_vulnerability(entity_id: i64, damage_type: &str, vulnerability: i64) -> Dynamic {
        info!(
            "💔 設置實體 {} 對 {} 的弱點為 {}%",
            entity_id, damage_type, vulnerability
        );
        true.into()
    }

    // 戰鬥狀態和效果
    pub fn add_combat_effect(entity_id: i64, effect_type: &str, duration: i64) -> Dynamic {
        info!(
            "✨ 給實體 {} 添加戰鬥效果 {} 持續 {} 秒",
            entity_id, effect_type, duration
        );
        true.into()
    }

    pub fn remove_combat_effect(entity_id: i64, effect_type: &str) -> Dynamic {
        info!("❌ 移除實體 {} 的戰鬥效果 {}", entity_id, effect_type);
        true.into()
    }

    pub fn has_combat_effect(entity_id: i64, effect_type: &str) -> Dynamic {
        info!("✨ 檢查實體 {} 是否有戰鬥效果 {}", entity_id, effect_type);
        false.into()
    }

    pub fn get_combat_effects(entity_id: i64) -> Array {
        info!("✨ 獲取實體 {} 的所有戰鬥效果", entity_id);
        let mut effects = Array::new();
        effects.push(Dynamic::from("bleeding"));
        effects.push(Dynamic::from("poisoned"));
        effects
    }

    pub fn apply_combat_effect_damage(entity_id: i64, effect_type: &str) -> Dynamic {
        info!("💥 對實體 {} 應用戰鬥效果 {} 傷害", entity_id, effect_type);
        10_i64.into()
    }

    // 戰鬥技能和特殊能力
    pub fn use_combat_skill(entity_id: i64, skill_name: &str, target_id: i64) -> Dynamic {
        info!(
            "🎯 實體 {} 使用戰鬥技能 {} 於目標 {}",
            entity_id, skill_name, target_id
        );
        true.into()
    }

    pub fn can_use_combat_skill(entity_id: i64, skill_name: &str) -> Dynamic {
        info!(
            "✅ 檢查實體 {} 是否可以使用戰鬥技能 {}",
            entity_id, skill_name
        );
        true.into()
    }

    pub fn get_combat_skill_cooldown(entity_id: i64, skill_name: &str) -> Dynamic {
        info!("⏱️ 獲取實體 {} 戰鬥技能 {} 冷卻時間", entity_id, skill_name);
        10_i64.into()
    }

    pub fn set_combat_skill_cooldown(entity_id: i64, skill_name: &str, seconds: i64) -> Dynamic {
        info!(
            "⏱️ 設置實體 {} 戰鬥技能 {} 冷卻時間為 {} 秒",
            entity_id, skill_name, seconds
        );
        true.into()
    }

    pub fn is_combat_skill_on_cooldown(entity_id: i64, skill_name: &str) -> Dynamic {
        info!(
            "⏱️ 檢查實體 {} 戰鬥技能 {} 是否在冷卻中",
            entity_id, skill_name
        );
        false.into()
    }

    // 戰鬥 AI 和行為
    pub fn set_combat_ai(entity_id: i64, ai_type: &str) -> Dynamic {
        info!("🤖 設置實體 {} 戰鬥 AI 為 {}", entity_id, ai_type);
        true.into()
    }

    pub fn get_combat_ai(entity_id: i64) -> Dynamic {
        info!("🤖 獲取實體 {} 戰鬥 AI", entity_id);
        "aggressive".into()
    }

    pub fn update_combat_ai(entity_id: i64) -> Dynamic {
        info!("🤖 更新實體 {} 戰鬥 AI", entity_id);
        true.into()
    }

    pub fn set_combat_behavior(entity_id: i64, behavior: &str) -> Dynamic {
        info!("🎭 設置實體 {} 戰鬥行為為 {}", entity_id, behavior);
        true.into()
    }

    pub fn get_combat_behavior(entity_id: i64) -> Dynamic {
        info!("🎭 獲取實體 {} 戰鬥行為", entity_id);
        "attack_nearest".into()
    }

    // 戰鬥距離和位置
    pub fn get_combat_range(attacker_id: i64, defender_id: i64) -> Dynamic {
        info!(
            "📏 獲取實體 {} 和實體 {} 的戰鬥距離",
            attacker_id, defender_id
        );
        5_i64.into()
    }

    pub fn is_in_combat_range(attacker_id: i64, defender_id: i64) -> Dynamic {
        info!(
            "📏 檢查實體 {} 是否在實體 {} 的戰鬥範圍內",
            attacker_id, defender_id
        );
        true.into()
    }

    pub fn set_combat_range(entity_id: i64, range: i64) -> Dynamic {
        info!("📏 設置實體 {} 的戰鬥範圍為 {}", entity_id, range);
        true.into()
    }

    pub fn get_preferred_combat_distance(entity_id: i64) -> Dynamic {
        info!("📏 獲取實體 {} 的偏好戰鬥距離", entity_id);
        3_i64.into()
    }

    pub fn set_preferred_combat_distance(entity_id: i64, distance: i64) -> Dynamic {
        info!("📏 設置實體 {} 的偏好戰鬥距離為 {}", entity_id, distance);
        true.into()
    }

    // 戰鬥獎勵和戰利品
    pub fn calculate_combat_rewards(attacker_id: i64, defender_id: i64) -> Array {
        info!(
            "💰 計算實體 {} 擊敗實體 {} 的戰鬥獎勵",
            attacker_id, defender_id
        );
        let category = super::resolve_defender_category(defender_id);
        super::calculate_combat_rewards_for_category(category)
    }

    pub fn apply_combat_rewards(attacker_id: i64, _rewards: Array) -> Dynamic {
        info!("💰 給實體 {} 應用戰鬥獎勵", attacker_id);
        true.into()
    }

    pub fn generate_combat_loot(defender_id: i64) -> Array {
        info!("🎁 生成實體 {} 的戰鬥戰利品", defender_id);
        let category = super::resolve_defender_category(defender_id);
        super::generate_combat_loot_for_category(category)
    }

    pub fn distribute_combat_loot(attacker_id: i64, _loot: Array) -> Dynamic {
        info!("🎁 分配戰鬥戰利品給實體 {}", attacker_id);
        true.into()
    }

    // 戰鬥統計和記錄
    pub fn get_combat_statistics(entity_id: i64) -> Array {
        info!("📊 獲取實體 {} 的戰鬥統計", entity_id);
        let mut stats = Array::new();
        stats.push(Dynamic::from("kills:100"));
        stats.push(Dynamic::from("deaths:10"));
        stats.push(Dynamic::from("damage_dealt:50000"));
        stats.push(Dynamic::from("damage_taken:10000"));
        stats.push(Dynamic::from("critical_hits:25"));
        stats
    }

    pub fn increment_combat_statistic(entity_id: i64, stat: &str, amount: i64) -> Dynamic {
        info!("📊 增加實體 {} 戰鬥統計 {} 為 {}", entity_id, stat, amount);
        true.into()
    }

    pub fn get_combat_history(entity_id: i64) -> Array {
        info!("📜 獲取實體 {} 的戰鬥歷史", entity_id);
        let mut history = Array::new();
        history.push(Dynamic::from("defeated_goblin"));
        history.push(Dynamic::from("defeated_orc"));
        history.push(Dynamic::from("defeated_dragon"));
        history
    }

    pub fn add_combat_record(entity_id: i64, record: &str) -> Dynamic {
        info!("📜 添加實體 {} 的戰鬥記錄: {}", entity_id, record);
        true.into()
    }

    // 戰鬥事件和腳本
    pub fn trigger_combat_event(combat_id: i64, event_type: &str, data: &str) -> Dynamic {
        info!("🎭 觸發戰鬥 {} 事件: {} - {}", combat_id, event_type, data);
        true.into()
    }

    pub fn subscribe_combat_event(event_type: &str, callback: &str) -> Dynamic {
        info!("🎭 訂閱戰鬥事件: {} -> {}", event_type, callback);
        true.into()
    }

    pub fn unsubscribe_combat_event(event_type: &str) -> Dynamic {
        info!("🎭 取消訂閱戰鬥事件: {}", event_type);
        true.into()
    }

    pub fn get_combat_script(combat_type: &str) -> Dynamic {
        info!("📜 獲取戰鬥類型 {} 的腳本", combat_type);
        "scripts/combat/boss_fight.rhai".into()
    }

    pub fn set_combat_script(combat_type: &str, script_path: &str) -> Dynamic {
        info!("📜 設置戰鬥類型 {} 的腳本為 {}", combat_type, script_path);
        true.into()
    }

    // 戰鬥隊伍和陣營
    pub fn is_same_faction(entity1_id: i64, entity2_id: i64) -> Dynamic {
        info!(
            "👥 檢查實體 {} 和實體 {} 是否同一陣營",
            entity1_id, entity2_id
        );
        false.into()
    }

    pub fn set_faction(entity_id: i64, faction: &str) -> Dynamic {
        info!("👥 設置實體 {} 的陣營為 {}", entity_id, faction);
        true.into()
    }

    pub fn get_faction(entity_id: i64) -> Dynamic {
        info!("👥 獲取實體 {} 的陣營", entity_id);
        "neutral".into()
    }

    pub fn can_attack_faction(attacker_faction: &str, defender_faction: &str) -> Dynamic {
        info!(
            "⚔️ 檢查陣營 {} 是否可以攻擊陣營 {}",
            attacker_faction, defender_faction
        );
        true.into()
    }

    pub fn set_faction_relation(faction1: &str, faction2: &str, relation: &str) -> Dynamic {
        info!(
            "🤝 設置陣營 {} 和 {} 的關係為 {}",
            faction1, faction2, relation
        );
        true.into()
    }

    pub fn get_faction_relation(faction1: &str, faction2: &str) -> Dynamic {
        info!("🤝 獲取陣營 {} 和 {} 的關係", faction1, faction2);
        "hostile".into()
    }

    // 戰鬥持久化和存檔
    pub fn save_combat_state(combat_id: i64) -> Dynamic {
        info!("💾 保存戰鬥 {} 狀態", combat_id);
        true.into()
    }

    pub fn load_combat_state(combat_id: i64) -> Dynamic {
        info!("📂 載入戰鬥 {} 狀態", combat_id);
        true.into()
    }

    pub fn delete_combat_state(combat_id: i64) -> Dynamic {
        info!("🗑️ 刪除戰鬥 {} 狀態", combat_id);
        true.into()
    }

    // 戰鬥查詢和搜索
    pub fn find_combats_by_participant(entity_id: i64) -> Array {
        info!("🔍 查找實體 {} 參與的戰鬥", entity_id);
        let mut combats = Array::new();
        combats.push(Dynamic::from(1001_i64));
        combats.push(Dynamic::from(1002_i64));
        combats
    }

    pub fn find_combats_by_faction(faction: &str) -> Array {
        info!("🔍 查找陣營 {} 的戰鬥", faction);
        let mut combats = Array::new();
        combats.push(Dynamic::from(2001_i64));
        combats.push(Dynamic::from(2002_i64));
        combats
    }

    pub fn find_combats_in_area(x: i64, y: i64, radius: i64) -> Array {
        info!("🔍 查找位置 ({}, {}) 半徑 {} 內的戰鬥", x, y, radius);
        let mut combats = Array::new();
        combats.push(Dynamic::from(3001_i64));
        combats.push(Dynamic::from(3002_i64));
        combats
    }

    pub fn get_active_combats() -> Array {
        info!("🔍 獲取所有活躍的戰鬥");
        let mut combats = Array::new();
        combats.push(Dynamic::from(4001_i64));
        combats.push(Dynamic::from(4002_i64));
        combats.push(Dynamic::from(4003_i64));
        combats
    }
}

/// 依識別標籤或名稱推斷刷怪點類別（規則對齊 `world_manager::classify_spawner_category`）。
fn classify_identifier(raw: &str) -> Option<SpawnerCategory> {
    let lower = raw.to_ascii_lowercase();
    if lower == "npc" || lower.ends_with("_npc") || lower.contains("_npc_") {
        return Some(SpawnerCategory::Npc);
    }
    if lower == "animal" || lower.ends_with("_animal") || lower.contains("_animal_") {
        return Some(SpawnerCategory::Animal);
    }
    if lower == "monster" || lower.ends_with("_monster") || lower.contains("_monster_") {
        return Some(SpawnerCategory::Monster);
    }
    None
}

fn classify_entity_category(tag: Option<&str>, name: &str) -> SpawnerCategory {
    tag.and_then(classify_identifier)
        .or_else(|| classify_identifier(name))
        .unwrap_or(SpawnerCategory::Monster)
}

fn resolve_defender_category(defender_id: i64) -> SpawnerCategory {
    if defender_id < 0 {
        return SpawnerCategory::Monster;
    }
    let Some(host) = crate::core::script_host_bridge::current_script_host() else {
        return SpawnerCategory::Monster;
    };
    let snap = host.snapshot();
    let Some(entity) = snap.get_entity(defender_id as u64) else {
        return SpawnerCategory::Monster;
    };
    classify_entity_category(entity.tag.as_deref(), &entity.name)
}

fn calculate_combat_rewards_for_category(category: SpawnerCategory) -> Array {
    let mut rewards = Array::new();
    rewards.push(Dynamic::from("experience:100"));
    match category {
        SpawnerCategory::Animal => {
            // 普通動物不掉落金幣，改給特性資源標籤（對應 skinning_shearing::ITEM_ID_LEATHER / ITEM_ID_RAW_MEAT）
            rewards.push(Dynamic::from("leather:1"));
            rewards.push(Dynamic::from("meat:1"));
        }
        SpawnerCategory::Monster | SpawnerCategory::Npc => {
            rewards.push(Dynamic::from("gold:50"));
            rewards.push(Dynamic::from("item:1001"));
        }
    }
    rewards
}

fn generate_combat_loot_for_category(category: SpawnerCategory) -> Array {
    let mut loot = Array::new();
    match category {
        SpawnerCategory::Animal => {
            // 動物掉落肉/皮毛/羽毛類資源標籤（對應 skinning_shearing::ITEM_ID_LEATHER=0x1081、ITEM_ID_RAW_MEAT=0x09F1 及 UO 羽毛 0x1BD1）
            loot.push(Dynamic::from("leather:1"));
            loot.push(Dynamic::from("feather:1"));
            loot.push(Dynamic::from("meat:1"));
        }
        SpawnerCategory::Monster | SpawnerCategory::Npc => {
            loot.push(Dynamic::from(2001_i64));
            loot.push(Dynamic::from(2002_i64));
            loot.push(Dynamic::from(2003_i64));
        }
    }
    loot
}

#[cfg(test)]
mod tests {
    use super::*;

    fn array_strings(arr: &[Dynamic]) -> Vec<String> {
        arr.iter().filter_map(|v| v.clone().into_string().ok()).collect()
    }

    #[test]
    fn animal_category_classification_matches_spawner_rules() {
        assert_eq!(
            classify_entity_category(Some("felucca_wilderness_ewto1m9telhd_animal"), "鹿"),
            SpawnerCategory::Animal
        );
        assert_eq!(
            classify_entity_category(Some("trammel_animal_01"), "鹿"),
            SpawnerCategory::Animal
        );
        assert_eq!(
            classify_entity_category(Some("felucca_dungeon_monster"), "Orc"),
            SpawnerCategory::Monster
        );
        assert_eq!(
            classify_entity_category(Some("britain_guard_npc"), "Guard"),
            SpawnerCategory::Npc
        );
        assert_eq!(
            classify_entity_category(None, "unknown"),
            SpawnerCategory::Monster
        );
    }

    #[test]
    fn animal_rewards_have_no_gold_and_loot_has_animal_resources() {
        let rewards = calculate_combat_rewards_for_category(SpawnerCategory::Animal);
        let reward_strs = array_strings(&rewards);
        assert!(
            !reward_strs.iter().any(|s| s.starts_with("gold:")),
            "Animal 不應包含金幣獎勵: {:?}",
            reward_strs
        );
        assert!(
            reward_strs.iter().any(|s| s == "leather:1" || s == "meat:1"),
            "Animal 應包含特性資源獎勵: {:?}",
            reward_strs
        );

        let loot = generate_combat_loot_for_category(SpawnerCategory::Animal);
        let loot_strs = array_strings(&loot);
        assert_eq!(loot_strs, vec!["leather:1", "feather:1", "meat:1"]);
    }

    #[test]
    fn monster_keeps_gold_and_standard_loot() {
        let rewards = calculate_combat_rewards_for_category(SpawnerCategory::Monster);
        let reward_strs = array_strings(&rewards);
        assert!(reward_strs.iter().any(|s| s == "gold:50"));
        assert!(reward_strs.iter().any(|s| s == "experience:100"));
        assert!(reward_strs.iter().any(|s| s == "item:1001"));

        let loot = generate_combat_loot_for_category(SpawnerCategory::Monster);
        let loot_ids: Vec<i64> = loot.iter().filter_map(|v| v.as_int().ok()).collect();
        assert_eq!(loot_ids, vec![2001, 2002, 2003]);
    }
}
