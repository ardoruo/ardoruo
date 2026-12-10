//! LightGBM 原生推論引擎（`AI-04b`）：載入原生 `.txt` 模型、白名單推論與安全熱重載。
//!
//! 本模組僅處理「模型 → 動作」的同步、無 ECS 依賴之推論，提供三層邊界：
//! 1. [`LightGbmEngine`]：推論 trait 邊界（`predict_action` + 維度查詢）。
//! 2. [`LightGbmModelLoader`]：模型載入 trait 邊界（熱重載時於背景執行緒呼叫）。
//! 3. [`LightGbmRuntime`]：持有 `RwLock<Arc<dyn LightGbmEngine>>`，以原子替換方式熱重載。
//!
//! `[待確認規格]` 推論 crate 選型：`lightgbm3`（原生 FFI）與 `ort`／`tract`（ONNX）
//! 尚未定案，本輪先以**純 Rust 解析原生 LightGBM `.txt`**（不新增 Cargo 依賴）實作
//! [`NativeLightGbmEngine`]，未來可替換為其他實作而不影響 [`LightGbmRuntime`] 呼叫端。
//!
//! 推論規則（對齊 LightGBM）：
//! - 數值切分：`feature <= threshold` 走左子節點，否則走右子節點。
//! - 非有限特徵（NaN／Inf）：依 `decision_type` 的 default-left 旗標決定方向。
//! - 多類別（`multiclass`）以 softmax、`multiclassova` 以逐類 sigmoid 取得機率，
//!   信心值取最大機率；類別索引對應 [`ActionId`] 的順序為 `[待確認規格]`，
//!   預設沿用 [`ActionId::ALL`] 的順序。
//!
//! `[待確認規格]` 熱重載觸發：本模組提供 [`LightGbmRuntime::reload_if_changed`]
//! 以「檔案長度 + 修改時間」比對變更，實際輪詢頻率由 `AI-04c` 排程決定。
//!
//! 安全邊界：
//! - 損壞／超大型模型檔 → [`LightGbmError`]（不 panic）。
//! - 類別切分、線性樹、非白名單標籤於載入期即拒絕。
//! - 熱重載失敗保留舊模型，僅回報 [`LightGbmError`] 並記錄 [`ReloadStatus`]。

// 公開 API 保留給 `AI-04c` 排程接線，本輪尚無生產端呼叫者。
#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::thread::{self, JoinHandle};
use std::time::SystemTime;

use thiserror::Error;

use super::ai_components::ActionId;
use super::ai_features::{FEATURE_COUNT, FEATURE_NAMES};
use super::ai_tiered::LlmLightGbmParams;

/// 單一模型檔案大小上限（bytes），避免誤載入巨型檔案造成記憶體壓力。
pub const LIGHTGBM_MODEL_MAX_BYTES: u64 = 32 * 1024 * 1024;
/// 單一模型允許的最大決策樹數量。
pub const LIGHTGBM_MAX_TREES: usize = 4_096;
/// 單一決策樹允許的最大葉節點數量。
pub const LIGHTGBM_MAX_LEAVES_PER_TREE: usize = 65_536;
/// 熱重載有界佇列預設容量。
pub const DEFAULT_RELOAD_QUEUE_CAPACITY: usize = 4;
/// 首次載入模型的世代編號。
const INITIAL_GENERATION: u64 = 1;

/// `decision_type`：類別切分旗標（不支援）。
const DECISION_CATEGORICAL_MASK: u8 = 0x01;
/// `decision_type`：缺失值（NaN）預設走左子節點。
const DECISION_DEFAULT_LEFT_MASK: u8 = 0x02;

/// LightGBM 引擎錯誤。
#[derive(Debug, Error)]
pub enum LightGbmError {
    /// 模型檔案 I/O 失敗。
    #[error("LightGBM 模型檔案 I/O 失敗（{path}）：{source}")]
    Io {
        /// 失敗路徑
        path: PathBuf,
        /// 底層錯誤
        #[source]
        source: std::io::Error,
    },
    /// 模型檔案超過大小上限。
    #[error("LightGBM 模型檔案過大（{path}，{size} bytes > 上限 {limit} bytes）")]
    ModelTooLarge {
        /// 模型路徑
        path: PathBuf,
        /// 實際大小
        size: u64,
        /// 允許上限
        limit: u64,
    },
    /// 模型檔案不是合法 UTF-8。
    #[error("LightGBM 模型不是合法 UTF-8（{path}）：{reason}")]
    InvalidEncoding {
        /// 模型路徑
        path: PathBuf,
        /// 解碼失敗原因
        reason: String,
    },
    /// 模型格式錯誤。
    #[error("LightGBM 模型格式錯誤（第 {line} 行）：{reason}")]
    InvalidFormat {
        /// 行號（1-based）
        line: usize,
        /// 錯誤原因
        reason: String,
    },
    /// 不支援的目標函式（無法轉為動作分類）。
    #[error("LightGBM 模型不支援的目標函式：{objective}")]
    UnsupportedObjective {
        /// 原始目標函式字串
        objective: String,
    },
    /// 不支援的類別切分。
    #[error("LightGBM 模型第 {tree} 棵樹含類別切分，目前僅支援數值切分")]
    UnsupportedCategoricalSplit {
        /// 決策樹索引
        tree: usize,
    },
    /// 不支援的線性樹。
    #[error("LightGBM 模型第 {tree} 棵樹為線性樹，目前僅支援常數葉節點")]
    UnsupportedLinearTree {
        /// 決策樹索引
        tree: usize,
    },
    /// 特徵維度不符。
    #[error("LightGBM 特徵維度不符（預期 {expected}，實際 {actual}）")]
    FeatureCountMismatch {
        /// 預期維度
        expected: usize,
        /// 實際維度
        actual: usize,
    },
    /// 模型特徵名稱與特徵抽取器不符。
    #[error("LightGBM 模型特徵名稱不符（索引 {index}：預期 {expected}，實際 {actual}）")]
    FeatureNameMismatch {
        /// 特徵索引
        index: usize,
        /// 抽取器名稱
        expected: &'static str,
        /// 模型宣告名稱
        actual: String,
    },
    /// 模型類別數超過動作白名單長度。
    #[error("LightGBM 模型類別數超過動作白名單（類別 {classes}，標籤 {labels}）")]
    TooManyClasses {
        /// 模型輸出類別數
        classes: usize,
        /// 白名單標籤數
        labels: usize,
    },
    /// 模型標籤不在 `ActionId` 白名單內。
    #[error("LightGBM 模型第 {class} 類標籤不在 ActionId 白名單內：{label}")]
    UnlistedAction {
        /// 類別索引
        class: usize,
        /// 原始標籤字串
        label: String,
    },
    /// 推論輸出類別超出標籤範圍（理論上不會發生，屬防禦性檢查）。
    #[error("LightGBM 推論類別超出標籤範圍（類別 {class}，機率向量 {classes}，標籤 {labels}）")]
    ClassOutOfRange {
        /// 類別索引
        class: usize,
        /// 機率向量長度
        classes: usize,
        /// 白名單標籤數
        labels: usize,
    },
    /// 白名單二次檢核失敗。
    #[error("動作不在 ActionId 白名單內：{action}")]
    WhitelistRejected {
        /// 被拒絕的動作字串
        action: String,
    },
    /// 信心門檻無效（非有限值或超出 `0.0..=1.0`）。
    #[error("LightGBM 信心門檻無效：{threshold}")]
    InvalidThreshold {
        /// 無效門檻值
        threshold: f32,
    },
    /// 推論信心值非有限值。
    #[error("LightGBM 推論信心值非有限值")]
    NonFiniteConfidence,
    /// 熱重載佇列已滿。
    #[error("LightGBM 熱重載佇列已滿（容量 {capacity}）")]
    ReloadQueueFull {
        /// 佇列容量
        capacity: usize,
    },
    /// 熱重載工作執行緒已停止。
    #[error("LightGBM 熱重載工作執行緒已停止")]
    ReloadWorkerStopped,
    /// 熱重載佇列容量為 0。
    #[error("LightGBM 熱重載佇列容量必須大於 0")]
    InvalidReloadCapacity,
    /// 無法啟動熱重載執行緒。
    #[error("無法啟動 LightGBM 熱重載執行緒：{reason}")]
    ReloadThreadSpawn {
        /// 底層原因
        reason: String,
    },
    /// 等待熱重載結果逾時。
    #[error("等待 LightGBM 熱重載結果逾時")]
    ReloadWaitTimeout,
}

/// 取得互斥鎖，鎖中毒時沿用內部值（不 panic）。
fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// 取得讀鎖，鎖中毒時沿用內部值（不 panic）。
fn read_unpoisoned<T>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    match lock.read() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// 取得寫鎖，鎖中毒時沿用內部值（不 panic）。
fn write_unpoisoned<T>(lock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    match lock.write() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// 建立格式錯誤。
fn invalid_format(line: usize, reason: impl Into<String>) -> LightGbmError {
    LightGbmError::InvalidFormat {
        line,
        reason: reason.into(),
    }
}

/// 模型類別索引 → [`ActionId`] 標籤映射。
///
/// `[待確認規格]` LightGBM `.txt` 不儲存類別名稱，因此類別順序由呼叫端提供；
/// 預設沿用 [`ActionId::ALL`] 的順序，且所有標籤必須通過 [`ActionId::parse`] 白名單。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionLabelMap {
    labels: Vec<ActionId>,
}

