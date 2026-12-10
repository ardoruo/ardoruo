//! 地形類型定義
//!
//! 定義遊戲中的地形類型及其對移動的影響。

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

use super::SpecialMovement;

/// 地形類型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TerrainType {
    /// 草地 - 基礎地形，正常移動速度
    Grassland,
    /// 森林 - 移動速度降低
    Forest,
    /// 山脈 - 移動速度大幅降低
    Mountain,
    /// 沼澤 - 移動速度極低，可能陷入
    Swamp,
    /// 水域 - 需要游泳，移動速度低
    Water,
    /// 道路 - 移動速度提升
    Road,
    /// 沙漠 - 移動速度降低，體力消耗增加
    Desert,
    /// 雪地 - 移動速度降低，可能滑倒
    Snow,
    /// 城市 - 正常移動速度
    City,
    /// 橋樑 - 正常移動速度
    Bridge,
    /// 洞穴 - 移動速度降低
    Cave,
    /// 特殊地形 - 自定義效果
    Custom(u16),
}

impl TerrainType {
    /// 獲取地形的移動速度乘數
    pub fn speed_multiplier(&self) -> f32 {
        match self {
            TerrainType::Grassland => 1.0,
            TerrainType::Forest => 0.8,
            TerrainType::Mountain => 0.6,
            TerrainType::Swamp => 0.4,
            TerrainType::Water => 0.5,
            TerrainType::Road => 1.2,
            TerrainType::Desert => 0.7,
            TerrainType::Snow => 0.6,
            TerrainType::City => 1.0,
            TerrainType::Bridge => 1.0,
            TerrainType::Cave => 0.8,
            TerrainType::Custom(_) => 1.0,
        }
    }

    /// 獲取地形的體力消耗乘數
    pub fn stamina_cost_multiplier(&self) -> f32 {
        match self {
            TerrainType::Grassland => 1.0,
            TerrainType::Forest => 1.2,
            TerrainType::Mountain => 1.5,
            TerrainType::Swamp => 2.0,
            TerrainType::Water => 1.8,
            TerrainType::Road => 0.8,
            TerrainType::Desert => 1.4,
            TerrainType::Snow => 1.3,
            TerrainType::City => 1.0,
            TerrainType::Bridge => 1.0,
            TerrainType::Cave => 1.1,
            TerrainType::Custom(_) => 1.0,
        }
    }

    /// 檢查是否可以行走
    pub fn can_walk(&self) -> bool {
        match self {
            TerrainType::Water => false,
            _ => true,
        }
    }

    /// 檢查是否可以游泳
    pub fn can_swim(&self) -> bool {
        match self {
            TerrainType::Water => true,
            _ => false,
        }
    }

    /// 檢查是否可以飛行
    pub fn can_fly(&self) -> bool {
        true // 大多數地形都可以飛行
    }

    /// 獲取地形名稱
    pub fn name(&self) -> &'static str {
        match self {
            TerrainType::Grassland => "草地",
            TerrainType::Forest => "森林",
            TerrainType::Mountain => "山脈",
            TerrainType::Swamp => "沼澤",
            TerrainType::Water => "水域",
            TerrainType::Road => "道路",
            TerrainType::Desert => "沙漠",
            TerrainType::Snow => "雪地",
            TerrainType::City => "城市",
            TerrainType::Bridge => "橋樑",
            TerrainType::Cave => "洞穴",
            TerrainType::Custom(_id) => "自定義地形",
        }
    }

    /// 獲取地形描述
    pub fn description(&self) -> &'static str {
        match self {
            TerrainType::Grassland => "平坦的草地，適合行走。",
            TerrainType::Forest => "茂密的森林，移動速度降低。",
            TerrainType::Mountain => "陡峭的山脈，移動困難。",
            TerrainType::Swamp => "泥濘的沼澤，移動極其困難。",
            TerrainType::Water => "水域，需要游泳才能通過。",
            TerrainType::Road => "平坦的道路，移動速度提升。",
            TerrainType::Desert => "炎熱的沙漠，體力消耗增加。",
            TerrainType::Snow => "積雪的區域，容易滑倒。",
            TerrainType::City => "城市街道，正常移動速度。",
            TerrainType::Bridge => "橋樑，正常移動速度。",
            TerrainType::Cave => "黑暗的洞穴，移動速度降低。",
            TerrainType::Custom(_) => "自定義地形。",
        }
    }

    /// 檢查地形是否可通行
    pub fn is_passable(&self) -> bool {
        match self {
            TerrainType::Water => false, // 水域需要游泳
            _ => true,
        }
    }

    /// 獲取需要的特殊移動類型
    pub fn requires_special_movement(&self) -> Option<SpecialMovement> {
        match self {
            TerrainType::Water => Some(SpecialMovement::Swimming),
            _ => None,
        }
    }
}

