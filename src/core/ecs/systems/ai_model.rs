//! LLM／LightGBM 雙模型開關與本機模型就緒狀態模型。
//!
//! 本模組只提供**純資料型別**與**純函式狀態轉移**，不執行任何 I/O、不持有
//! Bevy ECS `World`、也不依賴 Tokio：
//! - [`ModelKind`]：雙模型種類（`Llm` / `LightGbm`）。
//! - [`DualModelToggles`]：兩個模型各自獨立的啟用開關，預設全部關閉。
//! - [`LocalModelState`]：本機模型檔案的就緒狀態機。
//! - [`RuntimeModelStatus`]：開關與兩個模型狀態的唯讀查詢快照。
//!
//! 狀態轉移集中於 [`transition_local_state`]，非法轉移一律回傳
//! [`ModelStateError`]，呼叫端不得以 `panic!` 處理。
//!
//! `[待確認規格]`：`sha256` 的編碼長度與正規化格式尚未定案，本模組僅要求
//! 非空白字串，不臆測固定長度。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// 雙模型種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ModelKind {
    /// 大型語言模型（LLM）
    #[serde(rename = "llm")]
    Llm,
    /// LightGBM 結構化決策模型
    #[serde(rename = "lightgbm")]
    LightGbm,
}

impl ModelKind {
    /// 全部模型種類，供迭代與持久化載入使用。
    pub const ALL: [Self; 2] = [Self::Llm, Self::LightGbm];

    /// 穩定的持久化／日誌識別字串。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Llm => "llm",
            Self::LightGbm => "lightgbm",
        }
    }

    /// 顯示名稱。
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Llm => "LLM",
            Self::LightGbm => "LightGBM",
        }
    }

    /// 由持久化字串解析模型種類；未知字串回傳 [`None`]。
    pub fn parse(value: &str) -> Option<Self> {
        let value = value.trim();
        if value.eq_ignore_ascii_case("llm") {
            Some(Self::Llm)
        } else if value.eq_ignore_ascii_case("lightgbm")
            || value.eq_ignore_ascii_case("light_gbm")
            || value.eq_ignore_ascii_case("light-gbm")
        {
            Some(Self::LightGbm)
        } else {
            None
        }
    }
}

/// 雙模型獨立開關。
///
/// 預設兩個模型皆關閉，避免在模型尚未就緒時誤觸推論。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DualModelToggles {
    /// 是否啟用 LLM
    pub llm_enabled: bool,
    /// 是否啟用 LightGBM
    pub lightgbm_enabled: bool,
}

impl Default for DualModelToggles {
    fn default() -> Self {
        Self {
            llm_enabled: false,
            lightgbm_enabled: false,
        }
    }
}

impl DualModelToggles {
    /// 建立指定開關狀態。
    pub const fn new(llm_enabled: bool, lightgbm_enabled: bool) -> Self {
        Self {
            llm_enabled,
            lightgbm_enabled,
        }
    }

    /// 查詢指定模型是否啟用。
    pub const fn enabled(self, kind: ModelKind) -> bool {
        match kind {
            ModelKind::Llm => self.llm_enabled,
            ModelKind::LightGbm => self.lightgbm_enabled,
        }
    }

    /// 設定指定模型開關，回傳先前的值。
    pub fn set(&mut self, kind: ModelKind, enabled: bool) -> bool {
        let slot = match kind {
            ModelKind::Llm => &mut self.llm_enabled,
            ModelKind::LightGbm => &mut self.lightgbm_enabled,
        };
        std::mem::replace(slot, enabled)
    }

    /// 切換指定模型開關，回傳切換後的值。
    pub fn toggle(&mut self, kind: ModelKind) -> bool {
        let slot = match kind {
            ModelKind::Llm => &mut self.llm_enabled,
            ModelKind::LightGbm => &mut self.lightgbm_enabled,
        };
        *slot = !*slot;
        *slot
    }

    /// 是否至少啟用一個模型。
    pub const fn any_enabled(self) -> bool {
        self.llm_enabled || self.lightgbm_enabled
    }

