//! 樓梯、傳送墊與地下城出入口觸發傳送系統（`T-01-10`）
//!
//! 依據 `T-01-09` 的核心傳送服務（[`crate::core::ecs::systems::teleport::teleport_entity`]），
//! 提供基於空間座標與矩形範圍的自動觸發傳送機制，涵蓋：
//! - 傳送墊（[`TeleporterKind::TeleporterPad`]）
//! - 樓梯（[`TeleporterKind::Stairs`]）
//! - 地下城出入口（[`TeleporterKind::DungeonEntrance`]）
//! - 單向／雙向防重入保護（離區重設鎖定 + 可配置冷卻時間）
//!
//! # 假設模組路徑（前置依賴 `T-01-01`、`T-01-09`）
//! - 地圖枚舉：`crate::core::map::MapFacet`
//! - 傳送核心服務：`crate::core::ecs::systems::teleport::{TeleportTarget, teleport_entity}`
//! - 實體與座標組件：`crate::core::ecs::components::{Player, Transform}`
//!
//! # `[待確認規格]`
//! 1. **觸發器配置格式與來源**：目前提供支援 `serde` 的 [`TeleporterTriggerDef`] 與
//!    [`TeleporterTriggerRegistry`]；實際靜態資料檔格式（TOML / JSON / `.rpx`）與載入路徑待確認。
//! 2. **觸發冷卻時間與狀態限制**：目前預設冷卻為 [`DEFAULT_TELEPORTER_COOLDOWN_MS`]（1000 ms），
//!    並搭配離區重設防重入保護；具體冷卻毫秒數、鬼魂／死亡狀態、戰鬥鎖定或騎乘限制待確認。
//! 3. **樓梯 Z 軸高度容差**：[`TriggerBounds::z_range`] 支援自訂 `(min_z, max_z)` 或 `None`（忽略 Z），
//!    多層樓梯預設容差範圍待確認。

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::{Duration, Instant};

use bevy_ecs::prelude::*;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::{debug, info, warn};

use crate::core::ecs::components::{Player, Transform};
use crate::core::ecs::systems::teleport::{TeleportTarget, teleport_entity};
use crate::core::map::MapFacet;

/// `[待確認規格]` 預設觸發冷卻時間（毫秒），防止短時間內反覆進出同一觸發區域造成抖動。
pub const DEFAULT_TELEPORTER_COOLDOWN_MS: u64 = 1000;

/// 傳送觸發器唯一識別碼（Newtype）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TeleporterId(pub u64);

impl TeleporterId {
    /// 建立新的觸發器識別碼。
    pub const fn new(id: u64) -> Self {
        Self(id)
    }

    /// 取得內部數值。
    pub const fn as_u64(self) -> u64 {
        self.0
    }
}

/// 傳送觸發器類型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TeleporterKind {
    /// 傳送墊（魔法墊、神殿傳送點等）
    TeleporterPad,
    /// 樓梯（多層建築或地形階梯）
    Stairs,
    /// 地下城出入口（地面入口 ↔ 地下城內部）
    DungeonEntrance,
}

/// 觸發器空間判定範圍。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TriggerBounds {
    pub map: MapFacet,
    pub min_x: u16,
    pub max_x: u16,
    pub min_y: u16,
    pub max_y: u16,
    /// 可選 Z 軸高度範圍 `(min_z, max_z)`；`None` 表示不限制 Z 軸。
    pub z_range: Option<(i8, i8)>,
}

impl TriggerBounds {
    /// 建立單格座標觸發範圍。
    pub const fn single_tile(map: MapFacet, x: u16, y: u16, z_range: Option<(i8, i8)>) -> Self {
        let normalized_z = match z_range {
            Some((z1, z2)) => {
                if z1 <= z2 {
                    Some((z1, z2))
                } else {
                    Some((z2, z1))
                }
            }
            None => None,
        };
        Self {
            map,
            min_x: x,
            max_x: x,
            min_y: y,
            max_y: y,
            z_range: normalized_z,
        }
    }

    /// 建立矩形區域觸發範圍（自動正規化 `min`/`max` 邊界）。
    pub const fn rect(
        map: MapFacet,
        x1: u16,
        y1: u16,
        x2: u16,
        y2: u16,
        z_range: Option<(i8, i8)>,
    ) -> Self {
        let (min_x, max_x) = if x1 <= x2 { (x1, x2) } else { (x2, x1) };
        let (min_y, max_y) = if y1 <= y2 { (y1, y2) } else { (y2, y1) };
        let normalized_z = match z_range {
            Some((z1, z2)) => {
                if z1 <= z2 {
                    Some((z1, z2))
                } else {
                    Some((z2, z1))
                }
            }
            None => None,
        };
        Self {
            map,
            min_x,
            max_x,
            min_y,
            max_y,
            z_range: normalized_z,
        }
    }

    /// 檢查指定地圖與座標是否落於此觸發範圍內。
    pub const fn contains(&self, map: MapFacet, x: u16, y: u16, z: i8) -> bool {
        if self.map as u8 != map as u8 {
            return false;
        }
        if x < self.min_x || x > self.max_x || y < self.min_y || y > self.max_y {
            return false;
        }
        match self.z_range {
            Some((min_z, max_z)) => z >= min_z && z <= max_z,
            None => true,
        }
    }
}

/// 可序列化之傳送目的地規格（對應 [`TeleportTarget`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeleporterDestination {
    pub map: MapFacet,
    pub x: u16,
    pub y: u16,
    pub z: i8,
    pub facing: Option<u8>,
}

impl TeleporterDestination {
    /// 建立傳送目的地（維持原朝向）。
    pub const fn new(map: MapFacet, x: u16, y: u16, z: i8) -> Self {
        Self {
            map,
            x,
            y,
            z,
            facing: None,
        }
    }

    /// 指定抵達後朝向（僅保留低 3 位元 `0..=7`）。
    pub const fn with_facing(mut self, facing: u8) -> Self {
        self.facing = Some(facing & 0x07);
        self
    }
}

