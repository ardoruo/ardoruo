use std::time::Duration;

use crate::core::ecs::systems::skill::*;

pub struct MiningSkill;

impl Default for MiningSkill {
    fn default() -> Self {
        Self::new()
    }
}

impl MiningSkill {
    pub fn new() -> Self {
        Self
    }

    pub fn calculate_mining_success(skill_value: f32, ore_quality: f32) -> f32 {
        let base_chance = skill_value / 100.0;
        let quality_modifier = ore_quality * 0.2;
        (base_chance - quality_modifier).max(0.1)
    }

    pub fn calculate_mining_yield(skill_value: f32) -> f32 {
        1.0 + (skill_value / 50.0)
    }

    pub fn calculate_mining_speed(skill_value: f32) -> f32 {
        1.0 + (skill_value / 80.0)
    }
}

pub struct LumberjackingSkill;

impl Default for LumberjackingSkill {
    fn default() -> Self {
        Self::new()
    }
}

impl LumberjackingSkill {
    pub fn new() -> Self {
        Self
    }

    pub fn calculate_lumberjacking_success(skill_value: f32, tree_type: f32) -> f32 {
        let base_chance = skill_value / 90.0;
        let tree_modifier = tree_type * 0.15;
        (base_chance - tree_modifier).max(0.15)
    }

    pub fn calculate_log_yield(skill_value: f32) -> f32 {
        1.0 + (skill_value / 40.0)
    }

    pub fn calculate_rare_log_chance(skill_value: f32) -> f32 {
        skill_value / 200.0
    }
}

pub struct FishingSkill;

impl Default for FishingSkill {
    fn default() -> Self {
        Self::new()
    }
}

impl FishingSkill {
    pub fn new() -> Self {
        Self
    }

    pub fn calculate_fishing_success(skill_value: f32, water_type: f32, weather: f32) -> f32 {
        let base_chance = skill_value / 80.0;
        let water_modifier = water_type * 0.1;
        let weather_modifier = weather * 0.15;
        (base_chance - water_modifier - weather_modifier).max(0.2)
    }

    pub fn calculate_fish_quality(skill_value: f32) -> f32 {
        skill_value / 100.0
    }

    pub fn calculate_treasure_chance(skill_value: f32) -> f32 {
        skill_value / 300.0
    }
}

pub struct BlacksmithingSkill;

impl Default for BlacksmithingSkill {
    fn default() -> Self {
        Self::new()
    }
}

impl BlacksmithingSkill {
    pub fn new() -> Self {
        Self
    }

    pub fn calculate_forging_success(skill_value: f32, item_difficulty: f32) -> f32 {
        let base_chance = skill_value / 120.0;
        let difficulty_modifier = item_difficulty * 0.25;
        (base_chance - difficulty_modifier).max(0.05)
    }

    pub fn calculate_item_quality(skill_value: f32) -> f32 {
        skill_value / 100.0
    }

    pub fn calculate_repair_chance(skill_value: f32, damage_amount: f32) -> f32 {
        let base_chance = skill_value / 150.0;
        let damage_penalty = damage_amount * 0.2;
        (base_chance - damage_penalty).max(0.1)
    }
}

pub struct TailoringSkill;

impl Default for TailoringSkill {
    fn default() -> Self {
        Self::new()
    }
}

impl TailoringSkill {
    pub fn new() -> Self {
        Self
    }

    pub fn calculate_sewing_success(skill_value: f32, material_quality: f32) -> f32 {
        let base_chance = skill_value / 110.0;
        let material_modifier = material_quality * 0.15;
        (base_chance - material_modifier).max(0.1)
    }

    pub fn calculate_clothing_quality(skill_value: f32) -> f32 {
        skill_value / 90.0
    }

    pub fn calculate_dyeing_success(skill_value: f32) -> f32 {
        0.7 + (skill_value / 200.0)
    }
}

pub struct AlchemySkill;

impl Default for AlchemySkill {
    fn default() -> Self {
        Self::new()
    }
}

impl AlchemySkill {
    pub fn new() -> Self {
        Self
    }

