//! LightGBM 固定維度特徵抽取器（`AI-04a`）：純函式，不觸碰 `World`、不做 I/O。
//!
//! 本模組將呼叫端自 ECS 解析出的狀態快照 [`FeatureInput`] 轉為固定長度
//! `[f32; FEATURE_COUNT]`，維度與順序皆由 [`FEATURE_NAMES`] 與 `IDX_*` 常數鎖定。
//! 任何 NaN／Inf／除零一律安全歸零或鉗制，確保輸出永遠是有限值且落在
//! `[-1.0, 1.0]` 之內，供原生 LightGBM `.txt` 模型穩定推論。
//!
//! 特徵順序（共 [`FEATURE_COUNT`] 維）：
//! 1. 自身：HP／MP／耐力比例（3）
//! 2. 武器類型 one-hot（[`WeaponType`] 全 10 種）
//! 3. 技能冷卻：全域主動技能剩餘比例、魔法冷卻剩餘比例（2）
//! 4. 環境：最近敵距、是否有敵、威脅數、最近玩家距、是否有玩家（5）
//! 5. 社交：附近語音、對最近玩家好感度（2）
//! 6. 人格四維：攻擊／好奇／社交／謹慎（4）
//! 7. [`GoalKind`] one-hot（9）
//!
//! `[待確認規格]`：距離與威脅數的正規化上限（[`FEATURE_MAX_DISTANCE_TILES`]、
//! [`FEATURE_MAX_THREATS`]）尚未定案，暫採可調常數；無目標時距離填最大正規化值
//! 並以 presence 旗標為 0 區分「無目標」與「目標在最大距離」。

use super::ai_components::{GoalKind, PersonalityParams, RELATION_MAX, RELATION_MIN};
use super::combat::CombatStats;
use super::item::WeaponType;

/// 特徵向量固定維度。
pub const FEATURE_COUNT: usize = 35;

/// 距離特徵正規化上限（格），`[待確認規格]`。
pub const FEATURE_MAX_DISTANCE_TILES: f32 = 32.0;
/// 威脅數特徵正規化上限，`[待確認規格]`。
pub const FEATURE_MAX_THREATS: f32 = 16.0;

/// 自身 HP 比例索引。
pub const IDX_HP_RATIO: usize = 0;
/// 自身 Mana 比例索引。
pub const IDX_MANA_RATIO: usize = 1;
/// 自身 Stamina 比例索引。
pub const IDX_STAMINA_RATIO: usize = 2;
/// 武器 one-hot 區塊起始索引。
pub const IDX_WEAPON_BASE: usize = 3;
/// 全域主動技能冷卻剩餘比例索引。
pub const IDX_GLOBAL_SKILL_COOLDOWN: usize = 13;
/// 魔法冷卻剩餘比例索引。
pub const IDX_SPELL_COOLDOWN: usize = 14;
/// 最近敵距（正規化）索引。
pub const IDX_NEAREST_ENEMY_DISTANCE: usize = 15;
/// 是否有敵索引。
pub const IDX_ENEMY_PRESENT: usize = 16;
/// 威脅數（正規化）索引。
pub const IDX_THREAT_COUNT: usize = 17;
/// 最近玩家距（正規化）索引。
pub const IDX_NEAREST_PLAYER_DISTANCE: usize = 18;
/// 是否有玩家索引。
pub const IDX_PLAYER_PRESENT: usize = 19;
/// 附近語音索引。
pub const IDX_NEARBY_SPEECH: usize = 20;
/// 好感度索引。
pub const IDX_RELATION: usize = 21;
/// 人格四維區塊起始索引。
pub const IDX_PERSONALITY_BASE: usize = 22;
/// `GoalKind` one-hot 區塊起始索引。
pub const IDX_GOAL_BASE: usize = 26;

/// 武器類型數量（對齊 [`WeaponType`] 全變體）。
pub const WEAPON_TYPE_COUNT: usize = 10;
/// `GoalKind` 變體數量。
pub const GOAL_KIND_COUNT: usize = 9;