impl From<TeleporterDestination> for TeleportTarget {
    fn from(dest: TeleporterDestination) -> Self {
        let target = Self::new(dest.map, dest.x, dest.y, dest.z);
        match dest.facing {
            Some(facing) => target.with_facing(facing),
            None => target,
        }
    }
}

impl From<TeleportTarget> for TeleporterDestination {
    fn from(target: TeleportTarget) -> Self {
        Self {
            map: target.map,
            x: target.x,
            y: target.y,
            z: target.z,
            facing: target.facing,
        }
    }
}

/// 單一傳送觸發器定義（`[待確認規格]` 支援結構化序列化配置）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeleporterTriggerDef {
    pub id: TeleporterId,
    pub name: String,
    pub kind: TeleporterKind,
    pub source: TriggerBounds,
    pub destination: TeleporterDestination,
    pub enabled: bool,
    /// 可選冷卻時間覆寫（毫秒）；`None` 表示使用預設值，`Some(0)` 表示僅依賴離區重設。
    pub cooldown_ms: Option<u64>,
    /// 若為雙向傳送點，可記錄對向觸發器識別碼以利管理與追蹤。
    pub pair_id: Option<TeleporterId>,
}

impl TeleporterTriggerDef {
    /// 建立啟用中之單向傳送觸發器。
    pub fn new(
        id: TeleporterId,
        name: impl Into<String>,
        kind: TeleporterKind,
        source: TriggerBounds,
        destination: TeleporterDestination,
    ) -> Self {
        Self {
            id,
            name: name.into(),
            kind,
            source,
            destination,
            enabled: true,
            cooldown_ms: None,
            pair_id: None,
        }
    }

    /// 覆寫冷卻時間（毫秒）。
    pub const fn with_cooldown_ms(mut self, cooldown_ms: u64) -> Self {
        self.cooldown_ms = Some(cooldown_ms);
        self
    }

    /// 設定是否啟用。
    pub const fn with_enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }
}

/// 雙向傳送觸發器配對定義。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BidirectionalTeleporterSpec {
    pub forward_id: TeleporterId,
    pub reverse_id: TeleporterId,
    pub name: String,
    pub kind: TeleporterKind,
    pub bounds_a: TriggerBounds,
    pub dest_a_to_b: TeleporterDestination,
    pub bounds_b: TriggerBounds,
    pub dest_b_to_a: TeleporterDestination,
    pub cooldown_ms: Option<u64>,
}

/// 傳送觸發器註冊表操作錯誤。
#[derive(Debug, Error, PartialEq, Eq)]
pub enum TeleporterRegistryError {
    #[error("傳送觸發器識別碼重複: {0:?}")]
    DuplicateId(TeleporterId),
    #[error("雙向傳送觸發器不能使用相同識別碼: {0:?}")]
    SamePairIds(TeleporterId),
}

/// 全域傳送觸發器註冊表 ECS 資源。
///
/// 依 [`MapFacet`] 分桶索引，確保每幀僅掃描玩家所在對應地圖之觸發器。
#[derive(Resource, Debug, Default, Clone, Serialize, Deserialize)]
pub struct TeleporterTriggerRegistry {
    triggers: Vec<TeleporterTriggerDef>,
    id_to_index: HashMap<TeleporterId, usize>,
    by_map: [Vec<usize>; MapFacet::COUNT],
}

impl TeleporterTriggerRegistry {
    /// 建立空註冊表。
    pub fn new() -> Self {
        Self::default()
    }

    /// 註冊單一傳送觸發器。
    pub fn register(&mut self, def: TeleporterTriggerDef) -> Result<(), TeleporterRegistryError> {
        if self.id_to_index.contains_key(&def.id) {
            return Err(TeleporterRegistryError::DuplicateId(def.id));
        }
        let idx = self.triggers.len();
        let map_idx = def.source.map as usize;
        self.id_to_index.insert(def.id, idx);
        if let Some(bucket) = self.by_map.get_mut(map_idx) {
            bucket.push(idx);
        }
        self.triggers.push(def);
        Ok(())
    }

    /// 成對註冊雙向傳送觸發器（A ↔ B），並自動建立彼此的 `pair_id`。
    pub fn register_bidirectional(
        &mut self,
        spec: BidirectionalTeleporterSpec,
    ) -> Result<(), TeleporterRegistryError> {
        if spec.forward_id == spec.reverse_id {
            return Err(TeleporterRegistryError::SamePairIds(spec.forward_id));
        }
        if self.id_to_index.contains_key(&spec.forward_id) {
            return Err(TeleporterRegistryError::DuplicateId(spec.forward_id));
        }
        if self.id_to_index.contains_key(&spec.reverse_id) {
            return Err(TeleporterRegistryError::DuplicateId(spec.reverse_id));
        }

        let mut forward = TeleporterTriggerDef::new(
            spec.forward_id,
            format!("{} (Forward)", spec.name),
            spec.kind,
            spec.bounds_a,
            spec.dest_a_to_b,
        );
        forward.cooldown_ms = spec.cooldown_ms;
        forward.pair_id = Some(spec.reverse_id);

        let mut reverse = TeleporterTriggerDef::new(
            spec.reverse_id,
            format!("{} (Reverse)", spec.name),
            spec.kind,
            spec.bounds_b,
            spec.dest_b_to_a,
        );
        reverse.cooldown_ms = spec.cooldown_ms;
        reverse.pair_id = Some(spec.forward_id);

        self.register(forward)?;
        self.register(reverse)?;
        Ok(())
    }

    /// 依識別碼取得觸發器定義。
    pub fn get(&self, id: TeleporterId) -> Option<&TeleporterTriggerDef> {
        self.id_to_index
            .get(&id)
            .and_then(|&idx| self.triggers.get(idx))
    }

    /// 取得已註冊觸發器總數。
    pub fn len(&self) -> usize {
        self.triggers.len()
    }

    /// 是否為空。
    pub fn is_empty(&self) -> bool {
        self.triggers.is_empty()
    }