    pub fn calculate_potion_success(skill_value: f32, recipe_difficulty: f32) -> f32 {
        let base_chance = skill_value / 130.0;
        let difficulty_modifier = recipe_difficulty * 0.3;
        (base_chance - difficulty_modifier).max(0.05)
    }

    pub fn calculate_potion_power(skill_value: f32) -> f32 {
        1.0 + (skill_value / 80.0)
    }

    pub fn calculate_poison_chance(skill_value: f32) -> f32 {
        skill_value / 150.0
    }
}

pub struct CookingSkill;

impl Default for CookingSkill {
    fn default() -> Self {
        Self::new()
    }
}

impl CookingSkill {
    pub fn new() -> Self {
        Self
    }

    pub fn calculate_cooking_success(skill_value: f32, recipe_complexity: f32) -> f32 {
        let base_chance = skill_value / 100.0;
        let complexity_modifier = recipe_complexity * 0.2;
        (base_chance - complexity_modifier).max(0.2)
    }

    pub fn calculate_food_quality(skill_value: f32) -> f32 {
        skill_value / 80.0
    }

    pub fn calculate_buff_chance(skill_value: f32) -> f32 {
        skill_value / 200.0
    }
}

pub struct TinkeringSkill;

impl Default for TinkeringSkill {
    fn default() -> Self {
        Self::new()
    }
}

impl TinkeringSkill {
    pub fn new() -> Self {
        Self
    }

    pub fn calculate_tinkering_success(skill_value: f32, item_complexity: f32) -> f32 {
        let base_chance = skill_value / 140.0;
        let complexity_modifier = item_complexity * 0.35;
        (base_chance - complexity_modifier).max(0.05)
    }

    pub fn calculate_trap_effectiveness(skill_value: f32) -> f32 {
        1.0 + (skill_value / 100.0)
    }

    pub fn calculate_lockpicking_chance(skill_value: f32, lock_difficulty: f32) -> f32 {
        let base_chance = skill_value / 160.0;
        let difficulty_modifier = lock_difficulty * 0.4;
        (base_chance - difficulty_modifier).max(0.05)
    }
}

pub struct CarpentrySkill;

impl Default for CarpentrySkill {
    fn default() -> Self {
        Self::new()
    }
}

impl CarpentrySkill {
    pub fn new() -> Self {
        Self
    }

    pub fn calculate_carpentry_success(skill_value: f32, project_size: f32) -> f32 {
        let base_chance = skill_value / 120.0;
        let size_modifier = project_size * 0.25;
        (base_chance - size_modifier).max(0.1)
    }

    pub fn calculate_furniture_quality(skill_value: f32) -> f32 {
        skill_value / 90.0
    }

    pub fn calculate_boat_building_chance(skill_value: f32) -> f32 {
        skill_value / 180.0
    }
}

pub struct ActiveCraftingSkill {
    pub skill_id: SkillId,
    pub name: String,
    pub mana_cost: u16,
    pub stamina_cost: u16,
    pub cooldown: Duration,
    pub cast_time: Duration,
    pub range: f32,
    pub effect: SkillEffect,
    pub required_tools: Vec<u16>,
    pub required_materials: Vec<(u16, u32)>,
}

impl ActiveCraftingSkill {
    pub fn mine_ore() -> Self {
        Self {
            skill_id: SkillId::Mining,
            name: "Mine Ore".to_string(),
            mana_cost: 0,
            stamina_cost: 25,
            cooldown: Duration::from_secs(5),
            cast_time: Duration::from_secs(3),
            range: 1.0,
            effect: SkillEffect::Custom { effect_id: 301 },
            required_tools: vec![1001],
            required_materials: vec![],
        }
    }

    pub fn chop_tree() -> Self {
        Self {
            skill_id: SkillId::Lumberjacking,
            name: "Chop Tree".to_string(),
            mana_cost: 0,
            stamina_cost: 20,
            cooldown: Duration::from_secs(4),
            cast_time: Duration::from_secs(2),
            range: 1.0,
            effect: SkillEffect::Custom { effect_id: 302 },
            required_tools: vec![1002],
            required_materials: vec![],
        }
    }