impl ActionLabelMap {
    /// 由 [`ActionId`] 清單建立映射（皆為白名單成員）。
    pub fn from_actions(actions: &[ActionId]) -> Self {
        Self {
            labels: actions.to_vec(),
        }
    }

    /// 由字串標籤建立映射，任何非白名單標籤即回傳 [`LightGbmError::UnlistedAction`]。
    pub fn from_names(names: &[&str]) -> Result<Self, LightGbmError> {
        let mut labels = Vec::with_capacity(names.len());
        for (class, name) in names.iter().enumerate() {
            let action = ActionId::parse(name).map_err(|_| LightGbmError::UnlistedAction {
                class,
                label: (*name).to_string(),
            })?;
            labels.push(action);
        }
        Ok(Self { labels })
    }

    /// 標籤數量。
    pub fn len(&self) -> usize {
        self.labels.len()
    }

    /// 是否為空映射。
    pub fn is_empty(&self) -> bool {
        self.labels.is_empty()
    }

    /// 取得指定類別的動作；超出範圍回傳 `None`。
    pub fn action(&self, class: usize) -> Option<ActionId> {
        self.labels.get(class).copied()
    }

    /// 全部標籤。
    pub fn labels(&self) -> &[ActionId] {
        &self.labels
    }
}

impl Default for ActionLabelMap {
    fn default() -> Self {
        Self::from_actions(&ActionId::ALL)
    }
}

/// 信心門檻檢核結果。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LightGbmOutcome {
    /// 信心達門檻，可直接採用。
    Accepted {
        /// 動作
        action: ActionId,
        /// 信心值（`0.0..=1.0`）
        confidence: f32,
        /// 檢核門檻
        threshold: f32,
    },
    /// 信心低於門檻，呼叫端應降級至 `evaluate_utility_params`。
    BelowThreshold {
        /// 動作
        action: ActionId,
        /// 信心值（`0.0..=1.0`）
        confidence: f32,
        /// 檢核門檻
        threshold: f32,
    },
}

impl LightGbmOutcome {
    /// 最終動作（不論是否達門檻）。
    pub fn action(self) -> ActionId {
        match self {
            Self::Accepted { action, .. } | Self::BelowThreshold { action, .. } => action,
        }
    }

    /// 信心值。
    pub fn confidence(self) -> f32 {
        match self {
            Self::Accepted { confidence, .. } | Self::BelowThreshold { confidence, .. } => {
                confidence
            }
        }
    }

    /// 檢核門檻。
    pub fn threshold(self) -> f32 {
        match self {
            Self::Accepted { threshold, .. } | Self::BelowThreshold { threshold, .. } => threshold,
        }
    }

    /// 是否達門檻。
    pub fn is_accepted(self) -> bool {
        matches!(self, Self::Accepted { .. })
    }

    /// 達門檻時回傳 `(動作, 信心值)`，否則 `None`（降級訊號）。
    pub fn accepted(self) -> Option<(ActionId, f32)> {
        match self {
            Self::Accepted {
                action, confidence, ..
            } => Some((action, confidence)),
            Self::BelowThreshold { .. } => None,
        }
    }
}

/// 以 [`LlmLightGbmParams::lightgbm_confidence_threshold`] 檢核推論結果。
///
/// 白名單與信心值皆會再次驗證；非法輸入回傳 [`LightGbmError`] 而非回退，
/// 由呼叫端記錄後降級至 `evaluate_utility_params`。
pub fn gate_lightgbm_outcome(
    action: ActionId,
    confidence: f32,
    params: &LlmLightGbmParams,
) -> Result<LightGbmOutcome, LightGbmError> {
    let threshold = params.lightgbm_confidence_threshold;
    if !threshold.is_finite() || !(0.0..=1.0).contains(&threshold) {
        return Err(LightGbmError::InvalidThreshold { threshold });
    }
    if !confidence.is_finite() {
        return Err(LightGbmError::NonFiniteConfidence);
    }
    match ActionId::parse(action.as_str()) {
        Ok(parsed) if parsed == action => {}
        _ => {
            return Err(LightGbmError::WhitelistRejected {
                action: action.as_str().to_string(),
            });
        }
    }
    let confidence = confidence.clamp(0.0, 1.0);
    if confidence >= threshold {
        Ok(LightGbmOutcome::Accepted {
            action,
            confidence,
            threshold,
        })
    } else {
        Ok(LightGbmOutcome::BelowThreshold {
            action,
            confidence,
            threshold,
        })
    }
}

/// LightGBM 推論引擎 trait 邊界（推論後端選型 `[待確認規格]`）。
pub trait LightGbmEngine: Send + Sync + std::fmt::Debug {
    /// 對固定維度特徵向量推論，回傳白名單動作與信心值。
    fn predict_action(&self, features: &[f32]) -> Result<(ActionId, f32), LightGbmError>;

    /// 模型預期特徵維度。
    fn feature_count(&self) -> usize;

    /// 模型輸出類別數。
    fn class_count(&self) -> usize;

    /// 推論並通過 [`LlmLightGbmParams`] 信心門檻檢核。
    fn predict_action_with_params(
        &self,
        features: &[f32],
        params: &LlmLightGbmParams,
    ) -> Result<LightGbmOutcome, LightGbmError> {
        let (action, confidence) = self.predict_action(features)?;
        gate_lightgbm_outcome(action, confidence, params)
    }
}

/// 模型載入 trait 邊界：熱重載於背景執行緒呼叫，負責 `Path → 引擎`。
pub trait LightGbmModelLoader: Send + Sync + std::fmt::Debug {
    /// 載入模型；失敗時不得 panic，須回傳 [`LightGbmError`]。
    fn load(&self, path: &Path) -> Result<Arc<dyn LightGbmEngine>, LightGbmError>;
}

/// LightGBM `objective` 支援的推論模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Objective {
    /// 多類別 softmax
    Multiclass,
    /// 多類別 one-vs-all sigmoid
    MulticlassOneVsAll,
    /// 二元分類 sigmoid
    Binary,
    /// 交叉熵二元分類 sigmoid
    CrossEntropy,
}

impl Objective {
    /// 解析 `objective=` 首個權杖。
    fn parse(raw: &str) -> Result<Self, LightGbmError> {
        let token = raw.split_whitespace().next().unwrap_or_default();
        match token {
            "multiclass" => Ok(Self::Multiclass),
            "multiclassova" => Ok(Self::MulticlassOneVsAll),
            "binary" => Ok(Self::Binary),
            "cross_entropy" => Ok(Self::CrossEntropy),
            other => Err(LightGbmError::UnsupportedObjective {
                objective: other.to_string(),
            }),
        }
    }

    /// 是否為多類別模式（輸出類別數等於 `num_class`）。
    const fn is_multiclass(self) -> bool {
        matches!(self, Self::Multiclass | Self::MulticlassOneVsAll)
    }
}

/// 單一決策樹（僅支援數值切分與常數葉節點）。
#[derive(Debug, Clone, PartialEq)]
struct Tree {
    num_leaves: usize,
    split_feature: Vec<u32>,
    threshold: Vec<f64>,
    decision_type: Vec<u8>,
    left_child: Vec<i32>,
    right_child: Vec<i32>,
    leaf_value: Vec<f64>,
}

impl Tree {
    /// 以已驗證的樹結構推論單棵樹輸出；非有限特徵依 default-left 旗標處理。
    fn predict(&self, values: &[f64]) -> f64 {
        if self.num_leaves <= 1 {
            return self.leaf_value.first().copied().unwrap_or(0.0);
        }
        let mut node = 0usize;
        // 載入期已驗證無環且所有內部節點可達，最多走 `num_leaves` 步。
        for _ in 0..self.num_leaves {
            let feature = self.split_feature[node] as usize;
            let value = values.get(feature).copied().unwrap_or(0.0);
            let default_left = self.decision_type[node] & DECISION_DEFAULT_LEFT_MASK != 0;
            let go_left = if value.is_finite() {
                value <= self.threshold[node]
            } else {
                default_left
            };
            let child = if go_left {
                self.left_child[node]
            } else {
                self.right_child[node]
            };
            if child < 0 {
                let Ok(leaf) = usize::try_from(-i64::from(child) - 1) else {
                    return 0.0;
                };
                return self.leaf_value.get(leaf).copied().unwrap_or(0.0);
            }
            node = child as usize;
        }
        0.0
    }
}

/// 純 Rust 解析的原生 LightGBM `.txt` 推論引擎。
#[derive(Debug, Clone, PartialEq)]
pub struct NativeLightGbmEngine {
    objective: Objective,
    num_class: usize,
    num_tree_per_iteration: usize,
    feature_count: usize,
    classes: usize,
    label_map: ActionLabelMap,
    trees: Vec<Tree>,
}