    /// 迭代所有包含指定座標的觸發器（僅檢查同地圖索引桶）。
    pub fn triggers_containing(
        &self,
        map: MapFacet,
        x: u16,
        y: u16,
        z: i8,
    ) -> impl Iterator<Item = &TeleporterTriggerDef> {
        let indices = self
            .by_map
            .get(map as usize)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        indices.iter().filter_map(move |&idx| {
            self.triggers
                .get(idx)
                .filter(|def| def.enabled && def.source.contains(map, x, y, z))
        })
    }
}

/// 單向／雙向防重入保護與冷卻追蹤資源。
///
/// 雙重保護機制：
/// 1. **離區重設鎖定（Exit-Required Guard）**：實體觸發傳送後，會立即鎖定來源觸發器與
///    「所有涵蓋目標落點的觸發器」（例如雙向傳送墊之對向點）。實體必須實際離開該觸發區域，
///    鎖定才會解除；即使站在目標點不動直到冷卻歸零，也不會發生無限來回傳送。
/// 2. **冷卻時間（Cooldown）**：防止實體在觸發區邊界反覆踏入造成高頻抖動傳送。
#[derive(Resource, Debug)]
pub struct TeleporterReentryGuard {
    suppressed: HashMap<Entity, HashSet<TeleporterId>>,
    cooldowns: HashMap<(Entity, TeleporterId), Instant>,
    default_cooldown: Duration,
}

impl Default for TeleporterReentryGuard {
    fn default() -> Self {
        Self::new(Duration::from_millis(DEFAULT_TELEPORTER_COOLDOWN_MS))
    }
}

impl TeleporterReentryGuard {
    /// 建立具指定預設冷卻時間的防重入守衛。
    pub fn new(default_cooldown: Duration) -> Self {
        Self {
            suppressed: HashMap::new(),
            cooldowns: HashMap::new(),
            default_cooldown,
        }
    }

    /// 釋放實體已經離開範圍的觸發器抑制鎖定。
    pub fn release_exited_triggers(
        &mut self,
        entity: Entity,
        registry: &TeleporterTriggerRegistry,
        map: MapFacet,
        x: u16,
        y: u16,
        z: i8,
    ) {
        let Some(set) = self.suppressed.get_mut(&entity) else {
            return;
        };
        set.retain(|id| {
            registry
                .get(*id)
                .is_some_and(|def| def.enabled && def.source.contains(map, x, y, z))
        });
        if set.is_empty() {
            self.suppressed.remove(&entity);
        }
    }

    /// 檢查指定實體對該觸發器是否處於抑制或冷卻狀態。
    pub fn is_blocked(&self, entity: Entity, trigger_id: TeleporterId, now: Instant) -> bool {
        if self
            .suppressed
            .get(&entity)
            .is_some_and(|set| set.contains(&trigger_id))
        {
            return true;
        }
        self.cooldowns
            .get(&(entity, trigger_id))
            .is_some_and(|until| now < *until)
    }

    /// 查詢指定實體目前被抑制的觸發器集合（供診斷與測試驗證）。
    pub fn suppressed_for(&self, entity: Entity) -> Option<&HashSet<TeleporterId>> {
        self.suppressed.get(&entity)
    }

    /// 記錄傳送完成後的防重入保護：
    /// 1. 鎖定來源觸發器與所有涵蓋目標座標的觸發器；
    /// 2. 寫入冷卻到期時間（若冷卻 > 0）。
    pub fn record_teleport(
        &mut self,
        entity: Entity,
        source_id: TeleporterId,
        dest: &TeleporterDestination,
        registry: &TeleporterTriggerRegistry,
        now: Instant,
        cooldown_override_ms: Option<u64>,
    ) {
        let suppressed_set = self.suppressed.entry(entity).or_default();
        suppressed_set.insert(source_id);

        for dest_trigger in registry.triggers_containing(dest.map, dest.x, dest.y, dest.z) {
            suppressed_set.insert(dest_trigger.id);
        }

        let cooldown = match cooldown_override_ms {
            Some(ms) => Duration::from_millis(ms),
            None => self.default_cooldown,
        };
        if !cooldown.is_zero() {
            let until = now + cooldown;
            self.cooldowns.insert((entity, source_id), until);
            for dest_trigger in registry.triggers_containing(dest.map, dest.x, dest.y, dest.z) {
                self.cooldowns.insert((entity, dest_trigger.id), until);
            }
        }
    }

    /// 清理已過期冷卻與不存在於世界中的實體記錄。
    pub fn prune(&mut self, world: &World, now: Instant) {
        self.cooldowns
            .retain(|(entity, _), until| now < *until && world.get_entity(*entity).is_ok());
        self.suppressed
            .retain(|entity, set| !set.is_empty() && world.get_entity(*entity).is_ok());
    }
}

/// Bevy ECS 系統：掃描玩家座標並觸發樓梯、傳送墊與地下城出入口傳送。
pub fn teleporter_trigger_system(world: &mut World) {
    process_teleporter_triggers_at(world, Instant::now());
}

