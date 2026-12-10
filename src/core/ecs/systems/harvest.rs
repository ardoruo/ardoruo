//! 通用地形採集宿主引擎與 `HarvestBank` 區域資源池再生冷卻系統 [W-53]
//!
//! 職責：
//! - 依 `8x8` 地圖區塊與 `map_id` 管理可採集資源池（礦石、木材、漁獲）與 10～20 分鐘再生冷卻。
//! - 透過 `AssetManager::query_tile` 判定山壁、樹幹與水域 TileID，不直接接觸 `.rpx` / `.map.idx`。
//! - 提供距離檢查、工具耐久度消耗與資源扣減的通用宿主採集流程。

use std::collections::HashMap;
use std::time::{Duration, Instant};

use bevy_ecs::prelude::{ResMut, Resource};
use tracing::warn;

use crate::core::asset_manager::{AssetManager, TileColumn, tile_flags};
use crate::core::ecs::components::Item;

/// 採集區塊邊長（UO 標準 `8x8` 區塊）
pub const HARVEST_CHUNK_SIZE: i32 = 8;

/// 預設最小再生冷卻時間（10 分鐘 = 600 秒）
pub const MIN_RESPAWN_SECS: u64 = 600;

/// 預設最大再生冷卻時間（20 分鐘 = 1200 秒）
pub const MAX_RESPAWN_SECS: u64 = 1200;

/// 預設標準採集距離上限（切比雪夫距離）
pub const DEFAULT_HARVEST_RANGE: i32 = 2;

/// 採集資源類型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HarvestKind {
    /// 採礦（山壁／岩石地形）
    Ore,
    /// 伐木（樹幹／樹木靜態物件）
    Wood,
    /// 釣魚（水域地形或水域靜態物件）
    Fish,
}

impl HarvestKind {
    /// 從腳本字串解析採集類型（支援大小寫不敏感與常見別名）
    pub fn from_str_name(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "ore" | "mining" | "mine" | "mineral" => Some(Self::Ore),
            "wood" | "lumber" | "lumberjacking" | "tree" => Some(Self::Wood),
            "fish" | "fishing" | "water" => Some(Self::Fish),
            _ => None,
        }
    }

    /// 對應各類型 `8x8` 區塊的預設資源上限
    pub const fn default_capacity(self) -> u32 {
        match self {
            Self::Ore => 20,
            Self::Wood => 15,
            Self::Fish => 25,
        }
    }

    /// 人類可讀的繁體中文資源名稱
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Ore => "礦脈",
            Self::Wood => "林木",
            Self::Fish => "漁場",
        }
    }
}

/// `8x8` 區塊資源池索引鍵
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HarvestBankKey {
    pub map_id: u8,
    pub chunk_x: i32,
    pub chunk_y: i32,
    pub kind: HarvestKind,
}

impl HarvestBankKey {
    /// 由世界格點座標 `(map_id, x, y)` 轉換為所屬 `8x8` 區塊鍵值
    #[inline]
    pub fn from_world_coords(map_id: u8, x: i32, y: i32, kind: HarvestKind) -> Self {
        Self {
            map_id,
            chunk_x: x.div_euclid(HARVEST_CHUNK_SIZE),
            chunk_y: y.div_euclid(HARVEST_CHUNK_SIZE),
            kind,
        }
    }
}

/// 單一 `8x8` 區塊的資源池狀態
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarvestBankEntry {
    pub remaining: u32,
    pub max_capacity: u32,
    pub respawn_duration: Duration,
    pub respawn_at: Option<Instant>,
}

impl HarvestBankEntry {
    /// 若已耗盡且到達再生時間，立即補充至 `max_capacity`
    pub fn refresh_if_ready(&mut self, now: Instant) -> bool {
        if self.remaining == 0
            && let Some(ready_at) = self.respawn_at
            && now >= ready_at
        {
            self.remaining = self.max_capacity;
            self.respawn_at = None;
            return true;
        }
        false
    }

    /// 計算距離再生還剩多少秒（未進入冷卻或已到期時回傳 0）
    pub fn cooldown_remaining_secs(&self, now: Instant) -> u64 {
        match self.respawn_at {
            Some(ready_at) if ready_at > now => {
                let secs = ready_at.saturating_duration_since(now).as_secs();
                secs.max(1)
            }
            _ => 0,
        }
    }
}