impl NativeLightGbmEngine {
    /// 自檔案載入模型（阻塞 I/O，請於啟動期或背景執行緒呼叫）。
    pub fn load_file(path: &Path, label_map: &ActionLabelMap) -> Result<Self, LightGbmError> {
        let metadata = fs::metadata(path).map_err(|source| LightGbmError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        if metadata.len() > LIGHTGBM_MODEL_MAX_BYTES {
            return Err(LightGbmError::ModelTooLarge {
                path: path.to_path_buf(),
                size: metadata.len(),
                limit: LIGHTGBM_MODEL_MAX_BYTES,
            });
        }
        let bytes = fs::read(path).map_err(|source| LightGbmError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        let text = String::from_utf8(bytes).map_err(|error| LightGbmError::InvalidEncoding {
            path: path.to_path_buf(),
            reason: error.to_string(),
        })?;
        Self::from_text_with_labels(&text, label_map.clone())
    }

    /// 自字串載入模型（預設 [`ActionLabelMap`] 白名單順序）。
    pub fn from_text(text: &str) -> Result<Self, LightGbmError> {
        Self::from_text_with_labels(text, ActionLabelMap::default())
    }

    /// 自字串載入模型並指定類別 → 動作映射。
    pub fn from_text_with_labels(
        text: &str,
        label_map: ActionLabelMap,
    ) -> Result<Self, LightGbmError> {
        if text.trim().is_empty() {
            return Err(invalid_format(1, "模型內容為空"));
        }
        let (header_entries, tree_blocks) = split_sections(text)?;
        let header = ModelSection {
            entries: &header_entries,
        };

        let objective = match header.get("objective") {
            Some(raw) => Objective::parse(raw)?,
            None => {
                return Err(invalid_format(
                    header.line_of("objective"),
                    "缺少必要欄位 `objective`",
                ));
            }
        };
        let num_class = optional_usize(&header, "num_class")?.unwrap_or(1);
        if objective.is_multiclass() && num_class < 2 {
            return Err(invalid_format(
                header.line_of("num_class"),
                format!("多類別模型的 num_class 必須 >= 2（實際 {num_class}）"),
            ));
        }

        let feature_count = resolve_feature_count(&header)?;
        if feature_count != FEATURE_COUNT {
            return Err(LightGbmError::FeatureCountMismatch {
                expected: FEATURE_COUNT,
                actual: feature_count,
            });
        }
        verify_feature_names(&header)?;

        let expected_tree_per_iteration = if objective.is_multiclass() {
            num_class
        } else {
            1
        };
        let num_tree_per_iteration = optional_usize(&header, "num_tree_per_iteration")?
            .unwrap_or(expected_tree_per_iteration);
        if num_tree_per_iteration != expected_tree_per_iteration {
            return Err(invalid_format(
                header.line_of("num_tree_per_iteration"),
                format!(
                    "num_tree_per_iteration {num_tree_per_iteration} 與 objective/num_class 不一致（預期 {expected_tree_per_iteration}）"
                ),
            ));
        }

        let classes = if objective.is_multiclass() {
            num_class
        } else {
            2
        };
        if classes > label_map.len() {
            return Err(LightGbmError::TooManyClasses {
                classes,
                labels: label_map.len(),
            });
        }

        if tree_blocks.is_empty() {
            return Err(invalid_format(1, "模型不含任何決策樹"));
        }
        if tree_blocks.len() > LIGHTGBM_MAX_TREES {
            return Err(invalid_format(
                1,
                format!(
                    "決策樹數量 {} 超過上限 {LIGHTGBM_MAX_TREES}",
                    tree_blocks.len()
                ),
            ));
        }
        if tree_blocks.len() % num_tree_per_iteration != 0 {
            return Err(invalid_format(
                1,
                format!(
                    "決策樹數量 {} 不是 num_tree_per_iteration {num_tree_per_iteration} 的整數倍",
                    tree_blocks.len()
                ),
            ));
        }

        let mut trees = Vec::with_capacity(tree_blocks.len());
        for (index, block) in tree_blocks.iter().enumerate() {
            trees.push(parse_tree(block, index, feature_count)?);
        }

        Ok(Self {
            objective,
            num_class,
            num_tree_per_iteration,
            feature_count,
            classes,
            label_map,
            trees,
        })
    }

    /// 模型預期特徵維度。
    pub fn feature_count(&self) -> usize {
        self.feature_count
    }

    /// 模型輸出類別數。
    pub fn class_count(&self) -> usize {
        self.classes
    }

    /// 模型決策樹總數。
    pub fn tree_count(&self) -> usize {
        self.trees.len()
    }

    /// 各類別機率（長度等於 [`Self::class_count`]）。
    pub fn predict_probabilities(&self, features: &[f32]) -> Result<Vec<f32>, LightGbmError> {
        if features.len() != self.feature_count {
            return Err(LightGbmError::FeatureCountMismatch {
                expected: self.feature_count,
                actual: features.len(),
            });
        }
        let values: Vec<f64> = features.iter().map(|value| f64::from(*value)).collect();
        let mut raw = vec![0.0_f64; self.num_tree_per_iteration];
        for (index, tree) in self.trees.iter().enumerate() {
            let slot = index % self.num_tree_per_iteration;
            if let Some(target) = raw.get_mut(slot) {
                *target += tree.predict(&values);
            }
        }
        let probabilities = match self.objective {
            Objective::Multiclass => softmax(&raw),
            Objective::MulticlassOneVsAll => {
                raw.iter().map(|score| sigmoid(*score) as f32).collect()
            }
            Objective::Binary | Objective::CrossEntropy => {
                let positive = sigmoid(raw.first().copied().unwrap_or(0.0));
                vec![(1.0 - positive) as f32, positive as f32]
            }
        };
        Ok(probabilities)
    }

    /// 由類別機率挑選白名單動作（信心值取最大機率）。
    fn select_action(&self, probabilities: &[f32]) -> Result<(ActionId, f32), LightGbmError> {
        let mut best = 0usize;
        for (index, probability) in probabilities.iter().enumerate() {
            if *probability > probabilities[best] {
                best = index;
            }
        }
        let confidence = probabilities.get(best).copied().unwrap_or(0.0);
        if !confidence.is_finite() {
            return Err(LightGbmError::NonFiniteConfidence);
        }
        let action = self
            .label_map
            .action(best)
            .ok_or(LightGbmError::ClassOutOfRange {
                class: best,
                classes: probabilities.len(),
                labels: self.label_map.len(),
            })?;
        Ok((action, confidence.clamp(0.0, 1.0)))
    }

    /// 推論白名單動作與信心值。
    pub fn predict_action(&self, features: &[f32]) -> Result<(ActionId, f32), LightGbmError> {
        let probabilities = self.predict_probabilities(features)?;
        self.select_action(&probabilities)
    }

    /// 原始類別分數（供除錯與測試；不做白名單映射）。
    pub fn raw_scores(&self, features: &[f32]) -> Result<Vec<f32>, LightGbmError> {
        if features.len() != self.feature_count {
            return Err(LightGbmError::FeatureCountMismatch {
                expected: self.feature_count,
                actual: features.len(),
            });
        }
        let values: Vec<f64> = features.iter().map(|value| f64::from(*value)).collect();
        let mut raw = vec![0.0_f64; self.num_tree_per_iteration];
        for (index, tree) in self.trees.iter().enumerate() {
            let slot = index % self.num_tree_per_iteration;
            if let Some(target) = raw.get_mut(slot) {
                *target += tree.predict(&values);
            }
        }
        Ok(raw.into_iter().map(|value| value as f32).collect())
    }
}

impl LightGbmEngine for NativeLightGbmEngine {
    fn predict_action(&self, features: &[f32]) -> Result<(ActionId, f32), LightGbmError> {
        let probabilities = self.predict_probabilities(features)?;
        self.select_action(&probabilities)
    }

    fn feature_count(&self) -> usize {
        self.feature_count
    }

    fn class_count(&self) -> usize {
        self.classes
    }
}

/// 原生 `.txt` 模型載入器（推論後端選型替換點）。
#[derive(Debug, Clone, Default)]
pub struct NativeLightGbmLoader {
    label_map: ActionLabelMap,
}

impl NativeLightGbmLoader {
    /// 以指定類別 → 動作映射建立載入器。
    pub fn new(label_map: ActionLabelMap) -> Self {
        Self { label_map }
    }

    /// 目前使用的類別映射。
    pub fn label_map(&self) -> &ActionLabelMap {
        &self.label_map
    }
}

impl LightGbmModelLoader for NativeLightGbmLoader {
    fn load(&self, path: &Path) -> Result<Arc<dyn LightGbmEngine>, LightGbmError> {
        let engine = NativeLightGbmEngine::load_file(path, &self.label_map)?;
        Ok(Arc::new(engine))
    }
}

/// 熱重載後模型資訊。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelInfo {
    path: PathBuf,
    generation: u64,
    feature_count: usize,
    class_count: usize,
}

impl ModelInfo {
    fn new(path: PathBuf, generation: u64, feature_count: usize, class_count: usize) -> Self {
        Self {
            path,
            generation,
            feature_count,
            class_count,
        }
    }

    /// 模型路徑。
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 套用後的世代編號（每次成功熱重載遞增）。
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// 特徵維度。
    pub fn feature_count(&self) -> usize {
        self.feature_count
    }

    /// 輸出類別數。
    pub fn class_count(&self) -> usize {
        self.class_count
    }
}

/// 熱重載狀態快照。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReloadStatus {
    generation: u64,
    inflight: usize,
    successful_reloads: u64,
    last_error: Option<String>,
    last_path: Option<PathBuf>,
}