/// 可注入時間戳的觸發處理核心（便於確定性單元測試冷卻邏輯）。
pub fn process_teleporter_triggers_at(world: &mut World, now: Instant) {
    if !world.contains_resource::<TeleporterTriggerRegistry>() {
        return;
    }
    if !world.contains_resource::<TeleporterReentryGuard>() {
        world.init_resource::<TeleporterReentryGuard>();
    }

    let players: Vec<(Entity, MapFacet, u16, u16, i8)> = {
        let mut query = world.query_filtered::<(Entity, &Transform), With<Player>>();
        query
            .iter(world)
            .filter_map(|(entity, transform)| {
                let Ok(map) = MapFacet::from_index(transform.map_id) else {
                    warn!(
                        "傳送觸發器略過無效地圖索引實體 {:?}: map_id={}",
                        entity, transform.map_id
                    );
                    return None;
                };
                let (x, y, z) = transform_to_tile_pos(transform);
                Some((entity, map, x, y, z))
            })
            .collect()
    };

    if players.is_empty() {
        return;
    }

    let mut pending_actions: Vec<(Entity, TeleporterId, TeleporterDestination, Option<u64>)> =
        Vec::new();

    world.resource_scope(|world, registry: Mut<TeleporterTriggerRegistry>| {
        let mut guard = world.resource_mut::<TeleporterReentryGuard>();
        for &(entity, map, x, y, z) in &players {
            guard.release_exited_triggers(entity, &registry, map, x, y, z);

            if let Some(matched) = registry
                .triggers_containing(map, x, y, z)
                .find(|def| !guard.is_blocked(entity, def.id, now))
            {
                pending_actions.push((
                    entity,
                    matched.id,
                    matched.destination,
                    matched.cooldown_ms,
                ));
            }
        }
    });

    for (entity, trigger_id, dest, cooldown_ms) in pending_actions {
        match teleport_entity(world, entity, dest.into()) {
            Ok(outcome) => {
                debug!(
                    "觸發傳送 {:?} ({:?}): {:?} {:?} -> {:?} {:?}",
                    entity,
                    trigger_id,
                    outcome.from_map,
                    outcome.from_pos,
                    outcome.to_map,
                    outcome.to_pos
                );
                world.resource_scope(|world, registry: Mut<TeleporterTriggerRegistry>| {
                    let mut guard = world.resource_mut::<TeleporterReentryGuard>();
                    guard.record_teleport(entity, trigger_id, &dest, &registry, now, cooldown_ms);
                });
            }
            Err(err) => {
                warn!(
                    "傳送觸發器 {:?} 執行失敗 (entity={:?}): {}",
                    trigger_id, entity, err
                );
            }
        }
    }

    world.resource_scope(|world, mut guard: Mut<TeleporterReentryGuard>| {
        guard.prune(world, now);
    });
}

fn transform_to_tile_pos(transform: &Transform) -> (u16, u16, i8) {
    let x = transform.position.x.round().clamp(0.0, f32::from(u16::MAX)) as u16;
    let y = transform.position.y.round().clamp(0.0, f32::from(u16::MAX)) as u16;
    let z = transform
        .position
        .z
        .round()
        .clamp(f32::from(i8::MIN), f32::from(i8::MAX)) as i8;
    (x, y, z)
}

#[derive(Debug, Deserialize)]
struct TomlBoundsSpec {
    map: u8,
    min_x: u16,
    max_x: u16,
    min_y: u16,
    max_y: u16,
    min_z: Option<i8>,
    max_z: Option<i8>,
}

impl TomlBoundsSpec {
    fn to_trigger_bounds(&self) -> Result<TriggerBounds, String> {
        let map = MapFacet::from_index(self.map)
            .map_err(|_| format!("無效的傳送觸發器地圖編號: {}", self.map))?;
        let z_range = match (self.min_z, self.max_z) {
            (Some(min_z), Some(max_z)) => Some((min_z, max_z)),
            (Some(min_z), None) => Some((min_z, i8::MAX)),
            (None, Some(max_z)) => Some((i8::MIN, max_z)),
            (None, None) => None,
        };
        Ok(TriggerBounds::rect(
            map, self.min_x, self.min_y, self.max_x, self.max_y, z_range,
        ))
    }
}

#[derive(Debug, Deserialize)]
struct TomlDestSpec {
    map: u8,
    x: u16,
    y: u16,
    z: i8,
    facing: Option<u8>,
}

impl TomlDestSpec {
    fn to_destination(&self) -> Result<TeleporterDestination, String> {
        let map = MapFacet::from_index(self.map)
            .map_err(|_| format!("無效的傳送目的地地圖編號: {}", self.map))?;
        let mut dest = TeleporterDestination::new(map, self.x, self.y, self.z);
        if let Some(facing) = self.facing {
            dest = dest.with_facing(facing);
        }
        Ok(dest)
    }
}

#[derive(Debug, Deserialize)]
struct TomlSingleTeleporter {
    id: u64,
    name: String,
    kind: String,
    source: TomlBoundsSpec,
    dest: TomlDestSpec,
    cooldown_ms: Option<u64>,
    #[serde(default = "default_enabled_true")]
    enabled: bool,
}

#[derive(Debug, Deserialize)]
struct TomlBidirectionalTeleporter {
    forward_id: u64,
    reverse_id: u64,
    name: String,
    kind: String,
    a: TomlBoundsSpec,
    dest_a_to_b: TomlDestSpec,
    b: TomlBoundsSpec,
    dest_b_to_a: TomlDestSpec,
    cooldown_ms: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
struct TeleporterTomlFile {
    #[serde(default)]
    teleporters: Vec<TomlSingleTeleporter>,
    #[serde(default)]
    bidirectional: Vec<TomlBidirectionalTeleporter>,
}

const fn default_enabled_true() -> bool {
    true
}

fn parse_teleporter_kind_str(raw: &str) -> Result<TeleporterKind, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "teleporter_pad" | "pad" => Ok(TeleporterKind::TeleporterPad),
        "stairs" => Ok(TeleporterKind::Stairs),
        "dungeon_entrance" | "dungeon" | "sewer" => Ok(TeleporterKind::DungeonEntrance),
        other => Err(format!("未知的傳送觸發器類型: {other}")),
    }
}

/// 載入傳送觸發器 TOML 設定檔之結果摘要。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TeleporterLoadOutcome {
    pub registered: usize,
    pub duplicates: usize,
    pub issues: Vec<String>,
}