    /// 是否兩個模型皆啟用。
    pub const fn all_enabled(self) -> bool {
        self.llm_enabled && self.lightgbm_enabled
    }

    /// 迭代目前已啟用的模型種類。
    pub fn enabled_kinds(self) -> impl Iterator<Item = ModelKind> {
        ModelKind::ALL
            .into_iter()
            .filter(move |kind| self.enabled(*kind))
    }
}

/// 本機模型檔案的就緒狀態。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalModelState {
    /// 尚未下載
    NotDownloaded,
    /// 下載中，`progress_pct` 必須介於 `0..=100`
    Downloading {
        /// 下載進度百分比
        progress_pct: u8,
    },
    /// 已就緒且通過校驗
    Ready {
        /// 模型版本
        version: String,
        /// 模型檔案 SHA-256（格式 `[待確認規格]`）
        sha256: String,
        /// 本機檔案路徑
        local_path: PathBuf,
    },
    /// 檔案損壞或校驗失敗
    Corrupted {
        /// 損壞原因
        reason: String,
    },
}

impl Default for LocalModelState {
    fn default() -> Self {
        Self::NotDownloaded
    }
}

impl LocalModelState {
    /// 建立下載中狀態；進度高於 100 時回傳錯誤。
    pub fn downloading(progress_pct: u8) -> Result<Self, ModelStateError> {
        if progress_pct > 100 {
            return Err(ModelStateError::ProgressOutOfRange(progress_pct));
        }
        Ok(Self::Downloading { progress_pct })
    }

    /// 建立就緒狀態；任一必要欄位為空白時回傳錯誤。
    pub fn ready(
        version: impl Into<String>,
        sha256: impl Into<String>,
        local_path: impl Into<PathBuf>,
    ) -> Result<Self, ModelStateError> {
        let state = Self::Ready {
            version: version.into(),
            sha256: sha256.into(),
            local_path: local_path.into(),
        };
        validate_state_payload(&state)?;
        Ok(state)
    }

    /// 建立損壞狀態；原因為空白時回傳錯誤。
    pub fn corrupted(reason: impl Into<String>) -> Result<Self, ModelStateError> {
        let state = Self::Corrupted {
            reason: reason.into(),
        };
        validate_state_payload(&state)?;
        Ok(state)
    }

    /// 穩定的持久化／日誌狀態碼。
    pub fn status_code(&self) -> &'static str {
        match self {
            Self::NotDownloaded => "not_downloaded",
            Self::Downloading { .. } => "downloading",
            Self::Ready { .. } => "ready",
            Self::Corrupted { .. } => "corrupted",
        }
    }

    /// 是否尚未下載。
    pub const fn is_not_downloaded(&self) -> bool {
        matches!(self, Self::NotDownloaded)
    }

    /// 是否下載中。
    pub const fn is_downloading(&self) -> bool {
        matches!(self, Self::Downloading { .. })
    }

    /// 是否已就緒。
    pub const fn is_ready(&self) -> bool {
        matches!(self, Self::Ready { .. })
    }

    /// 是否已損壞。
    pub const fn is_corrupted(&self) -> bool {
        matches!(self, Self::Corrupted { .. })
    }

    /// 目前下載進度；非下載中狀態回傳 [`None`]。
    pub const fn progress_pct(&self) -> Option<u8> {
        match self {
            Self::Downloading { progress_pct } => Some(*progress_pct),
            _ => None,
        }
    }

    /// 就緒狀態的 `(version, sha256, local_path)`。
    pub fn ready_details(&self) -> Option<(&str, &str, &Path)> {
        match self {
            Self::Ready {
                version,
                sha256,
                local_path,
            } => Some((version.as_str(), sha256.as_str(), local_path.as_path())),
            _ => None,
        }
    }

    /// 損壞原因；非損壞狀態回傳 [`None`]。
    pub fn corruption_reason(&self) -> Option<&str> {
        match self {
            Self::Corrupted { reason } => Some(reason.as_str()),
            _ => None,
        }
    }
}

