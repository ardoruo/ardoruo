//! 公共月門 Rhai 腳本目錄與選單快取模組
//!
//! 職責：
//! - 從 `scripts/world/moongates.rhai` 載入並驗證六大面公共月門座標表與二級選單版面。
//! - 將 Rhai 產出的純資料與 Gump 版面快取於 `Send + Sync` 的 [`SharedMoongateCatalog`]，
//!   供 Bevy ECS 同步 Tick 與網路封包處理層無阻塞讀取，避免在遊戲迴圈執行阻塞式 I/O 或編譯腳本。
//! - 當腳本遺失、語法錯誤或回傳格式不完整時，安全記錄警告並保留舊版目錄或回退至空安全狀態，
//!   絕不引發伺服器 Panic。

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, RwLock};

use bevy_ecs::prelude::Resource;
use rhai::{Array, Dynamic, Engine, Map, Scope};
use thiserror::Error;
use tracing::{info, warn};

use crate::core::ecs::systems::world_objects::MoongateDestination;
use crate::core::map::MapFacet;

/// 公共月門 Rhai 腳本預設相對路徑
pub const PUBLIC_MOONGATES_SCRIPT_PATH: &str = "scripts/world/moongates.rhai";

/// 月門選單按鈕動作
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MoongateMenuAction {
    /// 傳送至指定公共月門目的地
    Teleport(MoongateDestination),
    /// 展開指定大陸（`map_id`）的二級月門選單
    OpenFacet(u8),
    /// 返回月門所在大陸的一級主選單
    BackToOrigin,
    /// 取消並關閉月門選單（不執行傳送）
    Cancel,
}

/// 單一選單頁面規格（由 Rhai `build_moongate_menu` 產出）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoongateMenuSpec {
    /// Gump 版面描述字串
    pub layout: String,
    /// Gump 文字行陣列（對應 `{ text ... textIndex }`）
    pub text_lines: Vec<String>,
    /// 按鈕 ID（非 0）對應的選單動作表
    pub actions: HashMap<u32, MoongateMenuAction>,
}

/// 單一大面（大陸）公共月門資訊
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoongateFacetInfo {
    /// 地圖編號（0..=5）
    pub map_id: u8,
    /// 大陸中英雙文顯示名稱
    pub name: String,
    /// 該大陸的公共月門清單
    pub gates: Vec<MoongateDestination>,
}

/// 公共月門目錄載入／驗證錯誤
#[derive(Debug, Error)]
pub enum MoongateCatalogError {
    #[error("讀取公共月門腳本失敗（{path}）：{source}")]
    Io {
        path: String,
        source: std::io::Error,
    },
    #[error("編譯公共月門腳本失敗：{0}")]
    Compile(String),
    #[error("執行公共月門腳本函式 `{func}` 失敗：{message}")]
    Eval { func: &'static str, message: String },
    #[error("公共月門腳本回傳資料格式無效：{0}")]
    InvalidData(String),
}

/// 已驗證的公共月門目錄與各頁選單快取（純資料，`Send + Sync`）
#[derive(Debug, Clone, Default)]
pub struct MoongateCatalog {
    facets: Vec<MoongateFacetInfo>,
    menus: HashMap<(u8, u8), MoongateMenuSpec>,
}

impl MoongateCatalog {
    /// 建立空的安全回退目錄（當腳本遺失或損壞時使用）
    pub fn empty_fallback() -> Self {
        Self::default()
    }

    /// 從磁碟腳本檔案載入並驗證公共月門目錄與選單
    pub fn load_from_file(path: &Path) -> Result<Self, MoongateCatalogError> {
        let source = std::fs::read_to_string(path).map_err(|source| MoongateCatalogError::Io {
            path: path.display().to_string(),
            source,
        })?;
        Self::load_from_source(&source)
    }