/// 地形效果配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TerrainEffect {
    /// 移動速度乘數 (0.0-2.0)
    pub speed_multiplier: f32,
    /// 體力消耗乘數 (0.0-5.0)
    pub stamina_cost_multiplier: f32,
    /// 是否可以行走
    pub can_walk: bool,
    /// 是否可以游泳
    pub can_swim: bool,
    /// 是否可以飛行
    pub can_fly: bool,
    /// 特殊效果ID
    pub special_effect_id: Option<u16>,
    /// 視覺效果ID
    pub visual_effect_id: Option<u16>,
    /// 音效ID
    pub sound_effect_id: Option<u16>,
}

impl Default for TerrainEffect {
    fn default() -> Self {
        Self {
            speed_multiplier: 1.0,
            stamina_cost_multiplier: 1.0,
            can_walk: true,
            can_swim: false,
            can_fly: true,
            special_effect_id: None,
            visual_effect_id: None,
            sound_effect_id: None,
        }
    }
}

impl TerrainEffect {
    /// 從地形類型創建效果
    pub fn from_terrain_type(terrain_type: TerrainType) -> Self {
        Self {
            speed_multiplier: terrain_type.speed_multiplier(),
            stamina_cost_multiplier: terrain_type.stamina_cost_multiplier(),
            can_walk: terrain_type.can_walk(),
            can_swim: terrain_type.can_swim(),
            can_fly: terrain_type.can_fly(),
            special_effect_id: None,
            visual_effect_id: None,
            sound_effect_id: None,
        }
    }

    /// 檢查是否可以通過
    pub fn can_pass(&self, movement_type: MovementType) -> bool {
        match movement_type {
            MovementType::Walk => self.can_walk,
            MovementType::Swim => self.can_swim,
            MovementType::Fly => self.can_fly,
            MovementType::Teleport => true,
        }
    }
}

/// 移動類型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MovementType {
    /// 行走
    Walk,
    /// 游泳
    Swim,
    /// 飛行
    Fly,
    /// 傳送
    Teleport,
}

/// 地形配置管理器
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TerrainConfig {
    /// 地形效果映射
    pub terrain_effects: HashMap<TerrainType, TerrainEffect>,
    /// 默認地形效果
    pub default_effect: TerrainEffect,
}

impl Default for TerrainConfig {
    fn default() -> Self {
        let mut terrain_effects = HashMap::new();

        // 添加所有標準地形的效果
        for terrain_type in [
            TerrainType::Grassland,
            TerrainType::Forest,
            TerrainType::Mountain,
            TerrainType::Swamp,
            TerrainType::Water,
            TerrainType::Road,
            TerrainType::Desert,
            TerrainType::Snow,
            TerrainType::City,
            TerrainType::Bridge,
            TerrainType::Cave,
        ] {
            terrain_effects.insert(terrain_type, TerrainEffect::from_terrain_type(terrain_type));
        }

        Self {
            terrain_effects,
            default_effect: TerrainEffect::default(),
        }
    }
}