/// 固定順序的特徵名稱，供 LightGBM 模型訓練／推論欄位對齊與除錯。
pub const FEATURE_NAMES: [&str; FEATURE_COUNT] = [
    "hp_ratio",
    "mana_ratio",
    "stamina_ratio",
    "weapon_sword",
    "weapon_axe",
    "weapon_mace",
    "weapon_spear",
    "weapon_bow",
    "weapon_crossbow",
    "weapon_staff",
    "weapon_dagger",
    "weapon_fist",
    "weapon_throwing",
    "global_skill_cooldown_ratio",
    "spell_cooldown_ratio",
    "nearest_enemy_distance_norm",
    "enemy_present",
    "threat_count_norm",
    "nearest_player_distance_norm",
    "player_present",
    "nearby_speech",
    "relation",
    "personality_aggression",
    "personality_curiosity",
    "personality_sociability",
    "personality_caution",
    "goal_idle",
    "goal_wander",
    "goal_patrol",
    "goal_attack",
    "goal_flee",
    "goal_heal",
    "goal_loot",
    "goal_follow",
    "goal_return_home",
];

/// 特徵抽取輸入快照（由呼叫端自 ECS 組件解析後填入，純資料、可 `Copy`）。
#[derive(Debug, Clone, Copy)]
pub struct FeatureInput<'a> {
    /// 自身戰鬥屬性；缺省時 HP／MP／耐力比例皆為 0。
    pub combat: Option<&'a CombatStats>,
    /// 當前武器類型；缺省時武器 one-hot 全為 0。
    pub weapon: Option<WeaponType>,
    /// 全域主動技能冷卻剩餘比例（`0.0..=1.0`，1 代表完全冷卻中）。
    pub global_skill_cooldown_ratio: f32,
    /// 魔法冷卻剩餘比例（`0.0..=1.0`）。
    pub spell_cooldown_ratio: f32,
    /// 最近敵方距離（格）；`None` 代表無敵。
    pub nearest_enemy_distance: Option<u16>,
    /// 範圍內威脅數量。
    pub threat_count: u16,
    /// 最近玩家距離（格）；`None` 代表無玩家。
    pub nearest_player_distance: Option<u16>,
    /// 附近是否偵測到玩家語音。
    pub nearby_speech: bool,
    /// 對最近玩家的好感度（`[RELATION_MIN, RELATION_MAX]`）。
    pub relation: f32,
    /// 人格四維參數（內部已鉗制，抽取時再次防禦性鉗制）。
    pub personality: &'a PersonalityParams,
    /// 當前目標種類；`None` 代表無目標（one-hot 全為 0）。
    pub goal_kind: Option<GoalKind>,
}

impl FeatureInput<'_> {
    /// 中性輸入：無戰鬥屬性、無武器、無目標，人格預設四維 0.5。
    pub fn neutral(personality: &PersonalityParams) -> FeatureInput<'_> {
        FeatureInput {
            combat: None,
            weapon: None,
            global_skill_cooldown_ratio: 0.0,
            spell_cooldown_ratio: 0.0,
            nearest_enemy_distance: None,
            threat_count: 0,
            nearest_player_distance: None,
            nearby_speech: false,
            relation: 0.0,
            personality,
            goal_kind: None,
        }
    }
}

/// 將任意浮點輸入轉為有限值，NaN／Inf 一律歸零。
#[inline]
fn finite_or_zero(value: f32) -> f32 {
    if value.is_finite() { value } else { 0.0 }
}

/// 鉗制至 `0.0..=1.0`，NaN／Inf 歸零。
#[inline]
fn unit_clamped(value: f32) -> f32 {
    finite_or_zero(value).clamp(0.0, 1.0)
}

/// 安全除法：分母非正或非有限時回傳 0，結果再鉗制至 `0.0..=1.0`。
#[inline]
fn safe_ratio(numerator: f32, denominator: f32) -> f32 {
    if !denominator.is_finite() || denominator <= 0.0 {
        return 0.0;
    }
    unit_clamped(numerator / denominator)
}