    pub fn fish() -> Self {
        Self {
            skill_id: SkillId::Fishing,
            name: "Fish".to_string(),
            mana_cost: 0,
            stamina_cost: 15,
            cooldown: Duration::from_secs(6),
            cast_time: Duration::from_secs(4),
            range: 2.0,
            effect: SkillEffect::Custom { effect_id: 303 },
            required_tools: vec![1003],
            required_materials: vec![(2001, 1)],
        }
    }

    pub fn forge_sword() -> Self {
        Self {
            skill_id: SkillId::Blacksmithing,
            name: "Forge Sword".to_string(),
            mana_cost: 0,
            stamina_cost: 40,
            cooldown: Duration::from_secs(30),
            cast_time: Duration::from_secs(10),
            range: 0.0,
            effect: SkillEffect::Custom { effect_id: 304 },
            required_tools: vec![1004, 1005],
            required_materials: vec![(3001, 10), (3002, 2)],
        }
    }

    pub fn sew_cloak() -> Self {
        Self {
            skill_id: SkillId::Tailoring,
            name: "Sew Cloak".to_string(),
            mana_cost: 0,
            stamina_cost: 30,
            cooldown: Duration::from_secs(20),
            cast_time: Duration::from_secs(8),
            range: 0.0,
            effect: SkillEffect::Custom { effect_id: 305 },
            required_tools: vec![1006],
            required_materials: vec![(4001, 5), (4002, 1)],
        }
    }

    pub fn brew_healing_potion() -> Self {
        Self {
            skill_id: SkillId::Alchemy,
            name: "Brew Healing Potion".to_string(),
            mana_cost: 10,
            stamina_cost: 20,
            cooldown: Duration::from_secs(15),
            cast_time: Duration::from_secs(5),
            range: 0.0,
            effect: SkillEffect::Custom { effect_id: 306 },
            required_tools: vec![1007],
            required_materials: vec![(5001, 2), (5002, 1), (5003, 1)],
        }
    }

    pub fn cook_meal() -> Self {
        Self {
            skill_id: SkillId::Cooking,
            name: "Cook Meal".to_string(),
            mana_cost: 0,
            stamina_cost: 25,
            cooldown: Duration::from_secs(10),
            cast_time: Duration::from_secs(6),
            range: 0.0,
            effect: SkillEffect::Custom { effect_id: 307 },
            required_tools: vec![1008],
            required_materials: vec![(6001, 2), (6002, 1), (6003, 1)],
        }
    }

    pub fn craft_lockpick() -> Self {
        Self {
            skill_id: SkillId::Tinkering,
            name: "Craft Lockpick".to_string(),
            mana_cost: 0,
            stamina_cost: 35,
            cooldown: Duration::from_secs(25),
            cast_time: Duration::from_secs(7),
            range: 0.0,
            effect: SkillEffect::Custom { effect_id: 308 },
            required_tools: vec![1009],
            required_materials: vec![(7001, 3), (7002, 1)],
        }
    }

    pub fn build_chair() -> Self {
        Self {
            skill_id: SkillId::Carpentry,
            name: "Build Chair".to_string(),
            mana_cost: 0,
            stamina_cost: 45,
            cooldown: Duration::from_secs(40),
            cast_time: Duration::from_secs(12),
            range: 0.0,
            effect: SkillEffect::Custom { effect_id: 309 },
            required_tools: vec![1010, 1011],
            required_materials: vec![(8001, 8), (8002, 2), (8003, 1)],
        }
    }
}

pub fn create_crafting_skill_executors() -> Vec<ActiveCraftingSkill> {
    vec![
        ActiveCraftingSkill::mine_ore(),
        ActiveCraftingSkill::chop_tree(),
        ActiveCraftingSkill::fish(),
        ActiveCraftingSkill::forge_sword(),
        ActiveCraftingSkill::sew_cloak(),
        ActiveCraftingSkill::brew_healing_potion(),
        ActiveCraftingSkill::cook_meal(),
        ActiveCraftingSkill::craft_lockpick(),
        ActiveCraftingSkill::build_chair(),
    ]
}