impl TerrainConfig {
    /// 獲取地形效果
    pub fn get_effect(&self, terrain_type: TerrainType) -> &TerrainEffect {
        self.terrain_effects
            .get(&terrain_type)
            .unwrap_or(&self.default_effect)
    }

    /// 設置地形效果
    pub fn set_effect(&mut self, terrain_type: TerrainType, effect: TerrainEffect) {
        self.terrain_effects.insert(terrain_type, effect);
    }

    /// 移除地形效果
    pub fn remove_effect(&mut self, terrain_type: TerrainType) {
        self.terrain_effects.remove(&terrain_type);
    }

    /// 加載配置從文件
    pub fn load_from_file(path: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let content = std::fs::read_to_string(path)?;
        let config: TerrainConfig = serde_json::from_str(&content)?;
        Ok(config)
    }

    /// 保存配置到文件
    pub fn save_to_file(&self, path: &str) -> Result<(), Box<dyn std::error::Error>> {
        let content = serde_json::to_string_pretty(self)?;
        std::fs::write(path, content)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_terrain_type_speed_multiplier() {
        assert_eq!(TerrainType::Grassland.speed_multiplier(), 1.0);
        assert_eq!(TerrainType::Forest.speed_multiplier(), 0.8);
        assert_eq!(TerrainType::Road.speed_multiplier(), 1.2);
        assert_eq!(TerrainType::Water.speed_multiplier(), 0.5);
    }

    #[test]
    fn test_terrain_type_stamina_cost() {
        assert_eq!(TerrainType::Grassland.stamina_cost_multiplier(), 1.0);
        assert_eq!(TerrainType::Mountain.stamina_cost_multiplier(), 1.5);
        assert_eq!(TerrainType::Swamp.stamina_cost_multiplier(), 2.0);
        assert_eq!(TerrainType::Road.stamina_cost_multiplier(), 0.8);
    }

    #[test]
    fn test_terrain_type_can_walk() {
        assert!(TerrainType::Grassland.can_walk());
        assert!(TerrainType::Road.can_walk());
        assert!(!TerrainType::Water.can_walk());
    }

    #[test]
    fn test_terrain_type_can_swim() {
        assert!(TerrainType::Water.can_swim());
        assert!(!TerrainType::Grassland.can_swim());
    }

    #[test]
    fn test_terrain_effect_from_type() {
        let effect = TerrainEffect::from_terrain_type(TerrainType::Road);
        assert_eq!(effect.speed_multiplier, 1.2);
        assert_eq!(effect.stamina_cost_multiplier, 0.8);
        assert!(effect.can_walk);
        assert!(!effect.can_swim);
        assert!(effect.can_fly);
    }

    #[test]
    fn test_terrain_effect_can_pass() {
        let effect = TerrainEffect::from_terrain_type(TerrainType::Grassland);
        assert!(effect.can_pass(MovementType::Walk));
        assert!(!effect.can_pass(MovementType::Swim));
        assert!(effect.can_pass(MovementType::Fly));
        assert!(effect.can_pass(MovementType::Teleport));
    }

    #[test]
    fn test_terrain_config_default() {
        let config = TerrainConfig::default();
        assert!(config.terrain_effects.contains_key(&TerrainType::Grassland));
        assert!(config.terrain_effects.contains_key(&TerrainType::Road));
        assert!(config.terrain_effects.contains_key(&TerrainType::Water));
    }

    #[test]
    fn test_terrain_config_get_effect() {
        let config = TerrainConfig::default();
        let effect = config.get_effect(TerrainType::Road);
        assert_eq!(effect.speed_multiplier, 1.2);

        let custom_terrain = TerrainType::Custom(999);
        let default_effect = config.get_effect(custom_terrain);
        assert_eq!(default_effect.speed_multiplier, 1.0);
    }
}
