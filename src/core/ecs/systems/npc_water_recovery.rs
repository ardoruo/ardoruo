//! 陸地 NPC 異常水域位置自癒（載入期校正與執行期歸巢傳送）。
//!
//! 舊版漏洞可能將陸地生物寫入海面座標；本模組提供：
//! - [`recover_land_npc_position`]：單一實體的嚴格可站立驗證、Home 遷移與歸巢傳送。
//! - [`recover_all_land_npcs`]：啟動載入後的一次性全量校正。
//! - [`npc_water_recovery_system`]：低頻率巡檢（預設每 3 秒），避免每 Tick 全量掃描。

use bevy_ecs::prelude::*;
use glam::Vec3;
use std::collections::HashMap;
use std::time::{Duration, Instant};
use tracing::warn;

use crate::core::asset_manager::SharedAssetManager;
use crate::core::ecs::components::{Mobile, Player, Transform};
use crate::core::ecs::systems::ai::{AIController, Behavior, HomePosition};
use crate::core::ecs::systems::gm_world_ops::persist_entity_async;
use crate::core::ecs::systems::monster_ai::{MonsterAiConfig, MonsterAiState};
use crate::core::ecs::systems::ship_plank::OnShipComponent;
use crate::core::ecs::systems::spawner::{classify_creature_habitat, is_spawn_tile_clear};
use crate::core::network_bridge::UoAppearance;

/// 執行期巡檢間隔（Ticks 之外以實際時間節流，避免每 Tick 掃描全部 NPC）。
const RECOVERY_CHECK_INTERVAL: Duration = Duration::from_secs(3);
/// Home 非法時向外環狀搜尋合法陸地格的最大半徑。
const HOME_SEARCH_RADIUS: u16 = 16;
/// 完全找不到合法陸地時的實體重試冷卻，避免海面孤兒每輪重複環狀掃描。
const UNRESOLVABLE_RETRY_INTERVAL: Duration = Duration::from_secs(60);
/// 成功歸巢／遷移後的短期冷卻：傳送落點雖已通過 `is_land_standable` 驗證，仍防範
/// 擊退、腳本傳送等其他系統再度把 NPC 推回非法格時，每輪巡檢（3 秒）反覆傳送
/// 造成乒乓循環與日誌洗版（實機日誌曾出現同一批 NPC 每 6 秒被反覆拉回）。
const RECOVERED_RECHECK_INTERVAL: Duration = Duration::from_secs(30);

/// 單一實體自癒結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LandNpcRecoveryOutcome {
    /// 位置與 Home 皆合法，無需處理。
    Unchanged,
    /// 已修正座標或 Home 並派發持久化。
    Recovered,
    /// 位於非法水域且 Home 周邊找不到合法陸地。
    Unresolvable,
}

#[derive(Resource, Debug)]
struct NpcWaterRecoveryClock {
    last_check: Instant,
    retry_at: HashMap<Entity, Instant>,
}

/// 嚴格判定陸地生物於 `(x, y, z)` 是否具備合法可站立表面。
fn is_land_standable(assets: &SharedAssetManager, map_id: u8, x: u16, y: u16, z: i8) -> bool {
    assets.0.is_land_standable_at(map_id, x, y, z)
        && is_spawn_tile_clear(&assets.0, map_id, x, y, z)
}

/// 自 `center` 起由內向外環狀搜尋最近合法陸地格，回傳 `(x, y, z)`。
fn find_nearest_land_tile(
    assets: &SharedAssetManager,
    map_id: u8,
    center_x: i32,
    center_y: i32,
    fallback_z: i8,
    max_radius: u16,
) -> Option<(u16, u16, i8)> {
    let try_tile = |tx: i32, ty: i32| -> Option<(u16, u16, i8)> {
        let ux = u16::try_from(tx).ok()?;
        let uy = u16::try_from(ty).ok()?;
        // 先以呼叫端提示高度解析；提示高度可能來自非法的空中／海面座標（例如 z=10 的
        // 懸浮 NPC），此時改以地面高度 0 重新解析，避免把回聲高度當成唯一可站立表面。
        //
        // 為何要試兩次（R2-2 語義確認）：`try_resolve_spawn_z` 只會回傳**真實可站立表面**
        // 中「離 hint 最近」的那一個（asset_manager.rs:2776-2783 `collect_spawn_surfaces`
        // 以 `effective_fallback` 過濾後取最近），不會回傳 hint 本身。因此換 hint 會改變
        // 候選表面集合（例如碼頭同格有 z=-2 木板與 z=0 石板），兩次解析互補而非重複。
        for fallback in [fallback_z, 0] {
            let Some(z) = assets.0.try_resolve_spawn_z(map_id, ux, uy, fallback) else {
                continue;
            };
            if is_land_standable(assets, map_id, ux, uy, z) {
                return Some((ux, uy, z));
            }
        }
        None
    };

    if let Some(position) = try_tile(center_x, center_y) {
        return Some(position);
    }
    for radius in 1..=i32::from(max_radius) {
        for dx in -radius..=radius {
            for dy in -radius..=radius {
                if dx.abs().max(dy.abs()) != radius {
                    continue;
                }
                if let Some(position) = try_tile(center_x + dx, center_y + dy) {
                    return Some(position);
                }
            }
        }
    }
    None
}