/// 依 [`WeaponType`] 變體取得 one-hot 位移。
#[inline]
fn weapon_offset(weapon: WeaponType) -> usize {
    match weapon {
        WeaponType::Sword => 0,
        WeaponType::Axe => 1,
        WeaponType::Mace => 2,
        WeaponType::Spear => 3,
        WeaponType::Bow => 4,
        WeaponType::Crossbow => 5,
        WeaponType::Staff => 6,
        WeaponType::Dagger => 7,
        WeaponType::Fist => 8,
        WeaponType::Throwing => 9,
    }
}

/// 依 [`GoalKind`] 變體取得 one-hot 位移。
#[inline]
fn goal_offset(kind: GoalKind) -> usize {
    match kind {
        GoalKind::Idle => 0,
        GoalKind::Wander => 1,
        GoalKind::Patrol => 2,
        GoalKind::Attack => 3,
        GoalKind::Flee => 4,
        GoalKind::Heal => 5,
        GoalKind::Loot => 6,
        GoalKind::Follow => 7,
        GoalKind::ReturnHome => 8,
    }
}

/// 將距離轉為 `0.0..=1.0` 正規化值；`None` 回傳最遠值 `1.0`。
#[inline]
fn normalize_distance(distance: Option<u16>) -> f32 {
    match distance {
        Some(value) => unit_clamped(value as f32 / FEATURE_MAX_DISTANCE_TILES),
        None => 1.0,
    }
}

/// 固定維度特徵抽取（純函式）。
///
/// 輸出長度固定為 [`FEATURE_COUNT`]，所有值皆為有限值且落在 `[-1.0, 1.0]`；
/// 除好感度外其餘特徵皆限制於 `[0.0, 1.0]`。
pub fn extract_features(input: &FeatureInput<'_>) -> [f32; FEATURE_COUNT] {
    let mut features = [0.0_f32; FEATURE_COUNT];

    if let Some(combat) = input.combat {
        features[IDX_HP_RATIO] = safe_ratio(
            f32::from(combat.hit_points),
            f32::from(combat.max_hit_points),
        );
        features[IDX_MANA_RATIO] = safe_ratio(f32::from(combat.mana), f32::from(combat.max_mana));
        features[IDX_STAMINA_RATIO] =
            safe_ratio(f32::from(combat.stamina), f32::from(combat.max_stamina));
    }

    if let Some(weapon) = input.weapon {
        let offset = weapon_offset(weapon);
        if offset < WEAPON_TYPE_COUNT {
            features[IDX_WEAPON_BASE + offset] = 1.0;
        }
    }

    features[IDX_GLOBAL_SKILL_COOLDOWN] = unit_clamped(input.global_skill_cooldown_ratio);
    features[IDX_SPELL_COOLDOWN] = unit_clamped(input.spell_cooldown_ratio);

    features[IDX_NEAREST_ENEMY_DISTANCE] = normalize_distance(input.nearest_enemy_distance);
    features[IDX_ENEMY_PRESENT] = if input.nearest_enemy_distance.is_some() {
        1.0
    } else {
        0.0
    };
    features[IDX_THREAT_COUNT] = unit_clamped(f32::from(input.threat_count) / FEATURE_MAX_THREATS);
    features[IDX_NEAREST_PLAYER_DISTANCE] = normalize_distance(input.nearest_player_distance);
    features[IDX_PLAYER_PRESENT] = if input.nearest_player_distance.is_some() {
        1.0
    } else {
        0.0
    };

    features[IDX_NEARBY_SPEECH] = if input.nearby_speech { 1.0 } else { 0.0 };
    features[IDX_RELATION] = finite_or_zero(input.relation).clamp(RELATION_MIN, RELATION_MAX);

    features[IDX_PERSONALITY_BASE] = unit_clamped(input.personality.aggression());
    features[IDX_PERSONALITY_BASE + 1] = unit_clamped(input.personality.curiosity());
    features[IDX_PERSONALITY_BASE + 2] = unit_clamped(input.personality.sociability());
    features[IDX_PERSONALITY_BASE + 3] = unit_clamped(input.personality.caution());

    if let Some(kind) = input.goal_kind {
        let offset = goal_offset(kind);
        if offset < GOAL_KIND_COUNT {
            features[IDX_GOAL_BASE + offset] = 1.0;
        }
    }

    features
}

