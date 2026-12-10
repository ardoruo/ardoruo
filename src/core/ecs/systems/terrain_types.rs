//! 地形類型定義
//!
//! 定義遊戲中的地形類型及其對移動的影響。

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// 地形類型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TerrainType {
    /// 草地 - 基礎地形，100% 移動速度
    Grassland,
    /// 森林 - 樹木較多，80% 移動速度
    Forest,
    /// 山脈 - 陡峭地形，60% 移動速度
    Mountain,
    /// 沼澤 - 濕軟地形，50% 移動速度
    Swamp,
    /// 水域 - 需要游泳，30% 移動速度
    Water,
    /// 道路 - 平坦道路，120% 移動速度
    Road,
    /// 沙漠 - 鬆軟沙地，70% 移動速度
    Desert,
    /// 雪地 - 寒冷地形，65% 移動速度
    Snow,
    /// 岩石 - 堅硬地形，90% 移動速度
    Rock,
    /// 建築物內部 - 室內地形，100% 移動速度
    Indoor,
    /// 洞穴 - 黑暗地形，85% 移動速度
    Cave,
    /// 橋樑 - 特殊地形，110% 移動速度
    Bridge,
}

impl TerrainType {
    /// 獲取地形的移動速度倍率
    pub fn speed_multiplier(&self) -> f32 {
        match self {
            TerrainType::Grassland => 1.0,
            TerrainType::Forest => 0.8,
            TerrainType::Mountain => 0.6,
            TerrainType::Swamp => 0.5,
            TerrainType::Water => 0.3,
            TerrainType::Road => 1.2,
            TerrainType::Desert => 0.7,
            TerrainType::Snow => 0.65,
            TerrainType::Rock => 0.9,
            TerrainType::Indoor => 1.0,
            TerrainType::Cave => 0.85,
            TerrainType::Bridge => 1.1,
        }
    }

    /// 檢查地形是否可通行
    pub fn is_passable(&self) -> bool {
        match self {
            TerrainType::Water => false, // 水域需要特殊能力才能通行
            _ => true,
        }
    }

    /// 檢查是否需要特殊移動能力
    pub fn requires_special_movement(&self) -> Option<SpecialMovement> {
        match self {
            TerrainType::Water => Some(SpecialMovement::Swimming),
            _ => None,
        }
    }

    /// 獲取地形對體力的影響倍率
    pub fn stamina_multiplier(&self) -> f32 {
        match self {
            TerrainType::Grassland => 1.0,
            TerrainType::Forest => 1.2,
            TerrainType::Mountain => 1.5,
            TerrainType::Swamp => 1.8,
            TerrainType::Water => 2.0,
            TerrainType::Road => 0.8,
            TerrainType::Desert => 1.3,
            TerrainType::Snow => 1.4,
            TerrainType::Rock => 1.1,
            TerrainType::Indoor => 1.0,
            TerrainType::Cave => 1.2,
            TerrainType::Bridge => 0.9,
        }
    }

    /// 獲取地形對視野的影響
    pub fn visibility_multiplier(&self) -> f32 {
        match self {
            TerrainType::Forest => 0.6,
            TerrainType::Mountain => 0.8,
            TerrainType::Swamp => 0.7,
            TerrainType::Cave => 0.4,
            TerrainType::Indoor => 0.9,
            _ => 1.0,
        }
    }

    /// 獲取地形描述
    pub fn description(&self) -> &'static str {
        match self {
            TerrainType::Grassland => "平坦的草地，適合快速移動",
            TerrainType::Forest => "茂密的森林，移動速度較慢",
            TerrainType::Mountain => "陡峭的山脈，移動困難",
            TerrainType::Swamp => "濕軟的沼澤，移動非常緩慢",
            TerrainType::Water => "水域，需要游泳能力",
            TerrainType::Road => "平坦的道路，移動速度最快",
            TerrainType::Desert => "鬆軟的沙漠，移動較慢",
            TerrainType::Snow => "積雪的地面，移動困難",
            TerrainType::Rock => "堅硬的岩石地面",
            TerrainType::Indoor => "建築物內部",
            TerrainType::Cave => "黑暗的洞穴",
            TerrainType::Bridge => "橋樑，移動順暢",
        }
    }

    /// 從字符串創建地形類型
    pub fn from_str(s: &str) -> Option<Self> {
        match s.to_lowercase().as_str() {
            "grassland" | "grass" => Some(TerrainType::Grassland),
            "forest" | "woods" => Some(TerrainType::Forest),
            "mountain" | "hill" => Some(TerrainType::Mountain),
            "swamp" | "marsh" => Some(TerrainType::Swamp),
            "water" | "lake" | "river" => Some(TerrainType::Water),
            "road" | "path" => Some(TerrainType::Road),
            "desert" | "sand" => Some(TerrainType::Desert),
            "snow" | "ice" => Some(TerrainType::Snow),
            "rock" | "stone" => Some(TerrainType::Rock),
            "indoor" | "building" => Some(TerrainType::Indoor),
            "cave" | "tunnel" => Some(TerrainType::Cave),
            "bridge" => Some(TerrainType::Bridge),
            _ => None,
        }
    }

    /// 獲取所有地形類型
    pub fn all_types() -> Vec<Self> {
        vec![
            TerrainType::Grassland,
            TerrainType::Forest,
            TerrainType::Mountain,
            TerrainType::Swamp,
            TerrainType::Water,
            TerrainType::Road,
            TerrainType::Desert,
            TerrainType::Snow,
            TerrainType::Rock,
            TerrainType::Indoor,
            TerrainType::Cave,
            TerrainType::Bridge,
        ]
    }
}