/// 扣減 `HarvestBank` 的回傳結果
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarvestConsumeOutcome {
    pub ok: bool,
    pub key: HarvestBankKey,
    pub consumed: u32,
    pub remaining: u32,
    pub depleted: bool,
    pub cooldown_secs: u64,
    pub respawned: bool,
    pub message: String,
}

/// 全域區塊採集資源池（ECS Resource，亦可由 `ScriptHostBridge` 安全共享）
#[derive(Resource, Debug)]
pub struct HarvestBank {
    entries: HashMap<HarvestBankKey, HarvestBankEntry>,
}

impl Default for HarvestBank {
    fn default() -> Self {
        Self::new()
    }
}

impl HarvestBank {
    /// 建立空的區域採集資源池
    pub fn new() -> Self {
        Self {
            entries: HashMap::new(),
        }
    }

    /// 依區塊鍵值確定性計算 10～20 分鐘（600～1200 秒）再生冷卻時間
    pub fn deterministic_respawn_duration(key: HarvestBankKey) -> Duration {
        let mut hash: u64 = 0x9E37_79B9_7F4A_7C15;
        hash ^= u64::from(key.map_id);
        hash = hash.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        hash ^= key.chunk_x as i64 as u64;
        hash = hash.wrapping_mul(0x94D0_49BB_1331_11EB);
        hash ^= key.chunk_y as i64 as u64;
        hash ^= match key.kind {
            HarvestKind::Ore => 1,
            HarvestKind::Wood => 2,
            HarvestKind::Fish => 3,
        };
        let span = MAX_RESPAWN_SECS - MIN_RESPAWN_SECS + 1;
        Duration::from_secs(MIN_RESPAWN_SECS + (hash % span))
    }

    /// 取得或初始化指定 `8x8` 區塊資源項目
    fn get_or_init_entry_mut(&mut self, key: HarvestBankKey) -> &mut HarvestBankEntry {
        self.entries.entry(key).or_insert_with(|| HarvestBankEntry {
            remaining: key.kind.default_capacity(),
            max_capacity: key.kind.default_capacity(),
            respawn_duration: Self::deterministic_respawn_duration(key),
            respawn_at: None,
        })
    }

    /// 測試或管理介面用：覆寫指定座標所屬 `8x8` 區塊的容量與再生時間
    pub fn configure_chunk(
        &mut self,
        map_id: u8,
        x: i32,
        y: i32,
        kind: HarvestKind,
        max_capacity: u32,
        respawn_duration: Duration,
    ) {
        let clamped_duration = respawn_duration.clamp(
            Duration::from_secs(MIN_RESPAWN_SECS),
            Duration::from_secs(MAX_RESPAWN_SECS),
        );
        let key = HarvestBankKey::from_world_coords(map_id, x, y, kind);
        self.entries.insert(
            key,
            HarvestBankEntry {
                remaining: max_capacity,
                max_capacity,
                respawn_duration: clamped_duration,
                respawn_at: None,
            },
        );
    }

    /// 查詢指定世界座標所屬 `8x8` 區塊目前剩餘資源量（若已到期會先刷新）
    pub fn remaining_at(
        &mut self,
        map_id: u8,
        x: i32,
        y: i32,
        kind: HarvestKind,
        now: Instant,
    ) -> u32 {
        let key = HarvestBankKey::from_world_coords(map_id, x, y, kind);
        let entry = self.get_or_init_entry_mut(key);
        entry.refresh_if_ready(now);
        entry.remaining
    }

    /// 使用目前單調時間扣減指定座標所屬 `8x8` 區塊資源
    pub fn consume_at(
        &mut self,
        map_id: u8,
        x: i32,
        y: i32,
        kind: HarvestKind,
        amount: u32,
    ) -> HarvestConsumeOutcome {
        self.consume_at_with_now(map_id, x, y, kind, amount, Instant::now())
    }