/// 校正單一陸地 NPC：目前位於非法水域時傳送回合法 Home；Home 本身非法時先遷移 Home。
///
/// 回傳 `true` 表示座標或 Home 已被修正並派發持久化快照。
pub fn try_recover_land_npc_position(
    world: &mut World,
    entity: Entity,
    search_radius: u16,
) -> LandNpcRecoveryOutcome {
    if world.get::<Player>(entity).is_some() || world.get::<OnShipComponent>(entity).is_some() {
        return LandNpcRecoveryOutcome::Unchanged;
    }
    let Some(transform) = world.get::<Transform>(entity).cloned() else {
        return LandNpcRecoveryOutcome::Unchanged;
    };
    let config = world.get::<MonsterAiConfig>(entity).cloned();
    let home_component = world.get::<HomePosition>(entity).cloned();
    if config.is_none() && home_component.is_none() {
        return LandNpcRecoveryOutcome::Unchanged;
    }

    let habitat = config.as_ref().map_or_else(
        || {
            let body_id = world
                .get::<UoAppearance>(entity)
                .map_or(0, |appearance| appearance.body_type);
            let name = world
                .get::<Mobile>(entity)
                .and_then(|mobile| mobile.name_mod.as_deref())
                .unwrap_or_default();
            classify_creature_habitat(body_id, name)
        },
        MonsterAiConfig::habitat,
    );
    if habitat.can_swim() {
        return LandNpcRecoveryOutcome::Unchanged;
    }

    let Some(assets) = world.get_resource::<SharedAssetManager>().cloned() else {
        return LandNpcRecoveryOutcome::Unchanged;
    };

    let map_id = transform.map_id;
    let current_x = transform.position.x.round() as i32;
    let current_y = transform.position.y.round() as i32;
    let current_z = transform
        .position
        .z
        .round()
        .clamp(f32::from(i8::MIN), f32::from(i8::MAX)) as i8;

    let home = config
        .as_ref()
        .map(|config| (config.home_x(), config.home_y()))
        .or_else(|| {
            home_component.as_ref().and_then(|home| {
                let hx = u16::try_from(home.position.0.round() as i32).ok()?;
                let hy = u16::try_from(home.position.1.round() as i32).ok()?;
                Some((hx, hy))
            })
        });
    // 無法解析 Home（無 MonsterAiConfig 且無合法 HomePosition）時**不得**以 (0,0) 冒充：
    // 地圖原點可能位於海面，會讓「Home 非法」分支把 NPC 的 Home 誤遷到原點附近並觸發持久化。
    // 此情況視為「沒有可校正的 Home」，只做「目前位置非法 → 就近歸巢」的復原。
    let home_is_known = home.is_some();
    let (home_x, home_y) = home.unwrap_or((0, 0));

    let current_valid = u16::try_from(current_x)
        .ok()
        .zip(u16::try_from(current_y).ok())
        .is_some_and(|(x, y)| is_land_standable(&assets, map_id, x, y, current_z));

    // 由 Home（或目前位置）向外搜尋合法陸地；第一輪失敗時改用擴大半徑再試一次，
    // 避免 Home 深處外海（略超出 `search_radius`）的陸地 NPC 每輪都被判為 Unresolvable
    // 而永久滯留海面。
    let expanded_radius = search_radius.saturating_mul(2);
    let search_land = |center_x: i32, center_y: i32| -> Option<(u16, u16, i8)> {
        find_nearest_land_tile(&assets, map_id, center_x, center_y, current_z, search_radius)
            .or_else(|| {
                find_nearest_land_tile(
                    &assets,
                    map_id,
                    center_x,
                    center_y,
                    current_z,
                    expanded_radius,
                )
            })
    };

    let relocated_home = if home_is_known {
        search_land(i32::from(home_x), i32::from(home_y))
    } else {
        None
    };
    let home_is_valid = !home_is_known
        || relocated_home
            .as_ref()
            .is_some_and(|&(x, y, _)| (x, y) == (home_x, home_y));
    let valid_home = if home_is_valid {
        relocated_home
    } else {
        None
    };
    // Home 本身在海面且其周邊（含擴大半徑）找不到合法陸地時，改以目前所在位置向外搜尋，
    // 避免 Home 深處外海（>search_radius）的陸地 NPC 永遠被判為 Unresolvable 而滯留海面。
    let relocated_current = if relocated_home.is_none() && !current_valid {
        search_land(current_x, current_y)
    } else {
        None
    };

    let mut changed = false;
    if !home_is_valid && let Some((x, y, _)) = relocated_home.or(relocated_current) {
        if let Some(mut config) = world.get_mut::<MonsterAiConfig>(entity) {
            config.relocate_home(x, y);
        }
        if let Some(mut home) = world.get_mut::<HomePosition>(entity) {
            home.position = (f32::from(x), f32::from(y));
            home.map_id = map_id;
        }
        changed = true;
        warn!(
            "🏝️ 陸地 NPC {entity:?} 的 Home ({home_x}, {home_y}, map={map_id}) 非法，已遷移至 ({x}, {y})"
        );
    }

    if !current_valid {
        let destination = valid_home.or(relocated_home).or(relocated_current);
        let Some((target_x, target_y, target_z)) = destination else {
            warn!(
                "⚠️ 陸地 NPC {entity:?} 位於非法水域 ({current_x}, {current_y}, {current_z}, map={map_id})，Home 半徑 {search_radius} 內找不到合法陸地，暫不傳送"
            );
            return LandNpcRecoveryOutcome::Unresolvable;
        };

        if let Some(mut transform) = world.get_mut::<Transform>(entity) {
            transform.position = Vec3::new(
                f32::from(target_x),
                f32::from(target_y),
                f32::from(target_z),
            );
            transform.map_id = map_id;
        }
        if let Some(mut mobile) = world.get_mut::<Mobile>(entity) {
            mobile.stop_moving();
        }
        if let Some(mut state) = world.get_mut::<MonsterAiState>(entity) {
            state.reset_after_recovery();
        }
        if let Some(mut controller) = world.get_mut::<AIController>(entity) {
            controller.current_behavior = Behavior::Idle;
        }
        changed = true;
        warn!(
            "🚑 陸地 NPC {entity:?} 自非法水域 ({current_x}, {current_y}, {current_z}, map={map_id}) 歸巢傳送至 ({target_x}, {target_y}, {target_z})"
        );
    }

    // Home 仍指向非法座標且周邊（含擴大半徑）找不到任何陸地：即使 NPC 目前站得住，
    // 也回報 Unresolvable 讓巡檢系統套用重試冷卻，避免每輪重複 32 格環狀掃描。
    if !home_is_valid && !changed {
        warn!(
            "⚠️ 陸地 NPC {entity:?} 的 Home ({home_x}, {home_y}, map={map_id}) 非法，半徑 {expanded_radius} 內找不到合法陸地，暫不遷移"
        );
        return LandNpcRecoveryOutcome::Unresolvable;
    }

    if changed {
        persist_entity_async(world, entity);
        LandNpcRecoveryOutcome::Recovered
    } else {
        LandNpcRecoveryOutcome::Unchanged
    }
}