/// 特殊移動能力
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SpecialMovement {
    /// 游泳能力
    Swimming,
    /// 飛行能力
    Flying,
    /// 攀爬能力
    Climbing,
    /// 潛行能力
    Stealth,
}

/// 地形效果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TerrainEffect {
    /// 移動速度倍率 (0.0-2.0)
    pub speed_multiplier: f32,
    /// 體力消耗倍率 (0.0-3.0)
    pub stamina_multiplier: f32,
    /// 是否可通行
    pub is_passable: bool,
    /// 需要的特殊移動能力
    pub required_movement: Option<SpecialMovement>,
    /// 視野影響倍率 (0.0-1.0)
    pub visibility_multiplier: f32,
    /// 是否會觸發特殊效果
    pub triggers_effect: bool,
    /// 效果類型 (如果有)
    pub effect_type: Option<TerrainEffectType>,
}

impl TerrainEffect {
    /// 創建默認地形效果
    pub fn default_for(terrain: TerrainType) -> Self {
        Self {
            speed_multiplier: terrain.speed_multiplier(),
            stamina_multiplier: terrain.stamina_multiplier(),
            is_passable: terrain.is_passable(),
            required_movement: terrain.requires_special_movement(),
            visibility_multiplier: terrain.visibility_multiplier(),
            triggers_effect: false,
            effect_type: None,
        }
    }

    /// 檢查實體是否可以在此地形上移動
    pub fn can_move(&self, has_special_movement: &[SpecialMovement]) -> bool {
        if !self.is_passable {
            return false;
        }

        if let Some(required) = &self.required_movement {
            has_special_movement.contains(required)
        } else {
            true
        }
    }

    /// 計算移動成本
    pub fn movement_cost(&self, base_cost: f32) -> f32 {
        base_cost * self.speed_multiplier.reciprocal()
    }

    /// 計算體力消耗
    pub fn stamina_cost(&self, base_stamina: f32) -> f32 {
        base_stamina * self.stamina_multiplier
    }
}

/// 地形效果類型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TerrainEffectType {
    /// 中毒效果
    Poison,
    /// 緩速效果
    Slow,
    /// 傷害效果
    Damage,
    /// 治療效果
    Heal,
    /// 增益效果
    Buff,
    /// 減益效果
    Debuff,
}

/// 地形效果觸發器
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TerrainEffectTrigger {
    /// 效果類型
    pub effect_type: TerrainEffectType,
    /// 觸發機率 (0.0-1.0)
    pub chance: f32,
    /// 效果強度
    pub intensity: f32,
    /// 持續時間 (秒)
    pub duration: f32,
    /// 是否可疊加
    pub stackable: bool,
}

impl TerrainEffectTrigger {
    /// 檢查是否觸發效果
    pub fn should_trigger(&self) -> bool {
        rand::random::<f32>() < self.chance
    }
}

/// 地形配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TerrainConfig {
    /// 地形類型
    pub terrain_type: TerrainType,
    /// 地形效果
    pub effect: TerrainEffect,
    /// 效果觸發器列表
    pub effect_triggers: Vec<TerrainEffectTrigger>,
    /// 是否可修改
    pub modifiable: bool,
    /// 是否會隨時間變化
    pub dynamic: bool,
}

impl TerrainConfig {
    /// 創建默認地形配置
    pub fn default_for(terrain: TerrainType) -> Self {
        Self {
            terrain_type: terrain,
            effect: TerrainEffect::default_for(terrain),
            effect_triggers: Vec::new(),
            modifiable: true,
            dynamic: false,
        }
    }

    /// 添加效果觸發器
    pub fn add_effect_trigger(&mut self, trigger: TerrainEffectTrigger) {
        self.effect_triggers.push(trigger);
    }

    /// 檢查並觸發效果
    pub fn check_effects(&self) -> Vec<TerrainEffectTrigger> {
        self.effect_triggers
            .iter()
            .filter(|trigger| trigger.should_trigger())
            .cloned()
            .collect()
    }
}