    /// 從 Rhai 腳本原始碼載入並驗證公共月門目錄與選單
    pub fn load_from_source(source: &str) -> Result<Self, MoongateCatalogError> {
        let engine = Engine::new();
        let ast = engine
            .compile(source)
            .map_err(|err| MoongateCatalogError::Compile(err.to_string()))?;

        let mut scope = Scope::new();
        let raw_facets = engine
            .call_fn::<Dynamic>(&mut scope, &ast, "public_moongate_facets", ())
            .map_err(|err| MoongateCatalogError::Eval {
                func: "public_moongate_facets",
                message: err.to_string(),
            })?;

        let facets = parse_facets(raw_facets)?;
        if facets.is_empty() {
            return Err(MoongateCatalogError::InvalidData(
                "public_moongate_facets 回傳空陣列".to_string(),
            ));
        }

        let mut menus = HashMap::with_capacity(facets.len() * facets.len());
        for origin in &facets {
            for view in &facets {
                let mut menu_scope = Scope::new();
                let raw_menu = engine
                    .call_fn::<Dynamic>(
                        &mut menu_scope,
                        &ast,
                        "build_moongate_menu",
                        (i64::from(origin.map_id), i64::from(view.map_id)),
                    )
                    .map_err(|err| MoongateCatalogError::Eval {
                        func: "build_moongate_menu",
                        message: err.to_string(),
                    })?;
                let spec = parse_menu_spec(raw_menu)?;
                menus.insert((origin.map_id, view.map_id), spec);
            }
        }

        Ok(Self { facets, menus })
    }

    /// 目錄是否為空（例如回退狀態）
    pub fn is_empty(&self) -> bool {
        self.facets.is_empty()
    }

    /// 取得所有已定義的大陸清單
    pub fn facets(&self) -> &[MoongateFacetInfo] {
        &self.facets
    }

    /// 取得所有公共月門目的地（依大陸順序展開）
    #[allow(dead_code)]
    pub fn all_destinations(&self) -> Vec<MoongateDestination> {
        self.facets
            .iter()
            .flat_map(|facet| facet.gates.iter().cloned())
            .collect()
    }

    /// 取得指定 `(current_map_id, view_map_id)` 的選單規格；
    /// 若找不到完全匹配則安全回退至 `(current_map_id, current_map_id)` 或第一筆可用選單。
    pub fn menu_for(&self, current_map_id: u8, view_map_id: u8) -> Option<&MoongateMenuSpec> {
        self.menus
            .get(&(current_map_id, view_map_id))
            .or_else(|| self.menus.get(&(current_map_id, current_map_id)))
            .or_else(|| {
                self.facets
                    .first()
                    .and_then(|first| self.menus.get(&(first.map_id, first.map_id)))
            })
    }

    /// 依當前頁面 `(current_map_id, view_map_id)` 解析按鈕 ID 對應的動作
    pub fn resolve_action(
        &self,
        current_map_id: u8,
        view_map_id: u8,
        button_id: u32,
    ) -> Option<&MoongateMenuAction> {
        self.menu_for(current_map_id, view_map_id)
            .and_then(|spec| spec.actions.get(&button_id))
    }
}

/// 供 Bevy ECS 與背景熱重載任務共享的公共月門目錄資源
#[derive(Resource, Clone)]
pub struct SharedMoongateCatalog(pub Arc<RwLock<MoongateCatalog>>);

impl SharedMoongateCatalog {
    /// 從既定腳本路徑載入；失敗時記錄警告並回退至空安全目錄
    pub fn load_default_or_fallback() -> Self {
        Self::load_or_fallback(Path::new(PUBLIC_MOONGATES_SCRIPT_PATH))
    }

    /// 從指定腳本路徑載入；失敗時記錄警告並回退至空安全目錄
    pub fn load_or_fallback(path: &Path) -> Self {
        match MoongateCatalog::load_from_file(path) {
            Ok(catalog) => {
                let total_gates: usize = catalog.facets().iter().map(|f| f.gates.len()).sum();
                info!(
                    "🚪 已從 {} 載入公共月門目錄：{} 座大陸、{} 座月門",
                    path.display(),
                    catalog.facets().len(),
                    total_gates
                );
                Self(Arc::new(RwLock::new(catalog)))
            }
            Err(err) => {
                warn!(
                    "⚠️ 載入公共月門腳本 {} 失敗，將以安全空目錄回退：{err}",
                    path.display()
                );
                Self(Arc::new(RwLock::new(MoongateCatalog::empty_fallback())))
            }
        }
    }