/// 模型狀態轉移錯誤。
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ModelStateError {
    /// 目前狀態不允許轉移至目標狀態
    #[error("非法的模型狀態轉移：{from} -> {to}")]
    IllegalTransition {
        /// 目前狀態碼
        from: &'static str,
        /// 目標狀態碼
        to: &'static str,
    },
    /// 下載進度超出 `0..=100`
    #[error("下載進度 {0} 超出允許範圍 0..=100")]
    ProgressOutOfRange(u8),
    /// 下載進度不得倒退
    #[error("下載進度不得倒退（目前 {current}，嘗試設定 {requested}）")]
    ProgressRegression {
        /// 目前進度
        current: u8,
        /// 嘗試設定的進度
        requested: u8,
    },
    /// 開始下載的初始進度必須為 0
    #[error("開始下載的初始進度必須為 0，實際為 {0}")]
    InvalidInitialProgress(u8),
    /// 就緒狀態缺少必要欄位
    #[error("模型就緒狀態缺少必要欄位：{0}")]
    MissingReadyField(&'static str),
    /// 損壞狀態缺少原因說明
    #[error("模型損壞狀態缺少原因說明")]
    MissingCorruptionReason,
}

/// 建立非法轉移錯誤。
fn illegal_transition(current: &LocalModelState, next: &LocalModelState) -> ModelStateError {
    ModelStateError::IllegalTransition {
        from: current.status_code(),
        to: next.status_code(),
    }
}

/// 檢查狀態酬載是否滿足自身不變量。
fn validate_state_payload(state: &LocalModelState) -> Result<(), ModelStateError> {
    match state {
        LocalModelState::Downloading { progress_pct } => {
            if *progress_pct > 100 {
                return Err(ModelStateError::ProgressOutOfRange(*progress_pct));
            }
        }
        LocalModelState::Ready {
            version,
            sha256,
            local_path,
        } => {
            if version.trim().is_empty() {
                return Err(ModelStateError::MissingReadyField("version"));
            }
            if sha256.trim().is_empty() {
                return Err(ModelStateError::MissingReadyField("sha256"));
            }
            if local_path.as_os_str().is_empty() {
                return Err(ModelStateError::MissingReadyField("local_path"));
            }
        }
        LocalModelState::Corrupted { reason } => {
            if reason.trim().is_empty() {
                return Err(ModelStateError::MissingCorruptionReason);
            }
        }
        LocalModelState::NotDownloaded => {}
    }
    Ok(())
}

/// 檢查由 `current` 轉移至 `next` 是否合法。
fn check_transition(
    current: &LocalModelState,
    next: &LocalModelState,
) -> Result<(), ModelStateError> {
    use LocalModelState::{Corrupted, Downloading, NotDownloaded, Ready};

    match (current, next) {
        // 未下載：僅能維持未下載或從 0% 開始下載。
        (NotDownloaded, NotDownloaded) => Ok(()),
        (NotDownloaded, Downloading { progress_pct: 0 }) => Ok(()),
        (NotDownloaded, Downloading { progress_pct }) => {
            Err(ModelStateError::InvalidInitialProgress(*progress_pct))
        }

        // 下載中：進度只能前進，或完成、損壞、取消。
        (
            Downloading {
                progress_pct: current_pct,
            },
            Downloading {
                progress_pct: requested_pct,
            },
        ) => {
            if requested_pct < current_pct {
                Err(ModelStateError::ProgressRegression {
                    current: *current_pct,
                    requested: *requested_pct,
                })
            } else {
                Ok(())
            }
        }
        (Downloading { .. }, Ready { .. }) => Ok(()),
        (Downloading { .. }, Corrupted { .. }) => Ok(()),
        (Downloading { .. }, NotDownloaded) => Ok(()),

        // 已就緒：可重新下載（更新）、標記損壞或解除安裝。
        (Ready { .. }, Downloading { progress_pct: 0 }) => Ok(()),
        (Ready { .. }, Downloading { progress_pct }) => {
            Err(ModelStateError::InvalidInitialProgress(*progress_pct))
        }
        (Ready { .. }, Corrupted { .. }) => Ok(()),
        (Ready { .. }, NotDownloaded) => Ok(()),
        (Ready { .. }, Ready { .. }) if current == next => Ok(()),

        // 已損壞：可重新下載或清除為未下載。
        (Corrupted { .. }, Downloading { progress_pct: 0 }) => Ok(()),
        (Corrupted { .. }, Downloading { progress_pct }) => {
            Err(ModelStateError::InvalidInitialProgress(*progress_pct))
        }
        (Corrupted { .. }, NotDownloaded) => Ok(()),
        (Corrupted { .. }, Corrupted { .. }) if current == next => Ok(()),

        _ => Err(illegal_transition(current, next)),
    }
}

/// 純函式狀態轉移：合法時回傳 `next`，非法時回傳 [`ModelStateError`]。
///
/// 允許的轉移：
/// - `NotDownloaded -> Downloading { progress_pct: 0 }`
/// - `Downloading -> Downloading`（進度不得倒退）
/// - `Downloading -> Ready` / `Corrupted` / `NotDownloaded`
/// - `Ready -> Downloading { progress_pct: 0 }` / `Corrupted` / `NotDownloaded`
/// - `Corrupted -> Downloading { progress_pct: 0 }` / `NotDownloaded`
/// - 相同狀態且酬載相同時視為冪等操作
pub fn transition_local_state(
    current: &LocalModelState,
    next: LocalModelState,
) -> Result<LocalModelState, ModelStateError> {
    validate_state_payload(&next)?;
    check_transition(current, &next)?;
    Ok(next)
}

/// 由目前狀態開始下載（進度歸零）。
pub fn start_download(current: &LocalModelState) -> Result<LocalModelState, ModelStateError> {
    transition_local_state(current, LocalModelState::Downloading { progress_pct: 0 })
}

/// 更新下載進度；僅允許由 `Downloading` 狀態呼叫。
pub fn update_download_progress(
    current: &LocalModelState,
    progress_pct: u8,
) -> Result<LocalModelState, ModelStateError> {
    if !current.is_downloading() {
        let next = LocalModelState::Downloading { progress_pct };
        return Err(illegal_transition(current, &next));
    }
    transition_local_state(current, LocalModelState::Downloading { progress_pct })
}

/// 將下載完成的模型標記為就緒。
pub fn mark_ready(
    current: &LocalModelState,
    version: impl Into<String>,
    sha256: impl Into<String>,
    local_path: impl Into<PathBuf>,
) -> Result<LocalModelState, ModelStateError> {
    let next = LocalModelState::ready(version, sha256, local_path)?;
    transition_local_state(current, next)
}

/// 將模型標記為損壞。
pub fn mark_corrupted(
    current: &LocalModelState,
    reason: impl Into<String>,
) -> Result<LocalModelState, ModelStateError> {
    let next = LocalModelState::corrupted(reason)?;
    transition_local_state(current, next)
}

/// 清除模型狀態（回到未下載）。
pub fn reset_model_state(current: &LocalModelState) -> Result<LocalModelState, ModelStateError> {
    transition_local_state(current, LocalModelState::NotDownloaded)
}

/// 雙模型開關與本機狀態的唯讀查詢快照。
///
/// 欄位私有，僅能透過建構子與唯讀查詢方法存取；狀態變更必須走
/// [`RuntimeModelStatus::try_transition`] 或純函式 [`transition_local_state`]，
/// 以確保非法轉移不會被寫入。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeModelStatus {
    toggles: DualModelToggles,
    llm_state: LocalModelState,
    lightgbm_state: LocalModelState,
}