/// 自 TOML 字串解析並冪等註冊傳送觸發器至 [`TeleporterTriggerRegistry`]。
pub fn apply_teleporter_triggers_from_str(
    world: &mut World,
    content: &str,
) -> Result<TeleporterLoadOutcome, String> {
    let parsed: TeleporterTomlFile =
        toml::from_str(content).map_err(|err| format!("解析傳送觸發器 TOML 失敗: {err}"))?;

    if !world.contains_resource::<TeleporterTriggerRegistry>() {
        world.init_resource::<TeleporterTriggerRegistry>();
    }
    if !world.contains_resource::<TeleporterReentryGuard>() {
        world.init_resource::<TeleporterReentryGuard>();
    }

    let mut outcome = TeleporterLoadOutcome::default();
    let mut registry = world.resource_mut::<TeleporterTriggerRegistry>();

    for item in parsed.bidirectional {
        let kind = match parse_teleporter_kind_str(&item.kind) {
            Ok(kind) => kind,
            Err(err) => {
                outcome.issues.push(format!("{}: {err}", item.name));
                continue;
            }
        };
        let (Ok(bounds_a), Ok(dest_a_to_b), Ok(bounds_b), Ok(dest_b_to_a)) = (
            item.a.to_trigger_bounds(),
            item.dest_a_to_b.to_destination(),
            item.b.to_trigger_bounds(),
            item.dest_b_to_a.to_destination(),
        ) else {
            outcome
                .issues
                .push(format!("{}: 座標或地圖無效", item.name));
            continue;
        };
        let spec = BidirectionalTeleporterSpec {
            forward_id: TeleporterId::new(item.forward_id),
            reverse_id: TeleporterId::new(item.reverse_id),
            name: item.name,
            kind,
            bounds_a,
            dest_a_to_b,
            bounds_b,
            dest_b_to_a,
            cooldown_ms: item.cooldown_ms,
        };
        match registry.register_bidirectional(spec) {
            Ok(()) => outcome.registered += 2,
            Err(TeleporterRegistryError::DuplicateId(_)) => outcome.duplicates += 2,
            Err(err) => outcome.issues.push(err.to_string()),
        }
    }

    for item in parsed.teleporters {
        let kind = match parse_teleporter_kind_str(&item.kind) {
            Ok(kind) => kind,
            Err(err) => {
                outcome.issues.push(format!("{}: {err}", item.name));
                continue;
            }
        };
        let (Ok(source), Ok(destination)) =
            (item.source.to_trigger_bounds(), item.dest.to_destination())
        else {
            outcome
                .issues
                .push(format!("{}: 座標或地圖無效", item.name));
            continue;
        };
        let mut def = TeleporterTriggerDef::new(
            TeleporterId::new(item.id),
            item.name,
            kind,
            source,
            destination,
        )
        .with_enabled(item.enabled);
        if let Some(cooldown_ms) = item.cooldown_ms {
            def = def.with_cooldown_ms(cooldown_ms);
        }
        match registry.register(def) {
            Ok(()) => outcome.registered += 1,
            Err(TeleporterRegistryError::DuplicateId(_)) => outcome.duplicates += 1,
            Err(err) => outcome.issues.push(err.to_string()),
        }
    }

    info!(
        "🌀 傳送觸發器載入：註冊 {}，重複 {}，問題 {}",
        outcome.registered,
        outcome.duplicates,
        outcome.issues.len()
    );
    Ok(outcome)
}