/// 便利函式：以 `Vec<f32>` 回傳特徵向量（供需要 `&[f32]` 的推論介面使用）。
pub fn extract_features_vec(input: &FeatureInput<'_>) -> Vec<f32> {
    extract_features(input).to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn personality() -> PersonalityParams {
        PersonalityParams::new(0.1, 0.2, 0.3, 0.4)
    }

    fn combat(hit_points: u16, max_hit_points: u16) -> CombatStats {
        CombatStats {
            hit_points,
            max_hit_points,
            mana: 50,
            max_mana: 100,
            stamina: 75,
            max_stamina: 100,
            ..CombatStats::default()
        }
    }

    fn assert_all_finite(features: &[f32; FEATURE_COUNT]) {
        for (index, value) in features.iter().enumerate() {
            assert!(
                value.is_finite(),
                "index {index} ({}) 非有限值：{value}",
                FEATURE_NAMES[index]
            );
            assert!(
                (-1.0..=1.0).contains(value),
                "index {index} ({}) 超出 [-1, 1]：{value}",
                FEATURE_NAMES[index]
            );
        }
    }

    #[test]
    fn feature_dimension_and_names_are_locked() {
        assert_eq!(FEATURE_COUNT, 35);
        assert_eq!(FEATURE_NAMES.len(), FEATURE_COUNT);
        assert_eq!(IDX_HP_RATIO, 0);
        assert_eq!(IDX_MANA_RATIO, 1);
        assert_eq!(IDX_STAMINA_RATIO, 2);
        assert_eq!(IDX_WEAPON_BASE, 3);
        assert_eq!(
            IDX_WEAPON_BASE + WEAPON_TYPE_COUNT,
            IDX_GLOBAL_SKILL_COOLDOWN
        );
        assert_eq!(IDX_GLOBAL_SKILL_COOLDOWN, 13);
        assert_eq!(IDX_SPELL_COOLDOWN, 14);
        assert_eq!(IDX_NEAREST_ENEMY_DISTANCE, 15);
        assert_eq!(IDX_ENEMY_PRESENT, 16);
        assert_eq!(IDX_THREAT_COUNT, 17);
        assert_eq!(IDX_NEAREST_PLAYER_DISTANCE, 18);
        assert_eq!(IDX_PLAYER_PRESENT, 19);
        assert_eq!(IDX_NEARBY_SPEECH, 20);
        assert_eq!(IDX_RELATION, 21);
        assert_eq!(IDX_PERSONALITY_BASE + 4, IDX_GOAL_BASE);
        assert_eq!(IDX_GOAL_BASE + GOAL_KIND_COUNT, FEATURE_COUNT);

        // 區塊不重疊且索引連續無缺口
        let mut seen = [false; FEATURE_COUNT];
        for index in [
            IDX_HP_RATIO,
            IDX_MANA_RATIO,
            IDX_STAMINA_RATIO,
            IDX_GLOBAL_SKILL_COOLDOWN,
            IDX_SPELL_COOLDOWN,
            IDX_NEAREST_ENEMY_DISTANCE,
            IDX_ENEMY_PRESENT,
            IDX_THREAT_COUNT,
            IDX_NEAREST_PLAYER_DISTANCE,
            IDX_PLAYER_PRESENT,
            IDX_NEARBY_SPEECH,
            IDX_RELATION,
        ] {
            assert!(!seen[index], "索引 {index} 重複");
            seen[index] = true;
        }
        for offset in 0..WEAPON_TYPE_COUNT {
            assert!(!seen[IDX_WEAPON_BASE + offset]);
            seen[IDX_WEAPON_BASE + offset] = true;
        }
        for offset in 0..4 {
            assert!(!seen[IDX_PERSONALITY_BASE + offset]);
            seen[IDX_PERSONALITY_BASE + offset] = true;
        }
        for offset in 0..GOAL_KIND_COUNT {
            assert!(!seen[IDX_GOAL_BASE + offset]);
            seen[IDX_GOAL_BASE + offset] = true;
        }
        assert!(seen.iter().all(|hit| *hit));
    }

    #[test]
    fn feature_order_maps_inputs_to_expected_indices() {
        let personality = personality();
        let combat = combat(50, 100);
        let input = FeatureInput {
            combat: Some(&combat),
            weapon: Some(WeaponType::Mace),
            global_skill_cooldown_ratio: 0.25,
            spell_cooldown_ratio: 0.5,
            nearest_enemy_distance: Some(16),
            threat_count: 8,
            nearest_player_distance: Some(8),
            nearby_speech: true,
            relation: 0.75,
            personality: &personality,
            goal_kind: Some(GoalKind::Attack),
        };

        let features = extract_features(&input);
        assert_eq!(features[IDX_HP_RATIO], 0.5);
        assert_eq!(features[IDX_MANA_RATIO], 0.5);
        assert_eq!(features[IDX_STAMINA_RATIO], 0.75);
        assert_eq!(
            features[IDX_WEAPON_BASE + weapon_offset(WeaponType::Mace)],
            1.0
        );
        assert_eq!(features[IDX_GLOBAL_SKILL_COOLDOWN], 0.25);
        assert_eq!(features[IDX_SPELL_COOLDOWN], 0.5);
        assert_eq!(features[IDX_NEAREST_ENEMY_DISTANCE], 0.5);
        assert_eq!(features[IDX_ENEMY_PRESENT], 1.0);
        assert_eq!(features[IDX_THREAT_COUNT], 0.5);
        assert_eq!(features[IDX_NEAREST_PLAYER_DISTANCE], 0.25);
        assert_eq!(features[IDX_PLAYER_PRESENT], 1.0);
        assert_eq!(features[IDX_NEARBY_SPEECH], 1.0);
        assert_eq!(features[IDX_RELATION], 0.75);
        assert_eq!(features[IDX_PERSONALITY_BASE], 0.1);
        assert_eq!(features[IDX_PERSONALITY_BASE + 1], 0.2);
        assert_eq!(features[IDX_PERSONALITY_BASE + 2], 0.3);
        assert_eq!(features[IDX_PERSONALITY_BASE + 3], 0.4);
        assert_eq!(features[IDX_GOAL_BASE + goal_offset(GoalKind::Attack)], 1.0);

        // 除自身區塊外，未命中的 one-hot 應為 0
        assert_eq!(
            features[IDX_WEAPON_BASE + weapon_offset(WeaponType::Sword)],
            0.0
        );
        assert_eq!(features[IDX_GOAL_BASE + goal_offset(GoalKind::Idle)], 0.0);
        assert_all_finite(&features);
    }

    #[test]
    fn weapon_and_goal_one_hot_have_exactly_one_hit() {
        let personality = personality();
        let weapons = [
            WeaponType::Sword,
            WeaponType::Axe,
            WeaponType::Mace,
            WeaponType::Spear,
            WeaponType::Bow,
            WeaponType::Crossbow,
            WeaponType::Staff,
            WeaponType::Dagger,
            WeaponType::Fist,
            WeaponType::Throwing,
        ];
        for weapon in weapons {
            let mut input = FeatureInput::neutral(&personality);
            input.weapon = Some(weapon);
            let features = extract_features(&input);
            let block = &features[IDX_WEAPON_BASE..IDX_WEAPON_BASE + WEAPON_TYPE_COUNT];
            assert_eq!(
                block.iter().filter(|value| **value == 1.0).count(),
                1,
                "weapon={weapon:?}"
            );
        }

        let goals = [
            GoalKind::Idle,
            GoalKind::Wander,
            GoalKind::Patrol,
            GoalKind::Attack,
            GoalKind::Flee,
            GoalKind::Heal,
            GoalKind::Loot,
            GoalKind::Follow,
            GoalKind::ReturnHome,
        ];
        for goal in goals {
            let mut input = FeatureInput::neutral(&personality);
            input.goal_kind = Some(goal);
            let features = extract_features(&input);
            let block = &features[IDX_GOAL_BASE..IDX_GOAL_BASE + GOAL_KIND_COUNT];
            assert_eq!(
                block.iter().filter(|value| **value == 1.0).count(),
                1,
                "goal={goal:?}"
            );
        }
    }

    #[test]
    fn neutral_input_yields_zero_blocks_and_max_distance_sentinel() {
        let personality = personality();
        let features = extract_features(&FeatureInput::neutral(&personality));

        assert!(
            features[IDX_WEAPON_BASE..IDX_WEAPON_BASE + WEAPON_TYPE_COUNT]
                .iter()
                .all(|value| *value == 0.0)
        );
        assert!(
            features[IDX_GOAL_BASE..IDX_GOAL_BASE + GOAL_KIND_COUNT]
                .iter()
                .all(|value| *value == 0.0)
        );
        assert_eq!(features[IDX_HP_RATIO], 0.0);
        assert_eq!(features[IDX_ENEMY_PRESENT], 0.0);
        assert_eq!(features[IDX_PLAYER_PRESENT], 0.0);
        assert_eq!(features[IDX_NEAREST_ENEMY_DISTANCE], 1.0);
        assert_eq!(features[IDX_NEAREST_PLAYER_DISTANCE], 1.0);
        assert_all_finite(&features);
    }

    #[test]
    fn extreme_values_stay_finite_and_clamped() {
        let personality = PersonalityParams::new(f32::NAN, f32::INFINITY, -5.0, 9.0);
        // 0 HP 且 max 為 0：不得除零
        let zero_max = combat(0, 0);
        let input = FeatureInput {
            combat: Some(&zero_max),
            weapon: Some(WeaponType::Throwing),
            global_skill_cooldown_ratio: f32::NAN,
            spell_cooldown_ratio: f32::INFINITY,
            nearest_enemy_distance: Some(u16::MAX),
            threat_count: u16::MAX,
            nearest_player_distance: Some(0),
            nearby_speech: true,
            relation: f32::NEG_INFINITY,
            personality: &personality,
            goal_kind: Some(GoalKind::ReturnHome),
        };

        let features = extract_features(&input);
        assert_eq!(features[IDX_HP_RATIO], 0.0);
        assert_eq!(
            features[IDX_MANA_RATIO], 0.5,
            "mana 50/100 不應受 HP 極端值影響"
        );
        assert_eq!(features[IDX_GLOBAL_SKILL_COOLDOWN], 0.0);
        assert_eq!(features[IDX_SPELL_COOLDOWN], 0.0);
        assert_eq!(features[IDX_NEAREST_ENEMY_DISTANCE], 1.0);
        assert_eq!(features[IDX_THREAT_COUNT], 1.0);
        assert_eq!(features[IDX_NEAREST_PLAYER_DISTANCE], 0.0);
        assert_eq!(features[IDX_RELATION], 0.0);
        assert_eq!(features[IDX_PERSONALITY_BASE], 0.0);
        assert_eq!(
            features[IDX_PERSONALITY_BASE + 1],
            1.0,
            "Inf 經 PersonalityParams 鉗制為上限"
        );
        assert_eq!(features[IDX_PERSONALITY_BASE + 2], 0.0);
        assert_eq!(features[IDX_PERSONALITY_BASE + 3], 1.0);
        assert_all_finite(&features);
    }

    #[test]
    fn relation_is_clamped_to_relation_bounds() {
        let personality = personality();
        let mut input = FeatureInput::neutral(&personality);
        input.relation = 5.0;
        assert_eq!(extract_features(&input)[IDX_RELATION], RELATION_MAX);

        input.relation = -5.0;
        assert_eq!(extract_features(&input)[IDX_RELATION], RELATION_MIN);

        input.relation = f32::NAN;
        assert_eq!(extract_features(&input)[IDX_RELATION], 0.0);
    }

    #[test]
    fn vec_helper_matches_array_output() {
        let personality = personality();
        let input = FeatureInput::neutral(&personality);
        let array = extract_features(&input);
        let vector = extract_features_vec(&input);
        assert_eq!(vector.len(), FEATURE_COUNT);
        assert_eq!(vector.as_slice(), array.as_slice());
    }
}