impl Default for RuntimeModelStatus {
    fn default() -> Self {
        Self {
            toggles: DualModelToggles::default(),
            llm_state: LocalModelState::NotDownloaded,
            lightgbm_state: LocalModelState::NotDownloaded,
        }
    }
}

impl RuntimeModelStatus {
    /// 以指定開關與兩個模型狀態建立快照。
    pub fn new(
        toggles: DualModelToggles,
        llm_state: LocalModelState,
        lightgbm_state: LocalModelState,
    ) -> Self {
        Self {
            toggles,
            llm_state,
            lightgbm_state,
        }
    }

    /// 目前開關狀態。
    pub const fn toggles(&self) -> DualModelToggles {
        self.toggles
    }

    /// 查詢指定模型的目前狀態。
    pub const fn state(&self, kind: ModelKind) -> &LocalModelState {
        match kind {
            ModelKind::Llm => &self.llm_state,
            ModelKind::LightGbm => &self.lightgbm_state,
        }
    }

    /// 查詢指定模型的開關是否啟用。
    pub const fn is_enabled(&self, kind: ModelKind) -> bool {
        self.toggles.enabled(kind)
    }

    /// 查詢指定模型是否已就緒。
    pub const fn is_ready(&self, kind: ModelKind) -> bool {
        self.state(kind).is_ready()
    }