    /// 使用指定時間點 `now` 扣減指定座標所屬 `8x8` 區塊資源（便於決定性測試）
    pub fn consume_at_with_now(
        &mut self,
        map_id: u8,
        x: i32,
        y: i32,
        kind: HarvestKind,
        amount: u32,
        now: Instant,
    ) -> HarvestConsumeOutcome {
        let key = HarvestBankKey::from_world_coords(map_id, x, y, kind);
        let entry = self.get_or_init_entry_mut(key);
        let respawned = entry.refresh_if_ready(now);

        if amount == 0 {
            return HarvestConsumeOutcome {
                ok: false,
                key,
                consumed: 0,
                remaining: entry.remaining,
                depleted: entry.remaining == 0,
                cooldown_secs: entry.cooldown_remaining_secs(now),
                respawned,
                message: "採集數量必須大於 0".to_string(),
            };
        }

        if entry.remaining == 0 {
            let cooldown_secs = entry.cooldown_remaining_secs(now);
            return HarvestConsumeOutcome {
                ok: false,
                key,
                consumed: 0,
                remaining: 0,
                depleted: true,
                cooldown_secs,
                respawned,
                message: format!(
                    "此區域（{} {}x{}）{}已耗盡，請於 {} 秒後再試",
                    key.map_id,
                    key.chunk_x,
                    key.chunk_y,
                    kind.display_name(),
                    cooldown_secs
                ),
            };
        }

        let consumed = amount.min(entry.remaining);
        entry.remaining -= consumed;
        let depleted = entry.remaining == 0;
        if depleted {
            entry.respawn_at = Some(now + entry.respawn_duration);
        }
        let cooldown_secs = entry.cooldown_remaining_secs(now);

        let message = if depleted {
            format!(
                "採集了 {} 單位{}，此區域資源已耗盡（{} 秒後再生）",
                consumed,
                kind.display_name(),
                cooldown_secs
            )
        } else {
            format!(
                "採集了 {} 單位{}，區塊剩餘 {} 單位",
                consumed,
                kind.display_name(),
                entry.remaining
            )
        };

        HarvestConsumeOutcome {
            ok: true,
            key,
            consumed,
            remaining: entry.remaining,
            depleted,
            cooldown_secs,
            respawned,
            message,
        }
    }

    /// 掃描所有已追蹤區塊，將冷卻到期的資源池恢復至滿額，回傳再生數量
    pub fn respawn_expired_with_now(&mut self, now: Instant) -> usize {
        let mut count = 0usize;
        for entry in self.entries.values_mut() {
            if entry.refresh_if_ready(now) {
                count += 1;
            }
        }
        count
    }

    /// 已追蹤的 `8x8` 區塊項目數量
    pub fn tracked_chunk_count(&self) -> usize {
        self.entries.len()
    }
}

/// ECS 系統：定期刷新已達再生時間的 `HarvestBank` 區塊
pub fn harvest_bank_respawn_system(bank: Option<ResMut<HarvestBank>>) {
    if let Some(mut bank) = bank {
        let _ = bank.respawn_expired_with_now(Instant::now());
    }
}

/// 判定格點是否為可採礦的山壁／岩石地形
pub fn is_mountain_tile(column: &TileColumn) -> bool {
    let land_id = column.land.terrain_id;
    let is_mountain_land = matches!(
        land_id,
        0x00DC..=0x00E7
            | 0x00EC..=0x00F7
            | 0x00FC..=0x0107
            | 0x010C..=0x0117
            | 0x011E..=0x0129
            | 0x0141..=0x0144
            | 0x021F..=0x0243
            | 0x024A..=0x0257
            | 0x0259..=0x026D
            | 0x053B..=0x054F
    );
    if is_mountain_land {
        return true;
    }
    column.statics.iter().any(|s| {
        matches!(
            s.item_id,
            0x053B..=0x0553 | 0x1363..=0x1371 | 0x1771..=0x177C
        )
    })
}

/// `[待確認規格]` 判定物品圖形 ID 是否為可伐木的樹幹／樹木靜態物件
pub const fn is_tree_item_id(item_id: u16) -> bool {
    matches!(
        item_id,
        0x0CCA..=0x0CE8 | 0x0D94..=0x0DA8 | 0x12B6..=0x12C7 | 0x224A..=0x224F
    )
}

/// 判定格點是否包含可伐木的樹幹／樹木靜態物件
pub fn is_tree_tile(column: &TileColumn) -> bool {
    column.statics.iter().any(|s| is_tree_item_id(s.item_id))
}

/// 判定格點是否為可釣魚的水域（地表或靜態物件）
pub fn is_water_tile(column: &TileColumn) -> bool {
    if (column.land.flags & tile_flags::WET) != 0 {
        return true;
    }
    if matches!(column.land.terrain_id, 0x00A8..=0x00AB | 0x0136..=0x0137) {
        return true;
    }
    column.statics.iter().any(|s| {
        (s.flags & tile_flags::WET) != 0 || matches!(s.item_id, 0x1796..=0x17B2 | 0x346E..=0x3530)
    })
}

/// 檢查指定地層資料是否支援目標採集種類
pub fn supports_harvest_kind(column: &TileColumn, kind: HarvestKind) -> bool {
    match kind {
        HarvestKind::Ore => is_mountain_tile(column),
        HarvestKind::Wood => is_tree_tile(column),
        HarvestKind::Fish => is_water_tile(column),
    }
}