/// 校正單一陸地 NPC，回傳是否已修正座標或 Home。
pub fn recover_land_npc_position(world: &mut World, entity: Entity, search_radius: u16) -> bool {
    try_recover_land_npc_position(world, entity, search_radius)
        == LandNpcRecoveryOutcome::Recovered
}

/// 收集需要水域自癒檢查的陸地 NPC（具 `MonsterAiConfig` 或 `HomePosition`）。
fn collect_recovery_candidates(world: &mut World) -> Vec<Entity> {
    let mut query = world.query_filtered::<Entity, (
        With<Mobile>,
        Without<Player>,
        Without<OnShipComponent>,
        Or<(With<MonsterAiConfig>, With<HomePosition>)>,
    )>();
    query.iter(world).collect()
}

/// 啟動載入後的一次性全量校正，回傳實際修正的實體數。
pub fn recover_all_land_npcs(world: &mut World) -> usize {
    collect_recovery_candidates(world)
        .into_iter()
        .filter(|&entity| {
            try_recover_land_npc_position(world, entity, HOME_SEARCH_RADIUS)
                == LandNpcRecoveryOutcome::Recovered
        })
        .count()
}

/// 低頻率執行期巡檢系統：陸地 NPC 位於非法水域或 Home 非法時自動歸巢並同步持久化。
pub fn npc_water_recovery_system(world: &mut World) {
    let now = Instant::now();
    let mut clock = world
        .remove_resource::<NpcWaterRecoveryClock>()
        .unwrap_or(NpcWaterRecoveryClock {
            last_check: now,
            retry_at: HashMap::new(),
        });
    if now.duration_since(clock.last_check) < RECOVERY_CHECK_INTERVAL {
        world.insert_resource(clock);
        return;
    }
    clock.last_check = now;
    clock
        .retry_at
        .retain(|entity, retry_at| *retry_at > now && world.get_entity(*entity).is_ok());

    for entity in collect_recovery_candidates(world) {
        if clock.retry_at.get(&entity).is_some_and(|&at| at > now) {
            continue;
        }
        match try_recover_land_npc_position(world, entity, HOME_SEARCH_RADIUS) {
            LandNpcRecoveryOutcome::Unresolvable => {
                clock
                    .retry_at
                    .insert(entity, now + UNRESOLVABLE_RETRY_INTERVAL);
            }
            LandNpcRecoveryOutcome::Recovered => {
                // 歸巢傳送／Home 遷移後套用短期冷卻，避免殘餘路徑（擊退、腳本傳送等）
                // 再度把 NPC 推回非法格時每 3 秒反覆傳送。
                clock
                    .retry_at
                    .insert(entity, now + RECOVERED_RECHECK_INTERVAL);
            }
            LandNpcRecoveryOutcome::Unchanged => {
                clock.retry_at.remove(&entity);
            }
        }
    }
    world.insert_resource(clock);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::asset_manager::{
        AssetManager, LandTileSample, MemoryTerrain, MoveStepResolution, StaticTileSample,
        TileColumn, tile_flags,
    };
    use crate::core::ecs::systems::monster_ai::resolve_land_step_z;
    use crate::core::ecs::systems::spawner::CreatureHabitat;
    use crate::core::region::MapFacet;
    use crate::core::network_bridge::UoAppearance;
    use crate::core::world_deco_loader::import_statics_cfg_to_index;
    fn water_tile() -> TileColumn {
        TileColumn {
            land: LandTileSample {
                terrain_id: 0x00A8,
                z: -5,
                flags: tile_flags::WET,
            },
            statics: Vec::new(),
        }
    }

    fn terrain_with_water_at(x: u16, y: u16) -> SharedAssetManager {
        let terrain = MemoryTerrain::new()
            .with_flat_map(0, 32, 32, 0)
            .with_tile(0, x, y, water_tile());
        SharedAssetManager(AssetManager::from_memory_terrain(terrain))
    }

    fn spawn_land_npc(world: &mut World, x: f32, y: f32, z: f32, home: (u16, u16)) -> Entity {
        world
            .spawn((
                Transform::new(Vec3::new(x, y, z), 0, 0),
                Mobile::default(),
                UoAppearance {
                    body_type: 0x0190,
                    ..UoAppearance::default()
                },
                MonsterAiConfig::with_defaults(home.0, home.1, 0, 8, false).expect("AI config"),
                MonsterAiState::default(),
            ))
            .id()
    }


    /// R2-1 回歸：`HomePosition` 存在但座標無法轉成 `u16`（例如負值）時，舊碼以 `(0, 0)`
    /// 冒充 Home，會把 NPC 的 Home 遷到地圖原點並觸發持久化；落水的 NPC 也會被傳送到原點。
    /// 新碼視為「Home 不可解析」：不遷移 Home、不改寫元件，只在目前位置非法時就近復原。
    #[test]
    fn unresolvable_home_is_not_faked_as_origin() {
        let mut world = World::new();
        world.insert_resource(terrain_with_water_at(5, 5));
        let npc = world
            .spawn((
                Transform::new(Vec3::new(10.0, 10.0, 0.0), 0, 0),
                Mobile::default(),
                HomePosition {
                    position: (-5.0, -5.0),
                    map_id: 0,
                    wander_radius: 10.0,
                },
            ))
            .id();

        assert_eq!(
            try_recover_land_npc_position(&mut world, npc, 16),
            LandNpcRecoveryOutcome::Unchanged,
            "站在合法陸地時不應有任何變更"
        );
        assert_eq!(
            world.get::<HomePosition>(npc).expect("home").position,
            (-5.0, -5.0),
            "Home 不可解析時不得被改寫成 (0,0) 或其他座標"
        );

        // 落水後仍須就近復原，且**不得**被送到地圖原點
        world
            .get_mut::<Transform>(npc)
            .expect("transform")
            .position = Vec3::new(5.0, 5.0, -5.0);
        assert_eq!(
            try_recover_land_npc_position(&mut world, npc, 16),
            LandNpcRecoveryOutcome::Recovered,
            "Home 不可解析的 NPC 落水時仍須被復原"
        );
        let transform = world.get::<Transform>(npc).expect("transform");
        assert!(
            (transform.position.x, transform.position.y) != (5.0, 5.0),
            "應被移出水面"
        );
        assert!(
            (transform.position.x, transform.position.y) != (0.0, 0.0),
            "不得把 NPC 傳送到地圖原點（舊碼行為），實得 ({}, {})",
            transform.position.x,
            transform.position.y
        );
    }

    #[test]
    fn open_water_land_npc_is_teleported_home() {
        let mut world = World::new();
        world.insert_resource(terrain_with_water_at(5, 5));
        let npc = spawn_land_npc(&mut world, 5.0, 5.0, -5.0, (12, 12));

        assert!(recover_land_npc_position(&mut world, npc, 16));

        let transform = world.get::<Transform>(npc).expect("transform");
        assert_eq!(
            (transform.position.x, transform.position.y, transform.position.z),
            (12.0, 12.0, 0.0)
        );
    }

    #[test]
    fn invalid_home_is_relocated_to_nearest_land() {
        let mut world = World::new();
        world.insert_resource(terrain_with_water_at(5, 5));
        let npc = spawn_land_npc(&mut world, 5.0, 5.0, -5.0, (5, 5));

        assert!(recover_land_npc_position(&mut world, npc, 16));

        let config = world.get::<MonsterAiConfig>(npc).expect("config");
        assert_ne!((config.home_x(), config.home_y()), (5, 5));
        let transform = world.get::<Transform>(npc).expect("transform");
        assert_eq!(transform.position.z, 0.0);
        assert!(is_land_standable(
            world.resource::<SharedAssetManager>(),
            0,
            transform.position.x as u16,
            transform.position.y as u16,
            0
        ));
    }

    #[test]
    fn all_water_map_returns_unresolvable_and_throttles_retry() {
        let mut world = World::new();
        let mut terrain = MemoryTerrain::new().with_flat_map(0, 8, 8, -5);
        for x in 0..8u16 {
            for y in 0..8u16 {
                terrain = terrain.with_tile(0, x, y, water_tile());
            }
        }
        world.insert_resource(SharedAssetManager(AssetManager::from_memory_terrain(
            terrain,
        )));
        let npc = spawn_land_npc(&mut world, 3.0, 3.0, -5.0, (3, 3));

        assert_eq!(
            try_recover_land_npc_position(&mut world, npc, 4),
            LandNpcRecoveryOutcome::Unresolvable
        );
        npc_water_recovery_system(&mut world);
        assert_eq!(
            world.get::<Transform>(npc).expect("transform").position.z,
            -5.0
        );
    }

    #[test]
    fn dock_surface_over_water_remains_valid() {
        let mut world = World::new();
        let mut dock = water_tile();
        dock.statics.push(StaticTileSample {
            item_id: 0x1AD,
            z: 0,
            height: 0,
            hue: 0,
            flags: tile_flags::SURFACE,
        });
        let terrain = MemoryTerrain::new()
            .with_flat_map(0, 32, 32, 0)
            .with_tile(0, 5, 5, dock);
        world.insert_resource(SharedAssetManager(AssetManager::from_memory_terrain(
            terrain,
        )));
        let npc = spawn_land_npc(&mut world, 5.0, 5.0, 0.0, (5, 5));

        assert!(!recover_land_npc_position(&mut world, npc, 16));
        let transform = world.get::<Transform>(npc).expect("transform");
        assert_eq!((transform.position.x, transform.position.y), (5.0, 5.0));
    }

    #[test]
    fn aquatic_npc_is_ignored() {
        let mut world = World::new();
        world.insert_resource(terrain_with_water_at(5, 5));
        let npc = spawn_land_npc(&mut world, 5.0, 5.0, -5.0, (12, 12));
        let mut config = world.get::<MonsterAiConfig>(npc).cloned().expect("config");
        config = config.with_habitat(CreatureHabitat::WaterOnly);
        world.entity_mut(npc).insert(config);

        assert!(!recover_land_npc_position(&mut world, npc, 16));
        assert_eq!(world.get::<Transform>(npc).expect("transform").position.z, -5.0);
    }

    /// 讀入真實 `data/` 資產並載入 Felucca `statics.cfg`；缺少檔案（CI 未附資產）時回傳 `None`。
    fn real_assets_with_felucca_statics() -> Option<SharedAssetManager> {
        let map = std::path::Path::new("data/world-map.rpx");
        let traits = std::path::Path::new("data/physics-traits.rpx");
        let cfg = std::path::Path::new("data/world/felucca/statics.cfg");
        if !map.exists() || !traits.exists() || !cfg.exists() {
            return None;
        }
        let assets = AssetManager::load_world_assets(map, Some(traits)).ok()?;
        let mut deco_world = World::new();
        import_statics_cfg_to_index(&mut deco_world, &assets, cfg, Some(0)).ok()?;
        Some(SharedAssetManager(assets))
    }

    #[test]
    fn felucca_open_sea_gap_rejects_land_npc() {
        let Some(assets) = real_assets_with_felucca_statics() else {
            eprintln!("缺少真實資料，略過 felucca 海面缺口測試");
            return;
        };
        // Britain 碼頭外側的「開放海域缺口」。真實 land 上線後逐格實測：
        //   (1437,1753) 0x91 z=2 IMPASSABLE、(1437,1750) 0x72 z=20、(1436,1748) 0x71 z=20、
        //   (1430,1761) 0x8E z=3 IMPASSABLE → 四格仍必須拒絕。
        //   (1420,1761) 0x5 z=3、(1425,1762) 0x5 z=1 已是**一般陸地**（可站立/可步入），
        //   舊資料的「海面缺口」前提不成立，故移出清單；真實水域防線改由
        //   asset_manager::tests::test_real_world_true_sea_tiles_rejected_by_all_three_checks
        //   以 105 格真水域（z≤−5、四鄰皆水）覆蓋。
        for (x, y) in [
            (1437u16, 1753u16),
            (1437, 1750),
            (1436, 1748),
            (1430, 1761),
        ] {
            assert!(
                !assets.0.is_land_standable_at(0, x, y, 0),
                "Felucca ({x}, {y}) 海面缺口不得被判定為可站立陸地"
            );
            // 從碼頭木板 (1437,1754,-2) 不得步入海面
            assert!(
                assets
                    .0
                    .can_move_step(0, 1437, 1754, -2, i32::from(x), i32::from(y))
                    .is_none(),
                "陸地 NPC 不得自碼頭步上 Felucca ({x}, {y}) 海面"
            );
        }
        // 對照組：同地圖內陸城鎮地面與碼頭北側石板街仍可站立，避免誤殺真實陸地。
        // 高度用**實地高度**：(1470,1600) land z=20（0x3EC 表面[20]）、(1485,1744) land z=-1。
        assert!(
            assets.0.is_land_standable_at(0, 1470, 1600, 20),
            "Felucca (1470,1600,z=20) 內陸城鎮地面應維持可站立"
        );
        assert!(
            assets.0.is_land_standable_at(0, 1485, 1744, -1),
            "Felucca (1485,1744,z=-1) 碼頭北側石板街應維持可站立"
        );
        // 碼頭樁頂僅具乙級表面、周邊為海，懸浮的陸地 NPC 不得停駐
        assert!(
            !assets.0.is_land_standable_at(0, 1432, 1751, 10),
            "Felucca (1432,1751,10) 空中回聲高度不得視為可站立"
        );

        // `npc_water_recovery` 必須將誤入海面的陸地 NPC 拉回合法陸地
        let mut world = World::new();
        world.insert_resource(assets);
        let npc = spawn_land_npc(&mut world, 1437.0, 1753.0, 0.0, (1437, 1753));
        assert_eq!(
            try_recover_land_npc_position(&mut world, npc, HOME_SEARCH_RADIUS),
            LandNpcRecoveryOutcome::Recovered,
            "海面陸地 NPC 應被 npc_water_recovery 回收"
        );
        let assets = world.resource::<SharedAssetManager>();
        let transform = world.get::<Transform>(npc).expect("transform");
        assert!(
            is_land_standable(
                assets,
                0,
                transform.position.x.round() as u16,
                transform.position.y.round() as u16,
                transform.position.z.round() as i8,
            ),
            "回收後的位置必須為合法可站立陸地"
        );
    }

    #[test]
    fn felucca_water_barrel_and_rope_block_standing() {        let Some(assets) = real_assets_with_felucca_statics() else {
            eprintln!("缺少真實資料，略過 felucca 木桶／纜繩測試");
            return;
        };
        // (1447,1765) 為纜繩（0x154D，TileData height=0，需 DECO_FORCED_BLOCKERS 強制阻擋）
        assert!(
            assets.0.deco_blocks_at(0, 1447, 1765, -2),
            "Felucca (1447,1765) 纜繩必須阻擋同層站立"
        );
        // (1436,1754) 為木桶（0x0E77，TileData IMPASSABLE、桶身高度 5）
        assert!(
            assets.0.deco_blocks_at(0, 1436, 1754, -2),
            "Felucca (1436,1754) 有水木桶必須阻擋同層站立"
        );
        for (x, y) in [(1447u16, 1765u16), (1436, 1754)] {
            assert!(
                !is_spawn_tile_clear(&assets.0, 0, x, y, -2),
                "木桶／纜繩格 ({x}, {y}) 不得作為陸地 NPC 落點"
            );
        }
    }

    #[test]
    fn floating_placeholder_position_is_recovered_home() {
        let mut world = World::new();
        world.insert_resource(SharedAssetManager(AssetManager::from_memory_terrain(
            MemoryTerrain::new().with_flat_map(0, 32, 32, 0),
        )));
        // 空白佔位地面上空 z=10 的「回聲」高度不得視為可站立
        let npc = spawn_land_npc(&mut world, 10.0, 10.0, 10.0, (12, 12));

        assert_eq!(
            try_recover_land_npc_position(&mut world, npc, 16),
            LandNpcRecoveryOutcome::Recovered
        );
        let transform = world.get::<Transform>(npc).expect("transform");
        assert_eq!(
            (
                transform.position.x,
                transform.position.y,
                transform.position.z
            ),
            (12.0, 12.0, 0.0),
            "懸浮 NPC 應被拉回合法地面高度"
        );
    }

    #[test]
    fn water_home_is_relocated_even_when_npc_stands_on_land() {
        let mut world = World::new();
        world.insert_resource(terrain_with_water_at(5, 5));
        let npc = spawn_land_npc(&mut world, 12.0, 12.0, 0.0, (5, 5));

        assert_eq!(
            try_recover_land_npc_position(&mut world, npc, 16),
            LandNpcRecoveryOutcome::Recovered
        );
        let config = world.get::<MonsterAiConfig>(npc).expect("config");
        assert_ne!(
            (config.home_x(), config.home_y()),
            (5, 5),
            "海面 Home 必須遷移至最近合法陸地"
        );
        let transform = world.get::<Transform>(npc).expect("transform");
        assert_eq!(
            (transform.position.x, transform.position.y),
            (12.0, 12.0),
            "已在合法陸地的 NPC 不應被傳送"
        );
    }

    #[test]
    fn far_offshore_home_uses_expanded_search_radius() {
        let mut world = World::new();
        let mut terrain = MemoryTerrain::new().with_flat_map(0, 9, 9, 0);
        for x in 0..9u16 {
            for y in 0..9u16 {
                terrain = terrain.with_tile(0, x, y, water_tile());
            }
        }
        // 僅角落 (0,0) 為陸地：Home (4,4) 周邊半徑 2 全為水，擴大至半徑 4 才找得到岸
        terrain = terrain.with_tile(
            0,
            0,
            0,
            TileColumn {
                land: LandTileSample {
                    terrain_id: 3,
                    z: 0,
                    flags: 0,
                },
                statics: Vec::new(),
            },
        );
        world.insert_resource(SharedAssetManager(AssetManager::from_memory_terrain(
            terrain,
        )));
        let npc = spawn_land_npc(&mut world, 4.0, 4.0, -5.0, (4, 4));

        // 半徑 2 找不到陸地，擴大半徑（4）後應可尋回岸上
        assert_eq!(
            try_recover_land_npc_position(&mut world, npc, 2),
            LandNpcRecoveryOutcome::Recovered
        );
        let transform = world.get::<Transform>(npc).expect("transform");
        assert_eq!((transform.position.x, transform.position.y), (0.0, 0.0));
        assert_eq!(transform.position.z, 0.0);
        assert!(is_land_standable(
            world.resource::<SharedAssetManager>(),
            0,
            0,
            0,
            0
        ));
    }

    #[test]
    fn echo_height_near_pavement_is_legal_and_far_echo_is_illegal() {
        let plank = TileColumn {
            land: LandTileSample {
                terrain_id: 0,
                z: 0,
                flags: 0,
            },
            statics: vec![StaticTileSample {
                item_id: 0x0FE7,
                z: 10,
                height: 0,
                hue: 0,
                flags: tile_flags::SURFACE | tile_flags::BRIDGE,
            }],
        };
        // 佔位空格：真實 `world-map.rpx` 的無地貌資料格（測試預設草地非佔位，需明確覆寫）
        let bare_placeholder = TileColumn {
            land: LandTileSample {
                terrain_id: 0,
                z: 0,
                flags: 0,
            },
            statics: Vec::new(),
        };
        let terrain = MemoryTerrain::new()
            .with_flat_map(0, 32, 32, 0)
            .with_tile(0, 10, 10, plank.clone())
            .with_tile(0, 11, 10, plank)
            .with_tile(0, 10, 9, bare_placeholder.clone())
            .with_tile(0, 12, 10, bare_placeholder.clone())
            // 遠離木板（距離 > 2）的佔位空格：真正的懸空回聲高度
            .with_tile(0, 25, 25, bare_placeholder);
        let assets = SharedAssetManager(AssetManager::from_memory_terrain(terrain));

        // 移動端於佔位格保留高度（不沉入未知真實地表）
        assert_eq!(
            assets.0.can_move_step(0, 10, 10, 10, 10, 9),
            Some(MoveStepResolution { new_z: 10 })
        );
        assert_eq!(
            assets.0.can_move_step(0, 11, 10, 10, 12, 10),
            Some(MoveStepResolution { new_z: 10 })
        );
        // 緊鄰同層鋪面（半徑 2 內）的回聲高度屬合法陸地上方，不得誤判為非法水域
        assert!(is_land_standable(&assets, 0, 10, 9, 10));
        assert!(is_land_standable(&assets, 0, 12, 10, 10));
        // 遠離任何鋪面的回聲高度為懸浮非法座標
        assert!(!is_land_standable(&assets, 0, 25, 25, 10));
        // 地面層（z=0 = 佔位地面高度）通行不受影響
        assert!(assets.0.can_move_step(0, 5, 5, 0, 6, 5).is_some());

        // 端到端：站在木板旁保留高度的 NPC 不得被復原系統誤判歸巢（乒乓循環解除）
        let mut world = World::new();
        world.insert_resource(assets);
        let npc = spawn_land_npc(&mut world, 10.0, 9.0, 10.0, (10, 10));
        assert_eq!(
            try_recover_land_npc_position(&mut world, npc, 16),
            LandNpcRecoveryOutcome::Unchanged,
            "緊鄰鋪面的保留高度不得被誤判為非法水域"
        );
    }

    #[test]
    fn real_world_recovered_npc_wander_stays_legal_no_pingpong() {
        let Some(assets) = real_assets_with_felucca_statics() else {
            eprintln!("缺少真實資料，略過實機座標回歸測試");
            return;
        };
        // 實機日誌案例一：(1590,1654,10) 木板為合法立足點；周邊 (1591,1653)、
        // (1589,1653)、(1590,1653) 佔位格雖無自身支撐，但緊鄰同層木板鋪面，
        // 屬移動端刻意保留高度的合法陸地上方，不得誤判為非法水域（否則 NPC 每
        // 3 秒被反覆歸巢傳送形成乒乓循環）。
        assert!(assets.0.is_land_standable_at(0, 1590, 1654, 10));
        for (x, y) in [(1591u16, 1653u16), (1589, 1653), (1590, 1653)] {
            assert!(
                assets.0.is_land_standable_at(0, x, y, 10),
                "Felucca ({x},{y},10) 緊鄰木板鋪面，不得誤判為非法水域"
            );
        }
        // 實機日誌案例二：(1400,1623,28) 為真實平台（0x8E 靜態面 [28]）→ 必須可站立。
        // (1400,1622) 實測 land z=19、**無任何可站立表面**：請求 z=28 與實地差 9 > ±2，
        // 正確判定為不可站立（否則等於允許 NPC 懸浮在地面上 9 格）。
        // 舊期望「(1400,1622,28) 應可站立」建立在幻象高度上，已失效。
        assert!(assets.0.is_land_standable_at(0, 1400, 1623, 28));
        assert!(
            !assets.0.is_land_standable_at(0, 1400, 1622, 28),
            "(1400,1622,28) 無可站立表面（實地 z=19），必須拒絕：NPC 不得懸浮"
        );
        // 對照組：Britain 碼頭外側 (1432,1751,10) 無任何鄰近鋪面，仍為懸空非法座標
        assert!(!assets.0.is_land_standable_at(0, 1432, 1751, 10));

        // 端到端：站在上述保留高度的 NPC 不得被歸巢傳送。
        let mut world = World::new();
        world.insert_resource(assets.clone());
        let npc = spawn_land_npc(&mut world, 1590.0, 1653.0, 10.0, (1590, 1654));
        assert_eq!(
            try_recover_land_npc_position(&mut world, npc, HOME_SEARCH_RADIUS),
            LandNpcRecoveryOutcome::Unchanged,
            "緊鄰木板鋪面的保留高度 (1590,1653,10) 不得被誤判為非法水域"
        );

        // 自木板出發的任何可行漫步步伐，落點都必須是復原系統認可的合法格，
        // 確保移動與復原兩端判定一致、不會走入後又被拉回。
        let assets_ref = world.resource::<SharedAssetManager>().clone();
        for (dx, dy) in [
            (1i32, 0i32),
            (-1, 0),
            (0, 1),
            (0, -1),
            (1, 1),
            (1, -1),
            (-1, 1),
            (-1, -1),
        ] {
            let nx = u16::try_from(1590i32 + dx).expect("x 應在範圍內");
            let ny = u16::try_from(1654i32 + dy).expect("y 應在範圍內");
            if let Some(nz) = resolve_land_step_z(
                Some(&assets_ref),
                None,
                None,
                None,
                MapFacet::Felucca,
                1590,
                1654,
                10,
                nx,
                ny,
            ) {
                assert!(
                    is_land_standable(&assets_ref, 0, nx, ny, nz),
                    "NPC 漫步落點 ({nx},{ny},{nz}) 必須是復原系統認可的合法格"
                );
            }
        }
    }

    #[test]
    fn recovered_npc_uses_short_cooldown_between_teleports() {
        let mut world = World::new();
        world.insert_resource(terrain_with_water_at(5, 5));
        let npc = spawn_land_npc(&mut world, 5.0, 5.0, -5.0, (12, 12));

        // 預置已到期的巡檢時鐘，立即執行第一輪檢查：非法水域中的 NPC 應被歸巢傳送。
        world.insert_resource(NpcWaterRecoveryClock {
            last_check: Instant::now() - Duration::from_secs(10),
            retry_at: HashMap::new(),
        });
        npc_water_recovery_system(&mut world);
        {
            let transform = world.get::<Transform>(npc).expect("transform");
            assert_eq!(
                (transform.position.x, transform.position.y),
                (12.0, 12.0),
                "非法水域中的 NPC 應被歸巢傳送"
            );
        }
        let cooldown_until = world
            .resource::<NpcWaterRecoveryClock>()
            .retry_at
            .get(&npc)
            .copied()
            .expect("歸巢傳送後應登錄短期冷卻");
        assert!(cooldown_until > Instant::now());

        // 冷卻期間即使 NPC 再度落入非法水域（模擬擊退／腳本傳送），也不得反覆傳送。
        if let Some(mut transform) = world.get_mut::<Transform>(npc) {
            transform.position = Vec3::new(5.0, 5.0, -5.0);
        }
        let mut clock = world
            .remove_resource::<NpcWaterRecoveryClock>()
            .expect("clock");
        clock.last_check = Instant::now() - Duration::from_secs(10);
        world.insert_resource(clock);
        npc_water_recovery_system(&mut world);
        {
            let transform = world.get::<Transform>(npc).expect("transform");
            assert_eq!(
                (transform.position.x, transform.position.y),
                (5.0, 5.0),
                "冷卻期間不得反覆歸巢傳送"
            );
        }

        // 冷卻到期後應恢復歸巢傳送。
        let mut clock = world
            .remove_resource::<NpcWaterRecoveryClock>()
            .expect("clock");
        clock.last_check = Instant::now() - Duration::from_secs(10);
        clock.retry_at.clear();
        world.insert_resource(clock);
        npc_water_recovery_system(&mut world);
        let transform = world.get::<Transform>(npc).expect("transform");
        assert_eq!(
            (transform.position.x, transform.position.y),
            (12.0, 12.0),
            "冷卻到期後應再次歸巢傳送"
        );
    }
}