    /// 查詢指定模型是否可用（開關啟用且狀態就緒）。
    pub const fn is_operational(&self, kind: ModelKind) -> bool {
        self.is_enabled(kind) && self.is_ready(kind)
    }

    /// 依模型種類設定開關。
    pub fn set_toggle(&mut self, kind: ModelKind, enabled: bool) -> bool {
        self.toggles.set(kind, enabled)
    }

    /// 對指定模型套用狀態轉移；失敗時不修改任何狀態。
    pub fn try_transition(
        &mut self,
        kind: ModelKind,
        next: LocalModelState,
    ) -> Result<(), ModelStateError> {
        let next = transition_local_state(self.state(kind), next)?;
        *self.state_mut(kind) = next;
        Ok(())
    }

    /// 純函式版本：回傳套用轉移後的新快照，原快照保持不變。
    pub fn transitioned(
        &self,
        kind: ModelKind,
        next: LocalModelState,
    ) -> Result<Self, ModelStateError> {
        let mut snapshot = self.clone();
        snapshot.try_transition(kind, next)?;
        Ok(snapshot)
    }

    /// 取得唯讀快照副本，供跨執行緒或序列化使用。
    #[must_use]
    pub fn snapshot(&self) -> Self {
        self.clone()
    }

    /// 取得兩個模型狀態的唯讀迭代。
    pub fn states(&self) -> [(ModelKind, &LocalModelState); 2] {
        [
            (ModelKind::Llm, &self.llm_state),
            (ModelKind::LightGbm, &self.lightgbm_state),
        ]
    }

    /// 解構為開關與兩個模型狀態，供持久化層使用。
    pub fn into_parts(self) -> (DualModelToggles, LocalModelState, LocalModelState) {
        (self.toggles, self.llm_state, self.lightgbm_state)
    }