impl ReloadStatus {
    /// 目前模型世代。
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// 在途（排隊 + 載入中）的重載請求數。
    pub fn inflight(&self) -> usize {
        self.inflight
    }

    /// 成功熱重載次數。
    pub fn successful_reloads(&self) -> u64 {
        self.successful_reloads
    }

    /// 最近一次失敗原因；成功重載後清空。
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// 最近一次請求的模型路徑。
    pub fn last_path(&self) -> Option<&Path> {
        self.last_path.as_deref()
    }
}

/// 模型檔變更簽章（長度 + 修改時間）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelFileSignature {
    len: u64,
    modified: Option<SystemTime>,
}

impl ModelFileSignature {
    /// 讀取模型檔簽章（metadata I/O）。
    pub fn read(path: &Path) -> Result<Self, LightGbmError> {
        let metadata = fs::metadata(path).map_err(|source| LightGbmError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Ok(Self {
            len: metadata.len(),
            modified: metadata.modified().ok(),
        })
    }

    /// 檔案長度（bytes）。
    pub fn len(&self) -> u64 {
        self.len
    }

    /// 檔案是否為空。
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

/// 熱重載票據：單次請求結果（通道容量為 1 則訊息）。
pub struct ReloadTicket {
    receiver: Receiver<Result<ModelInfo, LightGbmError>>,
}

impl ReloadTicket {
    /// 阻塞等待結果（應於背景執行緒或測試呼叫）。
    pub fn wait(self) -> Result<ModelInfo, LightGbmError> {
        match self.receiver.recv() {
            Ok(result) => result,
            Err(_) => Err(LightGbmError::ReloadWorkerStopped),
        }
    }

    /// 有超時上限地等待結果。
    pub fn wait_timeout(self, timeout: std::time::Duration) -> Result<ModelInfo, LightGbmError> {
        match self.receiver.recv_timeout(timeout) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => Err(LightGbmError::ReloadWaitTimeout),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(LightGbmError::ReloadWorkerStopped),
        }
    }
}

/// 共享模型插槽：原子替換、世代計數與狀態記錄。
#[derive(Clone)]
struct ModelSlot {
    current: Arc<RwLock<Arc<dyn LightGbmEngine>>>,
    generation: Arc<AtomicU64>,
    status: Arc<Mutex<ReloadStatus>>,
}

impl ModelSlot {
    fn new(engine: Arc<dyn LightGbmEngine>) -> Self {
        let status = ReloadStatus {
            generation: INITIAL_GENERATION,
            ..ReloadStatus::default()
        };
        Self {
            current: Arc::new(RwLock::new(engine)),
            generation: Arc::new(AtomicU64::new(INITIAL_GENERATION)),
            status: Arc::new(Mutex::new(status)),
        }
    }

    /// 取得目前模型（短暫持有讀鎖後複製 `Arc`）。
    fn engine(&self) -> Arc<dyn LightGbmEngine> {
        read_unpoisoned(&self.current).clone()
    }

    /// 原子替換模型並遞增世代。
    fn install(&self, engine: Arc<dyn LightGbmEngine>, path: &Path) -> ModelInfo {
        let feature_count = engine.feature_count();
        let class_count = engine.class_count();
        *write_unpoisoned(&self.current) = engine;
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        {
            let mut status = lock_unpoisoned(&self.status);
            status.generation = generation;
            status.successful_reloads += 1;
            status.last_error = None;
            status.last_path = Some(path.to_path_buf());
        }
        ModelInfo::new(path.to_path_buf(), generation, feature_count, class_count)
    }

    /// 記錄失敗（保留目前模型）。
    fn record_failure(&self, path: &Path, error: &LightGbmError) {
        let mut status = lock_unpoisoned(&self.status);
        status.last_error = Some(error.to_string());
        status.last_path = Some(path.to_path_buf());
    }

    /// 以在途計數更新狀態快照。
    fn sync_inflight(&self, inflight: usize) {
        lock_unpoisoned(&self.status).inflight = inflight;
    }
}

/// 背景熱重載工作項目。
struct ReloadJob {
    path: PathBuf,
    ticket: mpsc::Sender<Result<ModelInfo, LightGbmError>>,
}

/// 有界佇列的背景下載工作執行緒。
struct ReloadWorker {
    sender: Option<SyncSender<ReloadJob>>,
    join: Option<JoinHandle<()>>,
    capacity: usize,
}

impl Drop for ReloadWorker {
    fn drop(&mut self) {
        self.sender.take();
        if let Some(join) = self.join.take()
            && join.join().is_err()
        {
            tracing::warn!("LightGBM 熱重載執行緒結束時回報 panic");
        }
    }
}

/// 熱重載背景迴圈：載入 → 原子替換 → 回報票據；失敗保留舊模型。
fn reload_worker_loop(
    receiver: Receiver<ReloadJob>,
    slot: ModelSlot,
    loader: Arc<dyn LightGbmModelLoader>,
    inflight: Arc<AtomicUsize>,
) {
    while let Ok(job) = receiver.recv() {
        let result = match loader.load(&job.path) {
            Ok(engine) => Ok(slot.install(engine, &job.path)),
            Err(error) => {
                slot.record_failure(&job.path, &error);
                Err(error)
            }
        };
        let remaining = inflight.fetch_sub(1, Ordering::SeqCst).saturating_sub(1);
        slot.sync_inflight(remaining);
        if job.ticket.send(result).is_err() {
            tracing::debug!("LightGBM 熱重載票據已被丟棄");
        }
    }
}

/// 支援原子熱重載的 LightGBM 推論 runtime。
///
/// 推論僅短暫持有 `RwLock` 讀鎖並複製 `Arc`，重載於背景執行緒完成後以寫鎖
/// 原子替換，因此推論在重載期間不會看到半載入的模型，也不會阻塞 ECS Tick。
pub struct LightGbmRuntime {
    slot: ModelSlot,
    worker: ReloadWorker,
    loader: Arc<dyn LightGbmModelLoader>,
    inflight: Arc<AtomicUsize>,
    last_signature: Mutex<Option<(PathBuf, ModelFileSignature)>>,
}

impl std::fmt::Debug for LightGbmRuntime {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LightGbmRuntime")
            .field("generation", &self.slot.generation.load(Ordering::SeqCst))
            .field("inflight", &self.inflight.load(Ordering::SeqCst))
            .field("capacity", &self.worker.capacity)
            .finish_non_exhaustive()
    }
}

impl LightGbmRuntime {
    /// 以既有引擎建立 runtime（預設有界佇列容量）。
    pub fn new(engine: Arc<dyn LightGbmEngine>) -> Result<Self, LightGbmError> {
        Self::with_loader(
            engine,
            Arc::new(NativeLightGbmLoader::default()),
            DEFAULT_RELOAD_QUEUE_CAPACITY,
        )
    }

    /// 以既有引擎與指定載入器建立 runtime。
    pub fn with_loader(
        engine: Arc<dyn LightGbmEngine>,
        loader: Arc<dyn LightGbmModelLoader>,
        queue_capacity: usize,
    ) -> Result<Self, LightGbmError> {
        if queue_capacity == 0 {
            return Err(LightGbmError::InvalidReloadCapacity);
        }
        let slot = ModelSlot::new(engine);
        let inflight = Arc::new(AtomicUsize::new(0));
        let (sender, receiver) = mpsc::sync_channel(queue_capacity);
        let join = thread::Builder::new()
            .name("lightgbm-reload".to_string())
            .spawn({
                let slot = slot.clone();
                let loader = Arc::clone(&loader);
                let inflight = Arc::clone(&inflight);
                move || reload_worker_loop(receiver, slot, loader, inflight)
            })
            .map_err(|source| LightGbmError::ReloadThreadSpawn {
                reason: source.to_string(),
            })?;
        Ok(Self {
            slot,
            worker: ReloadWorker {
                sender: Some(sender),
                join: Some(join),
                capacity: queue_capacity,
            },
            loader,
            inflight,
            last_signature: Mutex::new(None),
        })
    }

    /// 同步載入模型並建立 runtime（僅供啟動期或背景執行緒呼叫）。
    pub fn load(path: impl AsRef<Path>) -> Result<Self, LightGbmError> {
        Self::load_with_loader(
            path,
            Arc::new(NativeLightGbmLoader::default()),
            DEFAULT_RELOAD_QUEUE_CAPACITY,
        )
    }

    /// 以指定載入器同步載入模型並建立 runtime。
    pub fn load_with_loader(
        path: impl AsRef<Path>,
        loader: Arc<dyn LightGbmModelLoader>,
        queue_capacity: usize,
    ) -> Result<Self, LightGbmError> {
        let path = path.as_ref();
        let engine = loader.load(path)?;
        let runtime = Self::with_loader(engine, loader, queue_capacity)?;
        lock_unpoisoned(&runtime.slot.status).last_path = Some(path.to_path_buf());
        runtime.remember_signature(path);
        Ok(runtime)
    }

    /// 推論白名單動作與信心值（短暫讀鎖，重載期間不阻塞）。
    pub fn predict_action(&self, features: &[f32]) -> Result<(ActionId, f32), LightGbmError> {
        let engine = self.slot.engine();
        engine.predict_action(features)
    }