    /// 熱重載公共月門腳本；若新腳本編譯或驗證失敗，保留既有有效目錄不覆寫
    pub fn reload_from_file(&self, path: &Path) -> bool {
        match MoongateCatalog::load_from_file(path) {
            Ok(new_catalog) => {
                let facet_count = new_catalog.facets().len();
                let gate_count: usize = new_catalog.facets().iter().map(|f| f.gates.len()).sum();
                match self.0.write() {
                    Ok(mut guard) => {
                        *guard = new_catalog;
                        info!(
                            "🔄 已熱重載公共月門腳本 {}（{} 座大陸、{} 座月門）",
                            path.display(),
                            facet_count,
                            gate_count
                        );
                        true
                    }
                    Err(poisoned) => {
                        warn!("⚠️ SharedMoongateCatalog 寫鎖中毒，仍套用熱重載新目錄");
                        *poisoned.into_inner() = new_catalog;
                        true
                    }
                }
            }
            Err(err) => {
                warn!(
                    "⚠️ 熱重載公共月門腳本 {} 失敗，保留舊版目錄：{err}",
                    path.display()
                );
                false
            }
        }
    }

    /// 讀取當前目錄快照
    pub fn snapshot(&self) -> MoongateCatalog {
        match self.0.read() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => {
                warn!("⚠️ SharedMoongateCatalog 讀鎖中毒，進行安全復原");
                poisoned.into_inner().clone()
            }
        }
    }
}

fn parse_facets(raw: Dynamic) -> Result<Vec<MoongateFacetInfo>, MoongateCatalogError> {
    let items = raw.try_cast::<Array>().ok_or_else(|| {
        MoongateCatalogError::InvalidData("public_moongate_facets 必須回傳陣列".to_string())
    })?;

    let mut seen_maps = HashSet::new();
    let mut facets = Vec::with_capacity(items.len());
    for (idx, item) in items.into_iter().enumerate() {
        let map = item.try_cast::<Map>().ok_or_else(|| {
            MoongateCatalogError::InvalidData(format!("facets[{idx}] 必須為 Map 物件"))
        })?;
        let map_id = extract_map_id(&map, "map_id", &format!("facets[{idx}]"))?;
        if !seen_maps.insert(map_id) {
            return Err(MoongateCatalogError::InvalidData(format!(
                "facets[{idx}] 重複的 map_id={map_id}"
            )));
        }
        let name = extract_non_empty_string(&map, "name", &format!("facets[{idx}]"))?;
        let gates_raw = map.get("gates").cloned().ok_or_else(|| {
            MoongateCatalogError::InvalidData(format!("facets[{idx}] 缺少 gates 欄位"))
        })?;
        let gates_arr = gates_raw.try_cast::<Array>().ok_or_else(|| {
            MoongateCatalogError::InvalidData(format!("facets[{idx}].gates 必須為陣列"))
        })?;
        if gates_arr.is_empty() {
            return Err(MoongateCatalogError::InvalidData(format!(
                "facets[{idx}].gates 不可為空"
            )));
        }

        let mut gates = Vec::with_capacity(gates_arr.len());
        for (gate_idx, gate_item) in gates_arr.into_iter().enumerate() {
            let ctx = format!("facets[{idx}].gates[{gate_idx}]");
            let gate_map = gate_item
                .try_cast::<Map>()
                .ok_or_else(|| MoongateCatalogError::InvalidData(format!("{ctx} 必須為 Map")))?;
            let dest = parse_destination(&gate_map, &ctx)?;
            if dest.map_id != map_id {
                return Err(MoongateCatalogError::InvalidData(format!(
                    "{ctx} 的 map_id={} 與所屬大陸 map_id={map_id} 不一致",
                    dest.map_id
                )));
            }
            gates.push(dest);
        }

        facets.push(MoongateFacetInfo {
            map_id,
            name,
            gates,
        });
    }

    Ok(facets)
}