/// 自 TOML 檔案讀取並冪等註冊傳送觸發器至世界。
pub fn apply_teleporter_triggers_from_toml(
    world: &mut World,
    path: &Path,
) -> Result<TeleporterLoadOutcome, String> {
    let content = std::fs::read_to_string(path)
        .map_err(|err| format!("讀取 {} 失敗: {err}", path.display()))?;
    apply_teleporter_triggers_from_str(world, &content)
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::Vec3;

    use crate::core::ecs::components::Mobile;
    use crate::core::ecs::systems::movement::Movement;
    use crate::core::ecs::systems::region_notice::RegionRegistryResource;
    use crate::core::ecs::systems::teleport::MapRegistryResource;
    use crate::core::entity_mapping::EntityMappingManager;
    use crate::core::map::MapRegistry;
    use crate::core::network_bridge::{
        DEFAULT_AOI_VIEW_RADIUS, EcsNetworkBridge, EcsToNetEvent, NetToEcsCommand, SessionId,
        SessionLink, UoAppearance,
    };
    use crate::core::region::RegionRegistry;
    use crate::core::spatial::system::SpatialIndex;

    fn setup_world_with_player(
        map: MapFacet,
        x: u16,
        y: u16,
        z: i8,
    ) -> (World, Entity, tokio::sync::mpsc::Receiver<EcsToNetEvent>) {
        let mut world = World::new();
        let (_in_tx, in_rx) = tokio::sync::mpsc::channel::<NetToEcsCommand>(32);
        let mut bridge = EcsNetworkBridge::new(in_rx, 32);
        let (tx, rx) = tokio::sync::mpsc::channel::<EcsToNetEvent>(64);
        let session_id = SessionId(1);
        let addr = "127.0.0.1:2593".parse().expect("合法位址");
        bridge.register_session(session_id, addr, tx);
        if let Some(entry) = bridge.session_entry_mut(session_id) {
            entry.player_serial = Some(0x0000_0001);
        }

        let spatial = SpatialIndex::new(16.0);

        world.insert_resource(bridge);
        world.insert_resource(spatial);
        world.insert_resource(EntityMappingManager::new());
        world.insert_resource(MapRegistryResource(MapRegistry::new()));
        world.insert_resource(RegionRegistryResource(RegionRegistry::new()));
        world.insert_resource(TeleporterTriggerRegistry::new());
        world.insert_resource(TeleporterReentryGuard::default());

        let player = world
            .spawn((
                Mobile::default(),
                Player::default(),
                Movement::default(),
                Transform::new(
                    Vec3::new(f32::from(x), f32::from(y), f32::from(z)),
                    map.as_u8(),
                    0,
                ),
                SessionLink {
                    session_id,
                    player_serial: 0x0000_0001,
                    persistent_entity_id: 1,
                },
                UoAppearance::default(),
            ))
            .id();

        if let Some(spatial) = world.get_resource_mut::<SpatialIndex>() {
            spatial
                .grid_mut()
                .insert(player, (f32::from(x), f32::from(y)));
            spatial
                .aoi_mut()
                .add_entity(player, (f32::from(x), f32::from(y)));
            spatial.aoi_mut().add_player(
                player,
                (f32::from(x), f32::from(y)),
                DEFAULT_AOI_VIEW_RADIUS as f32,
            );
        }

        (world, player, rx)
    }

    fn move_player(world: &mut World, player: Entity, map: MapFacet, x: u16, y: u16, z: i8) {
        if let Some(mut transform) = world.get_mut::<Transform>(player) {
            transform.map_id = map.as_u8();
            transform.position = Vec3::new(f32::from(x), f32::from(y), f32::from(z));
        }
    }

    fn player_pos(world: &World, player: Entity) -> (MapFacet, u16, u16, i8) {
        let t = world
            .get::<Transform>(player)
            .expect("玩家應具備 Transform 組件");
        let map = MapFacet::from_index(t.map_id).expect("應為合法地圖索引");
        let (x, y, z) = transform_to_tile_pos(t);
        (map, x, y, z)
    }

    #[test]
    fn teleporter_pad_one_way_triggers_on_step() {
        let (mut world, player, _rx) = setup_world_with_player(MapFacet::Felucca, 1000, 1000, 0);
        let pad_id = TeleporterId::new(1);

        {
            let mut reg = world.resource_mut::<TeleporterTriggerRegistry>();
            reg.register(TeleporterTriggerDef::new(
                pad_id,
                "Britain Magic Pad",
                TeleporterKind::TeleporterPad,
                TriggerBounds::single_tile(MapFacet::Felucca, 1005, 1005, None),
                TeleporterDestination::new(MapFacet::Felucca, 1500, 1500, 5).with_facing(4),
            ))
            .expect("註冊單向傳送墊應成功");
        }

        let t0 = Instant::now();
        process_teleporter_triggers_at(&mut world, t0);
        assert_eq!(
            player_pos(&world, player),
            (MapFacet::Felucca, 1000, 1000, 0)
        );

        // 踏入傳送墊
        move_player(&mut world, player, MapFacet::Felucca, 1005, 1005, 0);
        process_teleporter_triggers_at(&mut world, t0 + Duration::from_millis(100));
        assert_eq!(
            player_pos(&world, player),
            (MapFacet::Felucca, 1500, 1500, 5)
        );
        assert_eq!(world.get::<Transform>(player).map(|t| t.facing), Some(4));
    }

    #[test]
    fn dungeon_entrance_bidirectional_prevents_infinite_ping_pong() {
        let (mut world, player, _rx) = setup_world_with_player(MapFacet::Felucca, 1298, 1080, 0);

        {
            let mut reg = world.resource_mut::<TeleporterTriggerRegistry>();
            reg.register_bidirectional(BidirectionalTeleporterSpec {
                forward_id: TeleporterId::new(10),
                reverse_id: TeleporterId::new(11),
                name: "Despise Entrance".to_string(),
                kind: TeleporterKind::DungeonEntrance,
                bounds_a: TriggerBounds::rect(MapFacet::Felucca, 1300, 1080, 1302, 1082, None),
                dest_a_to_b: TeleporterDestination::new(MapFacet::Felucca, 5577, 630, 0),
                // 出口觸發區域恰好包含目標點 (5577, 630)
                bounds_b: TriggerBounds::rect(MapFacet::Felucca, 5576, 629, 5578, 631, None),
                dest_b_to_a: TeleporterDestination::new(MapFacet::Felucca, 1301, 1081, 0),
                cooldown_ms: Some(500),
            })
            .expect("註冊雙向地下城出入口應成功");
        }

        let t0 = Instant::now();
        // 踏入入口 -> 傳送至地下城內部 (5577, 630)
        move_player(&mut world, player, MapFacet::Felucca, 1301, 1081, 0);
        process_teleporter_triggers_at(&mut world, t0);
        assert_eq!(
            player_pos(&world, player),
            (MapFacet::Felucca, 5577, 630, 0)
        );

        // 連續執行多次 Tick（包含已超過冷卻時間 500ms 後），因未離開出口觸發範圍，絕不應來回傳送
        for step in 1..=10 {
            process_teleporter_triggers_at(&mut world, t0 + Duration::from_secs(step));
            assert_eq!(
                player_pos(&world, player),
                (MapFacet::Felucca, 5577, 630, 0),
                "未離區不應於第 {step} 次 tick 被傳回入口"
            );
        }

        // 先走出出口觸發範圍 (5585, 630)
        move_player(&mut world, player, MapFacet::Felucca, 5585, 630, 0);
        process_teleporter_triggers_at(&mut world, t0 + Duration::from_secs(11));
        assert_eq!(
            player_pos(&world, player),
            (MapFacet::Felucca, 5585, 630, 0)
        );

        // 再次踏入出口範圍 -> 應正常傳回地面入口 (1301, 1081)，且同樣不會立刻彈回地下城
        move_player(&mut world, player, MapFacet::Felucca, 5577, 630, 0);
        process_teleporter_triggers_at(&mut world, t0 + Duration::from_secs(12));
        assert_eq!(
            player_pos(&world, player),
            (MapFacet::Felucca, 1301, 1081, 0)
        );

        process_teleporter_triggers_at(&mut world, t0 + Duration::from_secs(20));
        assert_eq!(
            player_pos(&world, player),
            (MapFacet::Felucca, 1301, 1081, 0)
        );
    }

    #[test]
    fn stairs_respect_z_range_and_cross_map_transfer() {
        let (mut world, player, _rx) = setup_world_with_player(MapFacet::Trammel, 2000, 2000, 0);

        {
            let mut reg = world.resource_mut::<TeleporterTriggerRegistry>();
            reg.register(TeleporterTriggerDef::new(
                TeleporterId::new(20),
                "Upper Floor Stairs",
                TeleporterKind::Stairs,
                TriggerBounds::single_tile(MapFacet::Trammel, 2000, 2000, Some((18, 22))),
                TeleporterDestination::new(MapFacet::Malas, 1000, 1000, 0),
            ))
            .expect("註冊樓梯觸發器應成功");
        }

        let t0 = Instant::now();
        // Z=0 不在 18..=22 範圍內，不應觸發
        process_teleporter_triggers_at(&mut world, t0);
        assert_eq!(
            player_pos(&world, player),
            (MapFacet::Trammel, 2000, 2000, 0)
        );

        // 上樓至 Z=20 符合高度範圍，應跨圖傳送至 Malas
        move_player(&mut world, player, MapFacet::Trammel, 2000, 2000, 20);
        process_teleporter_triggers_at(&mut world, t0 + Duration::from_secs(1));
        assert_eq!(player_pos(&world, player), (MapFacet::Malas, 1000, 1000, 0));
    }

    #[test]
    fn cooldown_blocks_rapid_reentry_even_after_exiting() {
        let (mut world, player, _rx) = setup_world_with_player(MapFacet::Felucca, 500, 500, 0);

        {
            let mut reg = world.resource_mut::<TeleporterTriggerRegistry>();
            reg.register(
                TeleporterTriggerDef::new(
                    TeleporterId::new(30),
                    "Cooldown Pad",
                    TeleporterKind::TeleporterPad,
                    TriggerBounds::single_tile(MapFacet::Felucca, 501, 500, None),
                    TeleporterDestination::new(MapFacet::Felucca, 510, 500, 0),
                )
                .with_cooldown_ms(2000),
            )
            .expect("註冊冷卻測試傳送墊應成功");
        }

        let t0 = Instant::now();
        // 首次踏入觸發
        move_player(&mut world, player, MapFacet::Felucca, 501, 500, 0);
        process_teleporter_triggers_at(&mut world, t0);
        assert_eq!(player_pos(&world, player), (MapFacet::Felucca, 510, 500, 0));

        // 500ms 後離區並立刻再次踏入（尚未超過 2000ms 冷卻）
        move_player(&mut world, player, MapFacet::Felucca, 502, 500, 0);
        process_teleporter_triggers_at(&mut world, t0 + Duration::from_millis(400));
        move_player(&mut world, player, MapFacet::Felucca, 501, 500, 0);
        process_teleporter_triggers_at(&mut world, t0 + Duration::from_millis(500));
        assert_eq!(player_pos(&world, player), (MapFacet::Felucca, 501, 500, 0));

        // 冷卻到期（>= 2000ms）後應可再次觸發
        process_teleporter_triggers_at(&mut world, t0 + Duration::from_millis(2100));
        assert_eq!(player_pos(&world, player), (MapFacet::Felucca, 510, 500, 0));
    }

    #[test]
    fn registry_rejects_duplicate_and_same_pair_ids() {
        let mut reg = TeleporterTriggerRegistry::new();
        let def = TeleporterTriggerDef::new(
            TeleporterId::new(1),
            "Pad 1",
            TeleporterKind::TeleporterPad,
            TriggerBounds::single_tile(MapFacet::Felucca, 10, 10, None),
            TeleporterDestination::new(MapFacet::Felucca, 20, 20, 0),
        );
        assert!(reg.register(def.clone()).is_ok());
        assert_eq!(
            reg.register(def),
            Err(TeleporterRegistryError::DuplicateId(TeleporterId::new(1)))
        );

        let same_pair = BidirectionalTeleporterSpec {
            forward_id: TeleporterId::new(2),
            reverse_id: TeleporterId::new(2),
            name: "Invalid Pair".to_string(),
            kind: TeleporterKind::Stairs,
            bounds_a: TriggerBounds::single_tile(MapFacet::Felucca, 30, 30, None),
            dest_a_to_b: TeleporterDestination::new(MapFacet::Felucca, 40, 40, 0),
            bounds_b: TriggerBounds::single_tile(MapFacet::Felucca, 40, 40, None),
            dest_b_to_a: TeleporterDestination::new(MapFacet::Felucca, 30, 30, 0),
            cooldown_ms: None,
        };
        assert_eq!(
            reg.register_bidirectional(same_pair),
            Err(TeleporterRegistryError::SamePairIds(TeleporterId::new(2)))
        );
    }

    #[test]
    fn covetous_entrance_teleports_to_covetous_interior_not_despise() {
        let (mut world, player, _rx) = setup_world_with_player(MapFacet::Felucca, 2499, 918, 0);

        for content in [
            include_str!("../../../../data/world/felucca/teleporters.toml"),
            include_str!("../../../../data/world/trammel/teleporters.toml"),
            include_str!("../../../../data/world/ilshenar/teleporters.toml"),
        ] {
            let outcome = apply_teleporter_triggers_from_str(&mut world, content)
                .expect("teleporters.toml 應可正常解析");
            assert_eq!(outcome.duplicates, 0, "不應存在重複傳送器 ID");
            assert!(
                outcome.issues.is_empty(),
                "載入傳送器不應有設定問題: {:?}",
                outcome.issues
            );
        }

        let t0 = Instant::now();

        // 1. Covetous 入口上方山體高層 Z=30 不得誤觸發
        move_player(&mut world, player, MapFacet::Felucca, 2499, 916, 30);
        process_teleporter_triggers_at(&mut world, t0);
        assert_eq!(
            player_pos(&world, player),
            (MapFacet::Felucca, 2499, 916, 30),
            "Covetous 入口上方山體高層 Z=30 不得觸發洞口傳送"
        );

        // 2. Covetous 入口三格分別跳轉至 Covetous 內部，絕不誤送至 Despise (5578, 635)
        for (idx, (sx, dx, dz)) in [(2498, 5455, 0), (2499, 5456, 0), (2500, 5457, 3)]
            .into_iter()
            .enumerate()
        {
            let tick = t0 + Duration::from_secs((idx as u64 + 1) * 2);
            move_player(&mut world, player, MapFacet::Felucca, sx, 916, 0);
            process_teleporter_triggers_at(&mut world, tick);
            let pos = player_pos(&world, player);
            assert_ne!(
                (pos.1, pos.2),
                (5578, 635),
                "Covetous 入口 ({sx}, 916) 不得誤傳送至 Despise 落點 (5578, 635)"
            );
            assert_eq!(
                pos,
                (MapFacet::Felucca, dx, 1864, dz),
                "Covetous 入口 ({sx}, 916) 應跳轉至 Covetous 內部 ({dx}, 1864, {dz})"
            );
        }

        // 3. Despise 洞口格 (1296, 1080, 0) 由 ServUO 階梯 100111/100112 跳轉至 Despise 洞內 (5588, 630, 30)
        move_player(&mut world, player, MapFacet::Felucca, 1296, 1080, 0);
        process_teleporter_triggers_at(&mut world, t0 + Duration::from_secs(10));
        assert_eq!(
            player_pos(&world, player),
            (MapFacet::Felucca, 5588, 630, 30),
            "Despise 洞口格應跳轉至 Despise 洞內 (5588, 630, 30)"
        );

        // 4. Shame 洞外道路 (512, 1562, 0) 不提前觸發，真正階梯 (513, 1559, 0) 跳轉至 (5395, 127, 0)
        move_player(&mut world, player, MapFacet::Felucca, 512, 1562, 0);
        process_teleporter_triggers_at(&mut world, t0 + Duration::from_secs(12));
        assert_eq!(
            player_pos(&world, player),
            (MapFacet::Felucca, 512, 1562, 0),
            "Shame 洞外接近格 (512, 1562) 不得提前觸發傳送"
        );
        move_player(&mut world, player, MapFacet::Felucca, 513, 1559, 0);
        process_teleporter_triggers_at(&mut world, t0 + Duration::from_secs(13));
        assert_eq!(
            player_pos(&world, player),
            (MapFacet::Felucca, 5395, 127, 0),
            "Shame 階梯 (513, 1559) 應跳轉至 (5395, 127, 0)"
        );

        // 5. T 大陸既有 Covetous 跳轉不受影響
        move_player(&mut world, player, MapFacet::Trammel, 2499, 916, 0);
        process_teleporter_triggers_at(&mut world, t0 + Duration::from_secs(15));
        assert_eq!(
            player_pos(&world, player),
            (MapFacet::Trammel, 5456, 1864, 0),
            "Trammel Covetous 入口應維持既有跳轉"
        );
    }

    #[test]
    fn despise_entrance_does_not_trigger_outside_cave_mouth() {
        let (mut world, player, _rx) = setup_world_with_player(MapFacet::Felucca, 1301, 1080, 0);
        let content = include_str!("../../../../data/world/felucca/teleporters.toml");
        let outcome = apply_teleporter_triggers_from_str(&mut world, content)
            .expect("felucca/teleporters.toml 應可正常解析");
        assert_eq!(outcome.duplicates, 0);
        assert!(outcome.issues.is_empty());

        let t0 = Instant::now();

        // 1. 洞外接近格與洞口南北側山壁皆不得觸發傳送
        for (idx, (ox, oy)) in [
            (1301, 1078),
            (1300, 1080),
            (1299, 1080),
            (1298, 1080),
            (1298, 1081),
            (1297, 1080),
            (1297, 1081),
            (1297, 1082),
            (1296, 1079),
            (1296, 1083),
        ]
        .into_iter()
        .enumerate()
        {
            let tick = t0 + Duration::from_secs(idx as u64 + 1);
            move_player(&mut world, player, MapFacet::Felucca, ox, oy, 0);
            process_teleporter_triggers_at(&mut world, tick);
            assert_eq!(
                player_pos(&world, player),
                (MapFacet::Felucca, ox, oy, 0),
                "Despise 洞外接近格 ({ox}, {oy}) 不得觸發傳送"
            );
        }

        // 2. 走入真正洞口三格 (1296, 1080..=1082) 應由 ServUO 階梯 100109-100114 傳送至 (5588, 630..=632, 30)，且不再出現 (5578, 635)
        for (idx, (ey, dy)) in [(1080, 630), (1081, 631), (1082, 632)]
            .into_iter()
            .enumerate()
        {
            let tick = t0 + Duration::from_secs(20 + (idx as u64) * 2);
            move_player(&mut world, player, MapFacet::Felucca, 1296, ey, 0);
            process_teleporter_triggers_at(&mut world, tick);
            let pos = player_pos(&world, player);
            assert_ne!(
                (pos.1, pos.2),
                (5578, 635),
                "Despise 洞口格 (1296, {ey}) 不得再傳送至已移除的樣板落點 (5578, 635)"
            );
            assert_eq!(
                pos,
                (MapFacet::Felucca, 5588, dy, 30),
                "Despise 洞口格 (1296, {ey}) 應傳送至 (5588, {dy}, 30)"
            );
        }

        // 3. 洞內階梯 (5588, 630..=632, 30) 應可返回洞口 (1296, 1080..=1082, 0)，且已刪除的 1004 區間 (5578, 637, 30) 不再觸發
        move_player(&mut world, player, MapFacet::Felucca, 5578, 637, 30);
        process_teleporter_triggers_at(&mut world, t0 + Duration::from_secs(30));
        assert_eq!(
            player_pos(&world, player),
            (MapFacet::Felucca, 5578, 637, 30),
            "已刪除的 Despise 1004 區間 (5578, 637, 30) 不得觸發傳送"
        );
        for (idx, (by, ay)) in [(630, 1080), (631, 1081), (632, 1082)]
            .into_iter()
            .enumerate()
        {
            let tick = t0 + Duration::from_secs(32 + (idx as u64) * 2);
            move_player(&mut world, player, MapFacet::Felucca, 5588, by, 30);
            process_teleporter_triggers_at(&mut world, tick);
            assert_eq!(
                player_pos(&world, player),
                (MapFacet::Felucca, 1296, ay, 0),
                "Despise 洞內階梯 (5588, {by}) 應傳送回 (1296, {ay}, 0)"
            );
        }
    }
}