    /// 推論並通過 [`LlmLightGbmParams`] 信心門檻檢核。
    pub fn predict_action_with_params(
        &self,
        features: &[f32],
        params: &LlmLightGbmParams,
    ) -> Result<LightGbmOutcome, LightGbmError> {
        let engine = self.slot.engine();
        engine.predict_action_with_params(features, params)
    }

    /// 目前模型特徵維度。
    pub fn feature_count(&self) -> usize {
        self.slot.engine().feature_count()
    }

    /// 目前模型輸出類別數。
    pub fn class_count(&self) -> usize {
        self.slot.engine().class_count()
    }

    /// 目前熱重載狀態快照。
    pub fn reload_status(&self) -> ReloadStatus {
        lock_unpoisoned(&self.slot.status).clone()
    }

    /// 熱重載有界佇列容量。
    pub fn queue_capacity(&self) -> usize {
        self.worker.capacity
    }

    /// 非阻塞投遞背景熱重載；佇列滿或工作執行緒停止時回傳 [`LightGbmError`]。
    pub fn reload_in_background(
        &self,
        path: impl Into<PathBuf>,
    ) -> Result<ReloadTicket, LightGbmError> {
        let path = path.into();
        let (ticket, receiver) = mpsc::channel();
        let Some(sender) = self.worker.sender.as_ref() else {
            return Err(LightGbmError::ReloadWorkerStopped);
        };
        let queued = self.inflight.fetch_add(1, Ordering::SeqCst) + 1;
        match sender.try_send(ReloadJob {
            path: path.clone(),
            ticket,
        }) {
            Ok(()) => {
                {
                    let mut status = lock_unpoisoned(&self.slot.status);
                    status.last_path = Some(path);
                    status.inflight = queued;
                }
                Ok(ReloadTicket { receiver })
            }
            Err(TrySendError::Full(_)) => {
                let remaining = self
                    .inflight
                    .fetch_sub(1, Ordering::SeqCst)
                    .saturating_sub(1);
                self.slot.sync_inflight(remaining);
                Err(LightGbmError::ReloadQueueFull {
                    capacity: self.worker.capacity,
                })
            }
            Err(TrySendError::Disconnected(_)) => {
                let remaining = self
                    .inflight
                    .fetch_sub(1, Ordering::SeqCst)
                    .saturating_sub(1);
                self.slot.sync_inflight(remaining);
                Err(LightGbmError::ReloadWorkerStopped)
            }
        }
    }

    /// 於呼叫端執行緒同步載入並原子替換（供啟動期或背景工作使用）。
    pub fn reload_blocking(&self, path: impl AsRef<Path>) -> Result<ModelInfo, LightGbmError> {
        let path = path.as_ref();
        let engine = self.loader.load(path)?;
        Ok(self.slot.install(engine, path))
    }

    /// 檔案簽章變更時投遞背景重載；未變更回傳 `Ok(None)`。
    ///
    /// `[待確認規格]` 變更偵測採「長度 + 修改時間」，輪詢時機由呼叫端排程決定；
    /// 重載失敗時保留舊模型，簽章仍已記錄，需由呼叫端重新投遞。
    pub fn reload_if_changed(
        &self,
        path: impl AsRef<Path>,
    ) -> Result<Option<ReloadTicket>, LightGbmError> {
        let path = path.as_ref();
        let signature = ModelFileSignature::read(path)?;
        if self.signature_matches(path, signature) {
            return Ok(None);
        }
        let ticket = self.reload_in_background(path.to_path_buf())?;
        *lock_unpoisoned(&self.last_signature) = Some((path.to_path_buf(), signature));
        Ok(Some(ticket))
    }

    /// 記錄模型檔簽章（載入成功後呼叫）。
    fn remember_signature(&self, path: &Path) {
        if let Ok(signature) = ModelFileSignature::read(path) {
            *lock_unpoisoned(&self.last_signature) = Some((path.to_path_buf(), signature));
        }
    }

    /// 簽章是否與上次記錄一致。
    fn signature_matches(&self, path: &Path, signature: ModelFileSignature) -> bool {
        let guard = lock_unpoisoned(&self.last_signature);
        match guard.as_ref() {
            Some((known_path, known_signature)) => {
                known_path == path && *known_signature == signature
            }
            None => false,
        }
    }
}

impl LightGbmEngine for LightGbmRuntime {
    fn predict_action(&self, features: &[f32]) -> Result<(ActionId, f32), LightGbmError> {
        let engine = self.slot.engine();
        engine.predict_action(features)
    }

    fn feature_count(&self) -> usize {
        self.slot.engine().feature_count()
    }

    fn class_count(&self) -> usize {
        self.slot.engine().class_count()
    }
}

/// 單一模型區塊的鍵值行（保留行號以便錯誤定位）。
struct ModelEntry<'a> {
    key: &'a str,
    value: &'a str,
    line: usize,
}

/// 模型區塊查詢包裝。
struct ModelSection<'a> {
    entries: &'a [ModelEntry<'a>],
}

impl<'a> ModelSection<'a> {
    fn get(&self, key: &str) -> Option<&'a str> {
        self.entries
            .iter()
            .find(|entry| entry.key == key)
            .map(|entry| entry.value)
    }

    fn line_of(&self, key: &str) -> usize {
        self.entries
            .iter()
            .find(|entry| entry.key == key)
            .map_or(1, |entry| entry.line)
    }
}

/// 切分標頭與各 `Tree=` 區塊。
fn split_sections(
    text: &str,
) -> Result<(Vec<ModelEntry<'_>>, Vec<Vec<ModelEntry<'_>>>), LightGbmError> {
    let mut header: Vec<ModelEntry<'_>> = Vec::new();
    let mut blocks: Vec<Vec<ModelEntry<'_>>> = Vec::new();
    for (offset, raw_line) in text.lines().enumerate() {
        let line_no = offset + 1;
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if line == "end of trees" {
            break;
        }
        if line == "tree" {
            continue;
        }
        if line.starts_with("Tree=") {
            blocks.push(Vec::new());
        }
        let Some((key, value)) = line.split_once('=') else {
            return Err(invalid_format(line_no, format!("無法解析模型行 `{line}`")));
        };
        let entry = ModelEntry {
            key: key.trim(),
            value: value.trim(),
            line: line_no,
        };
        match blocks.last_mut() {
            Some(block) => block.push(entry),
            None => header.push(entry),
        }
    }
    Ok((header, blocks))
}

/// 解析無號整數字段；缺省回傳 `None`。
fn optional_usize(section: &ModelSection<'_>, key: &str) -> Result<Option<usize>, LightGbmError> {
    match section.get(key) {
        None => Ok(None),
        Some(value) => value.parse::<usize>().map(Some).map_err(|_| {
            invalid_format(
                section.line_of(key),
                format!("`{key}` 不是合法無號整數：{value}"),
            )
        }),
    }
}

/// 解析必要無號整數字段。
fn required_usize(section: &ModelSection<'_>, key: &str) -> Result<usize, LightGbmError> {
    optional_usize(section, key)?
        .ok_or_else(|| invalid_format(section.line_of(key), format!("缺少必要欄位 `{key}`")))
}

/// 解析以空白分隔的 `f64` 陣列；`required` 為 `false` 時缺省視為空陣列。
fn f64_list(
    section: &ModelSection<'_>,
    key: &str,
    required: bool,
) -> Result<Vec<f64>, LightGbmError> {
    match section.get(key) {
        Some(value) => value
            .split_whitespace()
            .map(|token| {
                token.parse::<f64>().map_err(|_| {
                    invalid_format(
                        section.line_of(key),
                        format!("`{key}` 含非數值欄位 `{token}`"),
                    )
                })
            })
            .collect(),
        None if required => Err(invalid_format(
            section.line_of(key),
            format!("缺少必要欄位 `{key}`"),
        )),
        None => Ok(Vec::new()),
    }
}

/// 解析以空白分隔的 `u32` 陣列。
fn u32_list(
    section: &ModelSection<'_>,
    key: &str,
    required: bool,
) -> Result<Vec<u32>, LightGbmError> {
    match section.get(key) {
        Some(value) => value
            .split_whitespace()
            .map(|token| {
                token.parse::<u32>().map_err(|_| {
                    invalid_format(
                        section.line_of(key),
                        format!("`{key}` 含非無號整數欄位 `{token}`"),
                    )
                })
            })
            .collect(),
        None if required => Err(invalid_format(
            section.line_of(key),
            format!("缺少必要欄位 `{key}`"),
        )),
        None => Ok(Vec::new()),
    }
}

/// 解析以空白分隔的 `i32` 陣列。
fn i32_list(
    section: &ModelSection<'_>,
    key: &str,
    required: bool,
) -> Result<Vec<i32>, LightGbmError> {
    match section.get(key) {
        Some(value) => value
            .split_whitespace()
            .map(|token| {
                token.parse::<i32>().map_err(|_| {
                    invalid_format(
                        section.line_of(key),
                        format!("`{key}` 含非整數欄位 `{token}`"),
                    )
                })
            })
            .collect(),
        None if required => Err(invalid_format(
            section.line_of(key),
            format!("缺少必要欄位 `{key}`"),
        )),
        None => Ok(Vec::new()),
    }
}