fn parse_menu_spec(raw: Dynamic) -> Result<MoongateMenuSpec, MoongateCatalogError> {
    let map = raw.try_cast::<Map>().ok_or_else(|| {
        MoongateCatalogError::InvalidData("build_moongate_menu 必須回傳 Map 物件".to_string())
    })?;
    let layout = extract_non_empty_string(&map, "layout", "menu")?;

    let text_raw = map
        .get("text_lines")
        .cloned()
        .ok_or_else(|| MoongateCatalogError::InvalidData("menu 缺少 text_lines".to_string()))?;
    let text_arr = text_raw.try_cast::<Array>().ok_or_else(|| {
        MoongateCatalogError::InvalidData("menu.text_lines 必須為陣列".to_string())
    })?;
    let mut text_lines = Vec::with_capacity(text_arr.len());
    for (idx, line) in text_arr.into_iter().enumerate() {
        let text = line.into_string().map_err(|_| {
            MoongateCatalogError::InvalidData(format!("menu.text_lines[{idx}] 必須為字串"))
        })?;
        text_lines.push(text);
    }
    if text_lines.is_empty() {
        return Err(MoongateCatalogError::InvalidData(
            "menu.text_lines 不可為空".to_string(),
        ));
    }

    let actions_raw = map
        .get("actions")
        .cloned()
        .ok_or_else(|| MoongateCatalogError::InvalidData("menu 缺少 actions".to_string()))?;
    let actions_arr = actions_raw
        .try_cast::<Array>()
        .ok_or_else(|| MoongateCatalogError::InvalidData("menu.actions 必須為陣列".to_string()))?;

    let mut actions = HashMap::with_capacity(actions_arr.len());
    for (idx, action_item) in actions_arr.into_iter().enumerate() {
        let ctx = format!("menu.actions[{idx}]");
        let action_map = action_item
            .try_cast::<Map>()
            .ok_or_else(|| MoongateCatalogError::InvalidData(format!("{ctx} 必須為 Map")))?;
        let button_id = extract_button_id(&action_map, &ctx)?;
        if actions.contains_key(&button_id) {
            return Err(MoongateCatalogError::InvalidData(format!(
                "{ctx} 重複的 button_id={button_id}"
            )));
        }
        let kind = extract_non_empty_string(&action_map, "kind", &ctx)?;
        let action = match kind.as_str() {
            "teleport" => MoongateMenuAction::Teleport(parse_destination(&action_map, &ctx)?),
            "open_facet" => {
                let target_map_id = extract_map_id(&action_map, "target_map_id", &ctx)?;
                MoongateMenuAction::OpenFacet(target_map_id)
            }
            "back" => MoongateMenuAction::BackToOrigin,
            "cancel" => MoongateMenuAction::Cancel,
            other => {
                return Err(MoongateCatalogError::InvalidData(format!(
                    "{ctx} 未知的動作類型 kind={other}"
                )));
            }
        };
        actions.insert(button_id, action);
    }

    if actions.is_empty() {
        return Err(MoongateCatalogError::InvalidData(
            "menu.actions 不可為空".to_string(),
        ));
    }

    Ok(MoongateMenuSpec {
        layout,
        text_lines,
        actions,
    })
}

fn parse_destination(map: &Map, ctx: &str) -> Result<MoongateDestination, MoongateCatalogError> {
    let name = extract_non_empty_string(map, "name", ctx)?;
    let map_id = extract_map_id(map, "map_id", ctx)?;
    let x_val = extract_i64(map, "x", ctx)?;
    let y_val = extract_i64(map, "y", ctx)?;
    let z_val = extract_i64(map, "z", ctx)?;

    let x = u16::try_from(x_val)
        .map_err(|_| MoongateCatalogError::InvalidData(format!("{ctx}.x={x_val} 超出 u16 範圍")))?;
    let y = u16::try_from(y_val)
        .map_err(|_| MoongateCatalogError::InvalidData(format!("{ctx}.y={y_val} 超出 u16 範圍")))?;
    let z = i8::try_from(z_val)
        .map_err(|_| MoongateCatalogError::InvalidData(format!("{ctx}.z={z_val} 超出 i8 範圍")))?;

    Ok(MoongateDestination {
        name,
        map_id,
        x,
        y,
        z,
    })
}

fn extract_non_empty_string(
    map: &Map,
    key: &str,
    ctx: &str,
) -> Result<String, MoongateCatalogError> {
    let val = map
        .get(key)
        .cloned()
        .ok_or_else(|| MoongateCatalogError::InvalidData(format!("{ctx} 缺少 {key}")))?;
    let text = val
        .into_string()
        .map_err(|_| MoongateCatalogError::InvalidData(format!("{ctx}.{key} 必須為字串")))?;
    if text.trim().is_empty() {
        return Err(MoongateCatalogError::InvalidData(format!(
            "{ctx}.{key} 不可為空白"
        )));
    }
    Ok(text)
}