/// 地形數據庫
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TerrainDatabase {
    /// 地形配置映射
    pub configs: HashMap<TerrainType, TerrainConfig>,
}

impl TerrainDatabase {
    /// 創建默認地形數據庫
    pub fn new() -> Self {
        let mut configs = HashMap::new();

        for terrain in TerrainType::all_types() {
            configs.insert(terrain, TerrainConfig::default_for(terrain));
        }

        Self { configs }
    }

    /// 獲取地形配置
    pub fn get_config(&self, terrain: TerrainType) -> Option<&TerrainConfig> {
        self.configs.get(&terrain)
    }

    /// 獲取地形配置（可變引用）
    pub fn get_config_mut(&mut self, terrain: TerrainType) -> Option<&mut TerrainConfig> {
        self.configs.get_mut(&terrain)
    }

    /// 更新地形配置
    pub fn update_config(&mut self, terrain: TerrainType, config: TerrainConfig) {
        self.configs.insert(terrain, config);
    }

    /// 獲取地形效果
    pub fn get_effect(&self, terrain: TerrainType) -> Option<&TerrainEffect> {
        self.get_config(terrain).map(|config| &config.effect)
    }

    /// 檢查地形是否可通行
    pub fn is_passable(&self, terrain: TerrainType, abilities: &[SpecialMovement]) -> bool {
        if let Some(effect) = self.get_effect(terrain) {
            effect.can_move(abilities)
        } else {
            terrain.is_passable()
        }
    }

    /// 獲取移動速度倍率
    pub fn get_speed_multiplier(&self, terrain: TerrainType) -> f32 {
        self.get_effect(terrain)
            .map(|effect| effect.speed_multiplier)
            .unwrap_or_else(|| terrain.speed_multiplier())
    }

    /// 獲取體力消耗倍率
    pub fn get_stamina_multiplier(&self, terrain: TerrainType) -> f32 {
        self.get_effect(terrain)
            .map(|effect| effect.stamina_multiplier)
            .unwrap_or_else(|| terrain.stamina_multiplier())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_terrain_speed_multipliers() {
        assert_eq!(TerrainType::Road.speed_multiplier(), 1.2);
        assert_eq!(TerrainType::Grassland.speed_multiplier(), 1.0);
        assert_eq!(TerrainType::Forest.speed_multiplier(), 0.8);
        assert_eq!(TerrainType::Mountain.speed_multiplier(), 0.6);
        assert_eq!(TerrainType::Water.speed_multiplier(), 0.3);
    }

    #[test]
    fn test_terrain_passable() {
        assert!(TerrainType::Grassland.is_passable());
        assert!(!TerrainType::Water.is_passable());
    }

    #[test]
    fn test_terrain_requires_special_movement() {
        assert_eq!(
            TerrainType::Water.requires_special_movement(),
            Some(SpecialMovement::Swimming)
        );
        assert_eq!(TerrainType::Grassland.requires_special_movement(), None);
    }

    #[test]
    fn test_terrain_effect_can_move() {
        let effect = TerrainEffect::default_for(TerrainType::Water);
        assert!(!effect.can_move(&[]));
        assert!(effect.can_move(&[SpecialMovement::Swimming]));

        let effect = TerrainEffect::default_for(TerrainType::Grassland);
        assert!(effect.can_move(&[]));
    }

    #[test]
    fn test_terrain_database() {
        let db = TerrainDatabase::new();

        assert!(db.get_config(TerrainType::Grassland).is_some());
        assert!(db.get_config(TerrainType::Road).is_some());

        assert_eq!(db.get_speed_multiplier(TerrainType::Road), 1.2);
        assert_eq!(db.get_speed_multiplier(TerrainType::Grassland), 1.0);
    }

    #[test]
    fn test_terrain_from_str() {
        assert_eq!(TerrainType::from_str("grass"), Some(TerrainType::Grassland));
        assert_eq!(TerrainType::from_str("FOREST"), Some(TerrainType::Forest));
        assert_eq!(TerrainType::from_str("water"), Some(TerrainType::Water));
        assert_eq!(TerrainType::from_str("unknown"), None);
    }

    #[test]
    fn test_terrain_effect_trigger() {
        let trigger = TerrainEffectTrigger {
            effect_type: TerrainEffectType::Poison,
            chance: 0.5,
            intensity: 10.0,
            duration: 30.0,
            stackable: false,
        };

        // 測試機率觸發（隨機測試，運行多次）
        let mut triggered = false;
        for _ in 0..1000 {
            if trigger.should_trigger() {
                triggered = true;
                break;
            }
        }
        assert!(triggered); // 應該至少觸發一次
    }
}