/// 通用宿主採集請求參數
#[derive(Debug, Clone, Copy)]
pub struct HarvestRequest {
    pub map_id: u8,
    pub actor_x: i32,
    pub actor_y: i32,
    pub target_x: i32,
    pub target_y: i32,
    pub kind: HarvestKind,
    pub amount: u32,
    pub max_range: i32,
    pub tool_wear: u16,
}

/// 通用宿主採集失敗原因
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HarvestError {
    OutOfRange {
        distance: i32,
        max_range: i32,
    },
    ToolBroken,
    TileOutOfBounds,
    InvalidTerrain(HarvestKind),
    BankDepleted {
        chunk_x: i32,
        chunk_y: i32,
        cooldown_secs: u64,
    },
    InvalidAmount,
}

/// 通用宿主採集成功結果
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarvestOutcome {
    pub consumed: u32,
    pub remaining_in_bank: u32,
    pub depleted: bool,
    pub cooldown_secs: u64,
    pub tool_durability_left: u16,
    pub tool_broken: bool,
}

/// 執行通用宿主採集流程：
/// 1. 距離檢查
/// 2. 工具可用性檢查
/// 3. 呼叫 `AssetManager::query_tile` 判定山壁／樹幹／水域 TileID
/// 4. 扣減 `HarvestBank` 區域資源池
/// 5. 消耗工具耐久度
pub fn perform_harvest(
    assets: &AssetManager,
    bank: &mut HarvestBank,
    tool: &mut Item,
    req: HarvestRequest,
    now: Instant,
) -> Result<HarvestOutcome, HarvestError> {
    if req.amount == 0 {
        return Err(HarvestError::InvalidAmount);
    }

    let dx = (req.actor_x - req.target_x).abs();
    let dy = (req.actor_y - req.target_y).abs();
    let distance = dx.max(dy);
    let allowed_range = req.max_range.max(0);
    if distance > allowed_range {
        return Err(HarvestError::OutOfRange {
            distance,
            max_range: allowed_range,
        });
    }

    if tool.is_broken() {
        return Err(HarvestError::ToolBroken);
    }

    let Some(column) = assets.query_tile(req.map_id, req.target_x, req.target_y) else {
        warn!(
            "採集目標座標越界或無地形資料: map={} ({}, {})",
            req.map_id, req.target_x, req.target_y
        );
        return Err(HarvestError::TileOutOfBounds);
    };

    if !supports_harvest_kind(&column, req.kind) {
        return Err(HarvestError::InvalidTerrain(req.kind));
    }

    let consume = bank.consume_at_with_now(
        req.map_id,
        req.target_x,
        req.target_y,
        req.kind,
        req.amount,
        now,
    );
    if !consume.ok {
        return Err(HarvestError::BankDepleted {
            chunk_x: consume.key.chunk_x,
            chunk_y: consume.key.chunk_y,
            cooldown_secs: consume.cooldown_secs,
        });
    }

    tool.durability = tool.durability.saturating_sub(req.tool_wear);
    let tool_broken = tool.is_broken();

    Ok(HarvestOutcome {
        consumed: consume.consumed,
        remaining_in_bank: consume.remaining,
        depleted: consume.depleted,
        cooldown_secs: consume.cooldown_secs,
        tool_durability_left: tool.durability,
        tool_broken,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::asset_manager::{LandTileSample, StaticTileSample};

    #[test]
    fn harvest_bank_tracks_8x8_chunks_depletion_and_cooldown_respawn() {
        let mut bank = HarvestBank::new();
        let t0 = Instant::now();
        bank.configure_chunk(0, 100, 100, HarvestKind::Ore, 10, Duration::from_secs(900));

        // 同一 8x8 區塊內不同座標 (100, 100) 與 (103, 103) 共用同一個資源池
        let first = bank.consume_at_with_now(0, 100, 100, HarvestKind::Ore, 6, t0);
        assert!(first.ok);
        assert_eq!(first.consumed, 6);
        assert_eq!(first.remaining, 4);
        assert!(!first.depleted);

        let second = bank.consume_at_with_now(0, 103, 103, HarvestKind::Ore, 6, t0);
        assert!(second.ok);
        assert_eq!(second.consumed, 4);
        assert_eq!(second.remaining, 0);
        assert!(second.depleted);
        assert_eq!(second.cooldown_secs, 900);

        // 耗盡後未到冷卻時間應被拒絕並提示剩餘秒數
        let t_mid = t0 + Duration::from_secs(300);
        let depleted = bank.consume_at_with_now(0, 101, 102, HarvestKind::Ore, 1, t_mid);
        assert!(!depleted.ok);
        assert!(depleted.depleted);
        assert_eq!(depleted.cooldown_secs, 600);
        assert!(depleted.message.contains("已耗盡"));

        // 相鄰另一個 8x8 區塊 (104, 100) 不受影響
        let neighbor = bank.consume_at_with_now(0, 104, 100, HarvestKind::Ore, 3, t_mid);
        assert!(neighbor.ok);
        assert_eq!(neighbor.consumed, 3);

        // 冷卻到期後自動再生
        let t_ready = t0 + Duration::from_secs(900);
        let respawned = bank.consume_at_with_now(0, 100, 100, HarvestKind::Ore, 5, t_ready);
        assert!(respawned.ok);
        assert!(respawned.respawned);
        assert_eq!(respawned.consumed, 5);
        assert_eq!(respawned.remaining, 5);
    }

    #[test]
    fn tile_classification_matches_mountain_tree_and_water() {
        let mountain = TileColumn {
            land: LandTileSample {
                terrain_id: 0x0220,
                z: 10,
                flags: 0,
            },
            statics: vec![],
        };
        assert!(supports_harvest_kind(&mountain, HarvestKind::Ore));
        assert!(!supports_harvest_kind(&mountain, HarvestKind::Wood));

        let tree = TileColumn {
            land: LandTileSample {
                terrain_id: 0x0003,
                z: 0,
                flags: 0,
            },
            statics: vec![StaticTileSample {
                item_id: 0x0CCD,
                z: 0,
                height: 20,
                hue: 0,
                flags: tile_flags::IMPASSABLE,
            }],
        };
        assert!(supports_harvest_kind(&tree, HarvestKind::Wood));
        assert!(!supports_harvest_kind(&tree, HarvestKind::Fish));

        let water = TileColumn {
            land: LandTileSample {
                terrain_id: 0x00A8,
                z: -5,
                flags: tile_flags::WET,
            },
            statics: vec![],
        };
        assert!(supports_harvest_kind(&water, HarvestKind::Fish));
        assert!(!supports_harvest_kind(&water, HarvestKind::Ore));
    }

    #[test]
    fn perform_harvest_enforces_range_tool_durability_and_real_tile_query() {
        let assets = AssetManager::new();
        let mut bank = HarvestBank::new();
        let mut pickaxe = Item::new(0x0E86, "Pickaxe");
        pickaxe.durability = 2;
        pickaxe.max_durability = 10;

        let out_of_range = perform_harvest(
            &assets,
            &mut bank,
            &mut pickaxe,
            HarvestRequest {
                map_id: 0,
                actor_x: 10,
                actor_y: 10,
                target_x: 15,
                target_y: 10,
                kind: HarvestKind::Ore,
                amount: 1,
                max_range: DEFAULT_HARVEST_RANGE,
                tool_wear: 1,
            },
            Instant::now(),
        );
        assert_eq!(
            out_of_range,
            Err(HarvestError::OutOfRange {
                distance: 5,
                max_range: 2
            })
        );

        // 未載入地圖資產時 query_tile 回傳 None，應安全回傳 TileOutOfBounds 且不扣工具耐久
        let no_tile = perform_harvest(
            &assets,
            &mut bank,
            &mut pickaxe,
            HarvestRequest {
                map_id: 0,
                actor_x: 10,
                actor_y: 10,
                target_x: 11,
                target_y: 10,
                kind: HarvestKind::Ore,
                amount: 1,
                max_range: DEFAULT_HARVEST_RANGE,
                tool_wear: 1,
            },
            Instant::now(),
        );
        assert_eq!(no_tile, Err(HarvestError::TileOutOfBounds));
        assert_eq!(pickaxe.durability, 2);

        pickaxe.durability = 0;
        let broken = perform_harvest(
            &assets,
            &mut bank,
            &mut pickaxe,
            HarvestRequest {
                map_id: 0,
                actor_x: 10,
                actor_y: 10,
                target_x: 11,
                target_y: 10,
                kind: HarvestKind::Ore,
                amount: 1,
                max_range: DEFAULT_HARVEST_RANGE,
                tool_wear: 1,
            },
            Instant::now(),
        );
        assert_eq!(broken, Err(HarvestError::ToolBroken));
    }
}