/// 解析以空白分隔的 `u8` 陣列（`decision_type`）。
fn u8_list(
    section: &ModelSection<'_>,
    key: &str,
    required: bool,
) -> Result<Vec<u8>, LightGbmError> {
    match section.get(key) {
        Some(value) => value
            .split_whitespace()
            .map(|token| {
                token.parse::<u8>().map_err(|_| {
                    invalid_format(
                        section.line_of(key),
                        format!("`{key}` 含非位元組欄位 `{token}`"),
                    )
                })
            })
            .collect(),
        None if required => Err(invalid_format(
            section.line_of(key),
            format!("缺少必要欄位 `{key}`"),
        )),
        None => Ok(Vec::new()),
    }
}

/// 解析模型特徵維度（優先 `feature_names`，其次 `max_feature_idx`）。
fn resolve_feature_count(header: &ModelSection<'_>) -> Result<usize, LightGbmError> {
    let names = header
        .get("feature_names")
        .map(|value| value.split_whitespace().count());
    let max_feature_idx = optional_usize(header, "max_feature_idx")?;
    match (names, max_feature_idx) {
        (Some(count), Some(max)) => {
            let declared = max.checked_add(1).ok_or_else(|| {
                invalid_format(header.line_of("max_feature_idx"), "max_feature_idx 溢位")
            })?;
            if count != declared {
                return Err(invalid_format(
                    header.line_of("feature_names"),
                    format!("feature_names 數量 {count} 與 max_feature_idx+1 {declared} 不一致"),
                ));
            }
            Ok(count)
        }
        (Some(count), None) => Ok(count),
        (None, Some(max)) => max.checked_add(1).ok_or_else(|| {
            invalid_format(header.line_of("max_feature_idx"), "max_feature_idx 溢位")
        }),
        (None, None) => Err(invalid_format(
            header.line_of("max_feature_idx"),
            "缺少 `max_feature_idx` 與 `feature_names`，無法判定特徵維度",
        )),
    }
}

/// 驗證模型特徵名稱與 [`FEATURE_NAMES`] 完全一致（未宣告時略過）。
fn verify_feature_names(header: &ModelSection<'_>) -> Result<(), LightGbmError> {
    let Some(raw) = header.get("feature_names") else {
        return Ok(());
    };
    for (index, expected) in FEATURE_NAMES.iter().enumerate() {
        match raw.split_whitespace().nth(index) {
            Some(actual) if actual == *expected => {}
            Some(actual) => {
                return Err(LightGbmError::FeatureNameMismatch {
                    index,
                    expected,
                    actual: actual.to_string(),
                });
            }
            None => {
                return Err(LightGbmError::FeatureCountMismatch {
                    expected: FEATURE_COUNT,
                    actual: index,
                });
            }
        }
    }
    Ok(())
}