    fn state_mut(&mut self, kind: ModelKind) -> &mut LocalModelState {
        match kind {
            ModelKind::Llm => &mut self.llm_state,
            ModelKind::LightGbm => &mut self.lightgbm_state,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready_state(version: &str) -> LocalModelState {
        LocalModelState::ready(
            version,
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            "/models/test.bin",
        )
        .expect("測試用就緒狀態應合法")
    }

    #[test]
    fn model_kind_round_trips_persisted_names() {
        for kind in ModelKind::ALL {
            assert_eq!(ModelKind::parse(kind.as_str()), Some(kind));
        }
        assert_eq!(ModelKind::parse(" LightGBM "), Some(ModelKind::LightGbm));
        assert_eq!(ModelKind::parse("light_gbm"), Some(ModelKind::LightGbm));
        assert_eq!(ModelKind::parse("unknown"), None);
    }

    #[test]
    fn dual_toggles_default_to_disabled_and_are_independent() {
        let mut toggles = DualModelToggles::default();
        assert!(!toggles.any_enabled());
        assert!(!toggles.enabled(ModelKind::Llm));
        assert!(!toggles.enabled(ModelKind::LightGbm));

        assert!(!toggles.set(ModelKind::Llm, true));
        assert!(toggles.enabled(ModelKind::Llm));
        assert!(!toggles.enabled(ModelKind::LightGbm));
        assert!(!toggles.all_enabled());

        assert!(toggles.toggle(ModelKind::LightGbm));
        assert!(toggles.all_enabled());
        assert_eq!(
            toggles.enabled_kinds().collect::<Vec<_>>(),
            vec![ModelKind::Llm, ModelKind::LightGbm]
        );

        assert!(toggles.set(ModelKind::Llm, false));
        assert!(!toggles.enabled(ModelKind::Llm));
        assert!(toggles.enabled(ModelKind::LightGbm));
    }

    #[test]
    fn legal_download_lifecycle_transitions() {
        let state = start_download(&LocalModelState::NotDownloaded).expect("未下載應可開始下載");
        assert_eq!(state.progress_pct(), Some(0));

        let state = update_download_progress(&state, 42).expect("進度應可前進");
        assert_eq!(state.progress_pct(), Some(42));

        let state = update_download_progress(&state, 100).expect("進度應可到 100");
        let state = mark_ready(&state, "v1.0.0", "deadbeef", "/models/llm.bin")
            .expect("下載完成應可標記就緒");
        assert!(state.is_ready());
        assert_eq!(
            state.ready_details(),
            Some(("v1.0.0", "deadbeef", Path::new("/models/llm.bin")))
        );

        let state = start_download(&state).expect("已就緒模型應可重新下載");
        assert_eq!(state.progress_pct(), Some(0));

        let state = mark_corrupted(&state, "sha256 mismatch").expect("下載中應可標記損壞");
        assert_eq!(state.corruption_reason(), Some("sha256 mismatch"));

        let state = reset_model_state(&state).expect("損壞狀態應可清除");
        assert!(state.is_not_downloaded());
    }

    #[test]
    fn legal_ready_and_downloading_reset_paths() {
        let ready = ready_state("v2");
        let reset = reset_model_state(&ready).expect("已就緒應可解除安裝");
        assert!(reset.is_not_downloaded());

        let corrupted = mark_corrupted(&ready, "disk read error").expect("已就緒應可標記損壞");
        assert!(corrupted.is_corrupted());

        let downloading =
            start_download(&LocalModelState::NotDownloaded).expect("未下載應可開始下載");
        let cancelled = reset_model_state(&downloading).expect("下載中應可取消");
        assert!(cancelled.is_not_downloaded());

        let direct =
            transition_local_state(&downloading, ready_state("v3")).expect("下載中應可直接完成");
        assert!(direct.is_ready());
    }

    #[test]
    fn illegal_transitions_return_errors() {
        let ready = ready_state("v1");

        assert_eq!(
            transition_local_state(&LocalModelState::NotDownloaded, ready.clone()),
            Err(ModelStateError::IllegalTransition {
                from: "not_downloaded",
                to: "ready",
            })
        );
        assert_eq!(
            transition_local_state(
                &LocalModelState::NotDownloaded,
                LocalModelState::Corrupted {
                    reason: "missing".to_string(),
                },
            ),
            Err(ModelStateError::IllegalTransition {
                from: "not_downloaded",
                to: "corrupted",
            })
        );
        assert_eq!(
            transition_local_state(&ready, ready.clone()),
            Ok(ready.clone())
        );
        assert_eq!(
            transition_local_state(&ready, ready_state("v2")),
            Err(ModelStateError::IllegalTransition {
                from: "ready",
                to: "ready",
            })
        );

        let corrupted = mark_corrupted(&ready, "bad").expect("應可標記損壞");
        assert_eq!(
            transition_local_state(&corrupted, ready_state("v3")),
            Err(ModelStateError::IllegalTransition {
                from: "corrupted",
                to: "ready",
            })
        );
    }

    #[test]
    fn progress_invariants_are_enforced() {
        assert_eq!(
            LocalModelState::downloading(101),
            Err(ModelStateError::ProgressOutOfRange(101))
        );
        assert_eq!(
            transition_local_state(
                &LocalModelState::NotDownloaded,
                LocalModelState::Downloading { progress_pct: 10 },
            ),
            Err(ModelStateError::InvalidInitialProgress(10))
        );

        let halfway = LocalModelState::downloading(50).expect("50% 應合法");
        assert_eq!(
            update_download_progress(&halfway, 49),
            Err(ModelStateError::ProgressRegression {
                current: 50,
                requested: 49,
            })
        );
        assert_eq!(
            update_download_progress(&halfway, 101),
            Err(ModelStateError::ProgressOutOfRange(101))
        );
        assert_eq!(
            update_download_progress(&LocalModelState::NotDownloaded, 10),
            Err(ModelStateError::IllegalTransition {
                from: "not_downloaded",
                to: "downloading",
            })
        );
    }

    #[test]
    fn ready_and_corrupted_payloads_require_non_empty_fields() {
        assert_eq!(
            LocalModelState::ready("", "sha", "/models/a.bin"),
            Err(ModelStateError::MissingReadyField("version"))
        );
        assert_eq!(
            LocalModelState::ready("v1", "  ", "/models/a.bin"),
            Err(ModelStateError::MissingReadyField("sha256"))
        );
        assert_eq!(
            LocalModelState::ready("v1", "sha", ""),
            Err(ModelStateError::MissingReadyField("local_path"))
        );
        assert_eq!(
            LocalModelState::corrupted("  "),
            Err(ModelStateError::MissingCorruptionReason)
        );
    }

    #[test]
    fn runtime_status_queries_and_transitions_are_isolated() {
        let mut status = RuntimeModelStatus::default();
        assert!(!status.is_enabled(ModelKind::Llm));
        assert!(!status.is_operational(ModelKind::Llm));

        status.set_toggle(ModelKind::Llm, true);
        assert!(status.is_enabled(ModelKind::Llm));
        assert!(!status.is_operational(ModelKind::Llm));

        status
            .try_transition(
                ModelKind::Llm,
                LocalModelState::Downloading { progress_pct: 0 },
            )
            .expect("未下載應可開始下載");
        assert_eq!(status.state(ModelKind::Llm).progress_pct(), Some(0));
        assert!(status.state(ModelKind::LightGbm).is_not_downloaded());

        status
            .try_transition(
                ModelKind::Llm,
                LocalModelState::Downloading { progress_pct: 100 },
            )
            .expect("進度應可前進");
        status
            .try_transition(ModelKind::Llm, ready_state("v1"))
            .expect("下載完成應可就緒");
        assert!(status.is_operational(ModelKind::Llm));
        assert!(!status.is_operational(ModelKind::LightGbm));

        let before = status.clone();
        assert_eq!(
            status.try_transition(ModelKind::LightGbm, ready_state("v1"),),
            Err(ModelStateError::IllegalTransition {
                from: "not_downloaded",
                to: "ready",
            })
        );
        assert_eq!(status, before, "非法轉移不得修改快照");
    }

    #[test]
    fn transitioned_returns_new_snapshot_without_mutating_original() {
        let status = RuntimeModelStatus::new(
            DualModelToggles::new(true, true),
            LocalModelState::NotDownloaded,
            ready_state("v1"),
        );
        let next = status
            .transitioned(
                ModelKind::Llm,
                LocalModelState::Downloading { progress_pct: 0 },
            )
            .expect("未下載應可開始下載");

        assert!(status.state(ModelKind::Llm).is_not_downloaded());
        assert_eq!(next.state(ModelKind::Llm).progress_pct(), Some(0));
        assert!(next.is_operational(ModelKind::LightGbm));
        assert_eq!(next.snapshot(), next);

        let (toggles, llm, lightgbm) = next.into_parts();
        assert!(toggles.all_enabled());
        assert!(llm.is_downloading());
        assert!(lightgbm.is_ready());
    }
}