fn extract_i64(map: &Map, key: &str, ctx: &str) -> Result<i64, MoongateCatalogError> {
    let val = map
        .get(key)
        .ok_or_else(|| MoongateCatalogError::InvalidData(format!("{ctx} 缺少 {key}")))?;
    val.as_int()
        .map_err(|_| MoongateCatalogError::InvalidData(format!("{ctx}.{key} 必須為整數")))
}

fn extract_map_id(map: &Map, key: &str, ctx: &str) -> Result<u8, MoongateCatalogError> {
    let raw = extract_i64(map, key, ctx)?;
    let id = u8::try_from(raw)
        .map_err(|_| MoongateCatalogError::InvalidData(format!("{ctx}.{key}={raw} 無效")))?;
    if MapFacet::from_index(id).is_err() {
        return Err(MoongateCatalogError::InvalidData(format!(
            "{ctx}.{key}={id} 非有效 MapFacet"
        )));
    }
    Ok(id)
}

fn extract_button_id(map: &Map, ctx: &str) -> Result<u32, MoongateCatalogError> {
    let raw = extract_i64(map, "button_id", ctx)?;
    let id = u32::try_from(raw).map_err(|_| {
        MoongateCatalogError::InvalidData(format!("{ctx}.button_id={raw} 超出 u32 範圍"))
    })?;
    if id == 0 {
        return Err(MoongateCatalogError::InvalidData(format!(
            "{ctx}.button_id 不可為 0（0 為取消保留值）"
        )));
    }
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_public_moongates_script_with_all_six_facets_and_32_gates() {
        let catalog = MoongateCatalog::load_from_file(Path::new(PUBLIC_MOONGATES_SCRIPT_PATH))
            .unwrap_or_else(|e| panic!("載入 {PUBLIC_MOONGATES_SCRIPT_PATH} 失敗: {e}"));
        assert_eq!(catalog.facets().len(), 6, "應包含六大面");
        let total: usize = catalog.facets().iter().map(|f| f.gates.len()).sum();
        assert_eq!(total, 32, "六大面合計應有 32 座公共月門");

        // 驗證每個大陸名稱皆含中英雙文，且所有 (origin, view) 選單皆已組裝
        for origin in catalog.facets() {
            assert!(
                origin.name.chars().any(|c| !c.is_ascii())
                    && origin.name.chars().any(|c| c.is_ascii_alphabetic()),
                "大陸名稱應含中英雙文: {}",
                origin.name
            );
            let main_menu = catalog
                .menu_for(origin.map_id, origin.map_id)
                .expect("一級選單應存在");
            assert!(
                main_menu
                    .text_lines
                    .first()
                    .is_some_and(|t| t.contains(&origin.name)),
                "一級選單標題應包含當前大陸名稱 {}",
                origin.name
            );
            assert_eq!(
                catalog.resolve_action(origin.map_id, origin.map_id, 3001),
                Some(&MoongateMenuAction::Cancel),
                "一級選單應提供非零取消按鈕 3001 -> Cancel"
            );
            for view in catalog
                .facets()
                .iter()
                .filter(|f| f.map_id != origin.map_id)
            {
                assert_eq!(
                    catalog.resolve_action(origin.map_id, view.map_id, 3001),
                    Some(&MoongateMenuAction::Cancel),
                    "二級選單 ({} -> {}) 應提供非零取消按鈕 3001 -> Cancel",
                    origin.map_id,
                    view.map_id
                );
            }
        }
    }

    #[test]
    fn fallback_handles_missing_syntax_error_and_incomplete_script_safely() {
        let missing = SharedMoongateCatalog::load_or_fallback(Path::new(
            "scripts/world/not_exists_moongates.rhai",
        ));
        assert!(missing.snapshot().is_empty(), "遺失腳本應安全回退為空目錄");

        let syntax_err = MoongateCatalog::load_from_source("fn public_moongate_facets( {");
        assert!(matches!(syntax_err, Err(MoongateCatalogError::Compile(_))));

        let incomplete = MoongateCatalog::load_from_source(
            r#"
            fn public_moongate_facets() {
                [#{ map_id: 0, name: "費盧卡 Felucca", gates: [] }]
            }
            fn build_moongate_menu(c, v) { #{} }
            "#,
        );
        assert!(matches!(
            incomplete,
            Err(MoongateCatalogError::InvalidData(_))
        ));
    }
}