/// 解析單一決策樹區塊並驗證結構完整性。
fn parse_tree(
    entries: &[ModelEntry<'_>],
    index: usize,
    feature_count: usize,
) -> Result<Tree, LightGbmError> {
    let section = ModelSection { entries };
    if section.get("is_linear").is_some_and(|value| value == "1") {
        return Err(LightGbmError::UnsupportedLinearTree { tree: index });
    }
    let num_leaves = required_usize(&section, "num_leaves")?;
    if num_leaves == 0 || num_leaves > LIGHTGBM_MAX_LEAVES_PER_TREE {
        return Err(invalid_format(
            section.line_of("num_leaves"),
            format!("num_leaves 超出允許範圍：{num_leaves}"),
        ));
    }
    let leaf_value = f64_list(&section, "leaf_value", true)?;
    if leaf_value.len() != num_leaves {
        return Err(invalid_format(
            section.line_of("leaf_value"),
            format!(
                "決策樹 {index} 的 leaf_value 數量 {} 與 num_leaves {num_leaves} 不一致",
                leaf_value.len()
            ),
        ));
    }
    if leaf_value.iter().any(|value| !value.is_finite()) {
        return Err(invalid_format(
            section.line_of("leaf_value"),
            format!("決策樹 {index} 含非有限葉節點值"),
        ));
    }
    if num_leaves == 1 {
        return Ok(Tree {
            num_leaves,
            split_feature: Vec::new(),
            threshold: Vec::new(),
            decision_type: Vec::new(),
            left_child: Vec::new(),
            right_child: Vec::new(),
            leaf_value,
        });
    }

    let internal = num_leaves - 1;
    let split_feature = u32_list(&section, "split_feature", true)?;
    let threshold = f64_list(&section, "threshold", true)?;
    let left_child = i32_list(&section, "left_child", true)?;
    let right_child = i32_list(&section, "right_child", true)?;
    let mut decision_type = u8_list(&section, "decision_type", false)?;
    if decision_type.is_empty() {
        decision_type = vec![0; internal];
    }

    for (key, actual) in [
        ("split_feature", split_feature.len()),
        ("threshold", threshold.len()),
        ("left_child", left_child.len()),
        ("right_child", right_child.len()),
        ("decision_type", decision_type.len()),
    ] {
        if actual != internal {
            return Err(invalid_format(
                section.line_of(key),
                format!("決策樹 {index} 的 `{key}` 數量 {actual} 與內部節點數 {internal} 不一致"),
            ));
        }
    }

    for (node, feature) in split_feature.iter().enumerate() {
        if *feature as usize >= feature_count {
            return Err(invalid_format(
                section.line_of("split_feature"),
                format!(
                    "決策樹 {index} 節點 {node} 的 split_feature {feature} 超出特徵維度 {feature_count}"
                ),
            ));
        }
    }
    if decision_type
        .iter()
        .any(|decision| decision & DECISION_CATEGORICAL_MASK != 0)
    {
        return Err(LightGbmError::UnsupportedCategoricalSplit { tree: index });
    }
    if threshold.iter().any(|value| !value.is_finite()) {
        return Err(invalid_format(
            section.line_of("threshold"),
            format!("決策樹 {index} 含非有限切分門檻"),
        ));
    }

    validate_tree_graph(&section, index, num_leaves, &left_child, &right_child)?;

    Ok(Tree {
        num_leaves,
        split_feature,
        threshold,
        decision_type,
        left_child,
        right_child,
        leaf_value,
    })
}

/// 驗證決策樹圖：無環、子節點索引合法、所有節點可達。
fn validate_tree_graph(
    section: &ModelSection<'_>,
    index: usize,
    num_leaves: usize,
    left_child: &[i32],
    right_child: &[i32],
) -> Result<(), LightGbmError> {
    let internal = num_leaves - 1;
    let mut visited_internal = vec![false; internal];
    let mut visited_leaf = vec![false; num_leaves];
    let mut stack = vec![0usize];
    let mut visited_nodes = 0usize;

    while let Some(node) = stack.pop() {
        visited_nodes += 1;
        if visited_nodes > internal {
            return Err(invalid_format(
                section.line_of("left_child"),
                format!("決策樹 {index} 存在環或重複子節點"),
            ));
        }
        let Some(flag) = visited_internal.get_mut(node) else {
            return Err(invalid_format(
                section.line_of("left_child"),
                format!("決策樹 {index} 的內部子節點索引 {node} 超出內部節點數 {internal}"),
            ));
        };
        *flag = true;
        for child in [left_child[node], right_child[node]] {
            if child < 0 {
                let leaf = usize::try_from(-i64::from(child) - 1).map_err(|_| {
                    invalid_format(
                        section.line_of("left_child"),
                        format!("決策樹 {index} 的葉節點索引無法轉換"),
                    )
                })?;
                match visited_leaf.get_mut(leaf) {
                    Some(flag) => *flag = true,
                    None => {
                        return Err(invalid_format(
                            section.line_of("left_child"),
                            format!(
                                "決策樹 {index} 的葉節點索引 {leaf} 超出 num_leaves {num_leaves}"
                            ),
                        ));
                    }
                }
            } else {
                let next = usize::try_from(child).map_err(|_| {
                    invalid_format(
                        section.line_of("left_child"),
                        format!("決策樹 {index} 的子節點索引無法轉換"),
                    )
                })?;
                if next >= internal {
                    return Err(invalid_format(
                        section.line_of("left_child"),
                        format!("決策樹 {index} 的內部子節點索引 {next} 超出內部節點數 {internal}"),
                    ));
                }
                stack.push(next);
            }
        }
    }

    if visited_internal.iter().any(|flag| !flag) {
        return Err(invalid_format(
            section.line_of("left_child"),
            format!("決策樹 {index} 存在不可達的內部節點"),
        ));
    }
    if visited_leaf.iter().any(|flag| !flag) {
        return Err(invalid_format(
            section.line_of("leaf_value"),
            format!("決策樹 {index} 存在不可達的葉節點"),
        ));
    }
    Ok(())
}

/// sigmoid（數值穩定版本）。
fn sigmoid(score: f64) -> f64 {
    if score >= 0.0 {
        1.0 / (1.0 + (-score).exp())
    } else {
        let exp = score.exp();
        exp / (1.0 + exp)
    }
}

/// softmax（先扣最大分數避免溢位），輸出 `f32` 機率。
fn softmax(scores: &[f64]) -> Vec<f32> {
    let max = scores.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    if !max.is_finite() {
        let uniform = if scores.is_empty() {
            0.0
        } else {
            1.0 / scores.len() as f32
        };
        return vec![uniform; scores.len()];
    }
    let exps: Vec<f64> = scores.iter().map(|score| (score - max).exp()).collect();
    let sum: f64 = exps.iter().sum();
    if !sum.is_finite() || sum <= 0.0 {
        return vec![0.0; scores.len()];
    }
    exps.iter().map(|value| (value / sum) as f32).collect()
}

#[cfg(test)]
mod tests {
    use std::thread;
    use std::time::Duration;

    use super::*;

    /// 建立包含固定 35 維特徵名稱的模型標頭。
    fn header(num_class: usize, objective: &str) -> String {
        format!(
            "tree\nversion=v4\nnum_class={num_class}\nnum_tree_per_iteration={num_class}\nlabel_index=0\nmax_feature_idx={}\nobjective={objective}\nfeature_names={}\n\n",
            FEATURE_COUNT - 1,
            FEATURE_NAMES.join(" ")
        )
    }

    /// 建立單一門檻（feature 0）的兩葉決策樹區塊。
    fn tree_block(index: usize, threshold: &str, left: &str, right: &str) -> String {
        format!(
            "Tree={index}\nnum_leaves=2\nnum_cat=0\nsplit_feature=0\nsplit_gain=1\nthreshold={threshold}\ndecision_type=2\nleft_child=-1\nright_child=-2\nleaf_value={left} {right}\nleaf_weight=1 1\nleaf_count=1 1\ninternal_value=0\ninternal_weight=0\ninternal_count=2\nshrinkage=1\nis_linear=0\n\n"
        )
    }

    /// 三類別模型：`left`／`right` 分別為各類別樹的左／右葉節點值。
    fn three_class_model(left: [&str; 3], right: [&str; 3]) -> String {
        let mut text = header(3, "multiclass num_class:3");
        for index in 0..3 {
            text.push_str(&tree_block(index, "0.5", left[index], right[index]));
        }
        text
    }

    /// 特徵向量：feature 0 給定，其餘為 0。
    fn features_with_first(value: f32) -> [f32; FEATURE_COUNT] {
        let mut features = [0.0_f32; FEATURE_COUNT];
        features[0] = value;
        features
    }

    fn engine(text: &str) -> NativeLightGbmEngine {
        NativeLightGbmEngine::from_text(text).expect("測試模型應可載入")
    }

    fn model_file(dir: &tempfile::TempDir, name: &str, text: &str) -> PathBuf {
        let path = dir.path().join(name);
        fs::write(&path, text).expect("測試模型寫入失敗");
        path
    }

    #[test]
    fn native_model_predicts_whitelisted_action() {
        let model = engine(&three_class_model(
            ["-2.0", "2.0", "-4.0"],
            ["2.0", "-2.0", "-4.0"],
        ));
        assert_eq!(model.feature_count(), FEATURE_COUNT);
        assert_eq!(model.class_count(), 3);
        assert_eq!(model.tree_count(), 3);

        let (action, confidence) = model
            .predict_action(&features_with_first(0.9))
            .expect("推論應成功");
        assert_eq!(action, ActionId::Attack);
        assert!(confidence > 0.6);

        let (action, _) = model
            .predict_action(&features_with_first(0.1))
            .expect("推論應成功");
        assert_eq!(action, ActionId::Approach);
    }

    #[test]
    fn non_finite_feature_routes_default_left() {
        let model = engine(&three_class_model(
            ["2.0", "-2.0", "-4.0"],
            ["-2.0", "2.0", "-4.0"],
        ));
        for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let (action, confidence) = model
                .predict_action(&features_with_first(value))
                .expect("非有限特徵不得造成錯誤");
            assert_eq!(action, ActionId::Attack);
            assert!(confidence.is_finite());
        }
    }

    #[test]
    fn corrupted_models_return_err_without_panic() {
        let cases = [
            "not a lightgbm model",
            "",
            "tree\nversion=v4\nobjective=multiclass num_class:3\nfeature_names=a\nTree=0\nnum_leaves=2\nleaf_value=1 2\n",
            "tree\nnum_class=1\nobjective=multiclass num_class:3\nmax_feature_idx=0\nTree=0\nnum_leaves=3\nsplit_feature=0 0\nthreshold=1 2\ndecision_type=2 2\nleft_child=-1 -2\nright_child=1 -3\nleaf_value=1 2\n",
            "tree\nversion=v4\nnum_class=1\nobjective=regression\nmax_feature_idx=34\nTree=0\nnum_leaves=1\nleaf_value=0.5\n",
            "tree\nversion=v4\nnum_class=3\nnum_tree_per_iteration=3\nobjective=multiclass num_class:3\nmax_feature_idx=34\nfeature_names=a b\nTree=0\nnum_leaves=2\nsplit_feature=0\nthreshold=1\ndecision_type=2\nleft_child=-1\nright_child=-2\nleaf_value=1 2\n",
            "tree\nversion=v4\nnum_class=1\nobjective=binary sigmoid:1\nmax_feature_idx=2\nfeature_names=a b c\nTree=0\nnum_leaves=2\nsplit_feature=0\nthreshold=1\ndecision_type=3\nleft_child=-1\nright_child=-2\nleaf_value=1 2\n",
        ];
        for text in cases {
            assert!(
                NativeLightGbmEngine::from_text(text).is_err(),
                "損壞模型必須回傳 Err：{text}"
            );
        }
    }

    #[test]
    fn feature_dimension_and_names_are_enforced() {
        let too_few_names = "tree\nversion=v4\nnum_class=1\nobjective=binary sigmoid:1\nmax_feature_idx=2\nfeature_names=a b c\nTree=0\nnum_leaves=1\nleaf_value=0.5\n";
        match NativeLightGbmEngine::from_text(too_few_names) {
            Err(LightGbmError::FeatureCountMismatch { expected, actual }) => {
                assert_eq!(expected, FEATURE_COUNT);
                assert_eq!(actual, 3);
            }
            other => panic!("預期 FeatureCountMismatch，實際 {other:?}"),
        }

        let mut renamed: Vec<&str> = FEATURE_NAMES.to_vec();
        renamed[4] = "weapon_scythe";
        let text = format!(
            "tree\nversion=v4\nnum_class=1\nobjective=binary sigmoid:1\nmax_feature_idx={}\nfeature_names={}\nTree=0\nnum_leaves=1\nleaf_value=0.5\n",
            FEATURE_COUNT - 1,
            renamed.join(" ")
        );
        assert!(matches!(
            NativeLightGbmEngine::from_text(&text),
            Err(LightGbmError::FeatureNameMismatch { index: 4, .. })
        ));

        let model = engine(&three_class_model(
            ["-2.0", "2.0", "-4.0"],
            ["2.0", "-2.0", "-4.0"],
        ));
        assert!(matches!(
            model.predict_action(&[0.0, 1.0, 2.0]),
            Err(LightGbmError::FeatureCountMismatch {
                expected: FEATURE_COUNT,
                actual: 3
            })
        ));
    }

    #[test]
    fn unlisted_labels_and_excess_classes_are_rejected() {
        assert!(matches!(
            ActionLabelMap::from_names(&["attack", "dance"]),
            Err(LightGbmError::UnlistedAction { class: 1, .. })
        ));

        let model = three_class_model(["-2.0", "2.0", "-4.0"], ["2.0", "-2.0", "-4.0"]);
        let labels = ActionLabelMap::from_actions(&[ActionId::Attack, ActionId::Flee]);
        assert!(matches!(
            NativeLightGbmEngine::from_text_with_labels(&model, labels),
            Err(LightGbmError::TooManyClasses {
                classes: 3,
                labels: 2
            })
        ));
    }

    #[test]
    fn low_confidence_returns_degradation_signal() {
        let model = engine(&three_class_model(
            ["-0.01", "0.01", "-3.0"],
            ["0.01", "0.02", "-3.0"],
        ));
        let features = features_with_first(0.9);
        let params = LlmLightGbmParams::default();
        let outcome = model
            .predict_action_with_params(&features, &params)
            .expect("門檻檢核應成功");
        assert!(!outcome.is_accepted());
        assert!(matches!(outcome, LightGbmOutcome::BelowThreshold { .. }));
        assert!(outcome.confidence() < params.lightgbm_confidence_threshold);
        assert!(outcome.accepted().is_none());

        let permissive = LlmLightGbmParams {
            lightgbm_confidence_threshold: 0.0,
            ..LlmLightGbmParams::default()
        };
        let accepted = model
            .predict_action_with_params(&features, &permissive)
            .expect("門檻檢核應成功");
        assert!(accepted.is_accepted());
        assert!(accepted.accepted().is_some());
    }

    #[test]
    fn invalid_threshold_is_reported() {
        let options = [
            LlmLightGbmParams {
                lightgbm_confidence_threshold: f32::NAN,
                ..LlmLightGbmParams::default()
            },
            LlmLightGbmParams {
                lightgbm_confidence_threshold: 1.5,
                ..LlmLightGbmParams::default()
            },
        ];
        for params in options {
            assert!(matches!(
                gate_lightgbm_outcome(ActionId::Idle, 0.9, &params),
                Err(LightGbmError::InvalidThreshold { .. })
            ));
        }
        assert!(matches!(
            gate_lightgbm_outcome(ActionId::Idle, f32::NAN, &LlmLightGbmParams::default()),
            Err(LightGbmError::NonFiniteConfidence)
        ));
    }

    #[test]
    fn single_leaf_model_is_supported() {
        let text = format!(
            "tree\nversion=v4\nnum_class=1\nnum_tree_per_iteration=1\nobjective=binary sigmoid:1\nmax_feature_idx={}\nfeature_names={}\nTree=0\nnum_leaves=1\nleaf_value=3.0\n",
            FEATURE_COUNT - 1,
            FEATURE_NAMES.join(" ")
        );
        let model = engine(&text);
        let (action, confidence) = model
            .predict_action(&features_with_first(0.5))
            .expect("單葉模型推論應成功");
        assert_eq!(action, ActionId::Approach);
        assert!(confidence > 0.9);
    }

    #[test]
    fn reload_failure_keeps_previous_model() {
        let dir = tempfile::tempdir().expect("建立暫存目錄失敗");
        let good = model_file(
            &dir,
            "good.txt",
            &three_class_model(["-2.0", "2.0", "-4.0"], ["2.0", "-2.0", "-4.0"]),
        );
        let broken = model_file(
            &dir,
            "broken.txt",
            "tree\nversion=v4\nTree=0\nnum_leaves=2\n",
        );
        let runtime = LightGbmRuntime::load(&good).expect("載入模型失敗");
        let features = features_with_first(0.9);

        let before = runtime.reload_status();
        assert_eq!(before.generation(), 1);
        assert_eq!(before.successful_reloads(), 0);

        let ticket = runtime
            .reload_in_background(&broken)
            .expect("重載請求應被接受");
        assert!(ticket.wait().is_err(), "損壞模型必須回傳 Err");

        let after = runtime.reload_status();
        assert_eq!(after.generation(), before.generation());
        assert_eq!(after.successful_reloads(), 0);
        assert!(after.last_error().is_some());
        assert_eq!(after.inflight(), 0);

        let (action, _) = runtime.predict_action(&features).expect("舊模型仍應可推論");
        assert_eq!(action, ActionId::Attack);
    }

    #[test]
    fn reload_if_changed_detects_new_model() {
        let dir = tempfile::tempdir().expect("建立暫存目錄失敗");
        let path = model_file(
            &dir,
            "live.txt",
            &three_class_model(["-2.0", "2.0", "-4.0"], ["2.0", "-2.0", "-4.0"]),
        );
        let runtime = LightGbmRuntime::load(&path).expect("載入模型失敗");
        let features = features_with_first(0.9);
        assert_eq!(
            runtime.predict_action(&features).expect("推論失敗").0,
            ActionId::Attack
        );

        assert!(
            runtime
                .reload_if_changed(&path)
                .expect("簽章讀取失敗")
                .is_none(),
            "未變更的檔案不得觸發重載"
        );

        fs::write(
            &path,
            three_class_model(["2.5", "-2.5", "-4.5"], ["-2.5", "2.5", "-4.5"]),
        )
        .expect("覆寫模型失敗");
        let ticket = runtime
            .reload_if_changed(&path)
            .expect("簽章讀取失敗")
            .expect("檔案變更後應觸發重載");
        let info = ticket.wait().expect("熱重載應成功");
        assert_eq!(info.generation(), 2);
        assert_eq!(
            runtime.predict_action(&features).expect("推論失敗").0,
            ActionId::Approach
        );
    }

    #[test]
    fn concurrent_predictions_survive_hot_reload() {
        let dir = tempfile::tempdir().expect("建立暫存目錄失敗");
        let model_a = model_file(
            &dir,
            "model_a.txt",
            &three_class_model(["-2.0", "2.0", "-4.0"], ["2.0", "-2.0", "-4.0"]),
        );
        let model_b_path = model_file(
            &dir,
            "model_b.txt",
            &three_class_model(["2.5", "-2.5", "-4.5"], ["-2.5", "2.5", "-4.5"]),
        );
        let runtime = Arc::new(LightGbmRuntime::load(&model_a).expect("載入模型失敗"));
        let model_a_path = model_a.clone();

        let mut handles = Vec::new();
        for worker in 0..4 {
            let runtime = Arc::clone(&runtime);
            let model_a_path = model_a_path.clone();
            let model_b_path = model_b_path.clone();
            handles.push(thread::spawn(move || {
                let features = features_with_first(0.9);
                for step in 0..200 {
                    let (action, confidence) =
                        runtime.predict_action(&features).expect("並發推論不得失敗");
                    assert!(confidence.is_finite());
                    assert!((0.0..=1.0).contains(&confidence));
                    assert!(matches!(
                        action,
                        ActionId::Attack | ActionId::Approach | ActionId::Flee
                    ));
                    if worker == 0 && step % 20 == 0 {
                        let next = if step % 40 == 0 {
                            model_b_path.clone()
                        } else {
                            model_a_path.clone()
                        };
                        let ticket = runtime
                            .reload_in_background(next)
                            .expect("重載請求應被接受");
                        assert!(ticket.wait().is_ok(), "熱重載應成功");
                    }
                }
            }));
        }
        for handle in handles {
            handle.join().expect("並發推論執行緒不得 panic");
        }

        let status = runtime.reload_status();
        assert_eq!(status.generation(), 11);
        assert_eq!(status.successful_reloads(), 10);
        assert_eq!(status.inflight(), 0);
        assert_eq!(
            runtime
                .predict_action(&features_with_first(0.9))
                .expect("推論失敗")
                .0,
            ActionId::Attack,
            "最後一次重載套用 model_a"
        );
    }

    #[test]
    fn reload_queue_is_bounded() {
        let dir = tempfile::tempdir().expect("建立暫存目錄失敗");
        let path = model_file(
            &dir,
            "queue.txt",
            &three_class_model(["-2.0", "2.0", "-4.0"], ["2.0", "-2.0", "-4.0"]),
        );
        let loader: Arc<dyn LightGbmModelLoader> = Arc::new(NativeLightGbmLoader::default());
        let engine: Arc<dyn LightGbmEngine> = Arc::new(engine(&three_class_model(
            ["-2.0", "2.0", "-4.0"],
            ["2.0", "-2.0", "-4.0"],
        )));
        let runtime = LightGbmRuntime::with_loader(engine, loader, 1).expect("建立 runtime 失敗");
        assert_eq!(runtime.queue_capacity(), 1);

        let first = runtime
            .reload_in_background(&path)
            .expect("第一個請求應被接受");
        // 第二個請求可能已排入或被工作執行緒取走；兩者皆屬正常行為，
        // 但不得造成阻塞或 panic，且最終所有票據皆需回報結果。
        let second = runtime.reload_in_background(&path);
        if let Ok(ticket) = second {
            assert!(ticket.wait_timeout(Duration::from_secs(5)).is_ok());
        } else {
            assert!(matches!(
                second,
                Err(LightGbmError::ReloadQueueFull { capacity: 1 })
            ));
        }
        let info = first
            .wait_timeout(Duration::from_secs(5))
            .expect("重載應成功");
        assert_eq!(info.generation(), 2);
        assert_eq!(runtime.reload_status().inflight(), 0);
        assert!(runtime.reload_status().successful_reloads() >= 1);
    }

    #[test]
    fn generation_counter_is_monotonic() {
        let dir = tempfile::tempdir().expect("建立暫存目錄失敗");
        let path = model_file(
            &dir,
            "mono.txt",
            &three_class_model(["-2.0", "2.0", "-4.0"], ["2.0", "-2.0", "-4.0"]),
        );
        let runtime = LightGbmRuntime::load(&path).expect("載入模型失敗");
        for expected in 2..=4 {
            let info = runtime.reload_blocking(&path).expect("同步重載失敗");
            assert_eq!(info.generation(), expected);
            assert_eq!(runtime.reload_status().generation(), expected);
            assert_eq!(runtime.reload_status().successful_reloads(), expected - 1);
        }
    }

    #[test]
    fn engine_runtime_shares_trait_boundary() {
        let dir = tempfile::tempdir().expect("建立暫存目錄失敗");
        let path = model_file(
            &dir,
            "trait.txt",
            &three_class_model(["-2.0", "2.0", "-4.0"], ["2.0", "-2.0", "-4.0"]),
        );
        let runtime: Arc<dyn LightGbmEngine> =
            Arc::new(LightGbmRuntime::load(&path).expect("載入模型失敗"));
        assert_eq!(runtime.feature_count(), FEATURE_COUNT);
        assert_eq!(runtime.class_count(), 3);
        let (action, _) = runtime
            .predict_action(&features_with_first(0.9))
            .expect("trait 介面推論失敗");
        assert_eq!(action, ActionId::Attack);
    }

    #[test]
    fn runtime_reports_generation_after_initial_load() {
        let dir = tempfile::tempdir().expect("建立暫存目錄失敗");
        let path = model_file(
            &dir,
            "initial.txt",
            &three_class_model(["-2.0", "2.0", "-4.0"], ["2.0", "-2.0", "-4.0"]),
        );
        let runtime = LightGbmRuntime::load(&path).expect("載入模型失敗");
        assert_eq!(
            runtime.reload_status().generation(),
            INITIAL_GENERATION,
            "初次載入世代必須固定"
        );
        assert_eq!(runtime.reload_status().last_error(), None);
        assert_eq!(runtime.reload_status().last_path(), Some(path.as_path()));
        assert_eq!(runtime.class_count(), 3);
    }
}
