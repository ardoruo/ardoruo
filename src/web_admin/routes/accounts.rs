//! 帳號分頁查詢與狀態／權限管理路由
//!
//! `GET /api/v1/accounts` 支援 `q`／`page`／`page_size` 參數，回傳嚴格遮蔽
//! 密碼雜湊與會話欄位的 DTO；`PATCH /api/v1/accounts/{id}` 支援封號、解封與
//! 調整權限等級。封號成功後若該帳號在線，經 [`AdminBridge`] 送出踢線指令。
//!
//! 所有 SQLite 操作皆包裝於 `tokio::task::spawn_blocking`，Handler 不直接持有
//! 或鎖定 Bevy ECS `World`；寫入類請求由全域稽核中介層自動記錄。

use std::collections::HashSet;

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, Query, State};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::persistence::PersistenceError;
use crate::persistence::account_manager::{
    AccountAccessLevel, AccountData, AccountStatus, CharacterData,
};
use crate::persistence::traits::AccountPage;
use crate::web_admin::ApiResult;
use crate::web_admin::bridge::OnlineCharacterSnapshot;
use crate::web_admin::error::ApiError;
use crate::web_admin::state::AdminAppState;

/// `page_size` 預設值
pub const DEFAULT_ACCOUNT_PAGE_SIZE: u32 = 20;
/// `page_size` 上限（與儲存層鉗制範圍一致）
pub const MAX_ACCOUNT_PAGE_SIZE: u32 = 200;

/// `GET /api/v1/accounts` 查詢參數
#[derive(Debug, Clone, Default, Deserialize)]
pub struct AccountListQuery {
    /// 帳號名稱／電子郵件關鍵字（空字串代表不篩選）
    pub q: Option<String>,
    /// 頁碼（從 1 開始，缺省或 0 視為第 1 頁）
    pub page: Option<u32>,
    /// 每頁筆數（缺省 [`DEFAULT_ACCOUNT_PAGE_SIZE`]，上限 [`MAX_ACCOUNT_PAGE_SIZE`]）
    pub page_size: Option<u32>,
}

/// `PATCH /api/v1/accounts/{id}` 請求主體
#[derive(Debug, Clone, Default, Deserialize)]
pub struct UpdateAccountRequest {
    /// 目標帳號狀態（例如 `Banned` 封號、`Active` 解封）
    #[serde(default)]
    pub status: Option<AccountStatus>,
    /// 目標權限等級
    #[serde(default)]
    pub access_level: Option<AccountAccessLevel>,
}

/// 角色摘要 DTO（不含任何敏感欄位）
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CharacterDto {
    /// 角色名稱
    pub name: String,
    /// 角色網絡序列號
    pub entity_id: u64,
    /// 建立時間（Unix 秒）
    pub created_at: u64,
    /// 最後登入時間（Unix 秒）
    pub last_played: u64,
    /// 累計遊玩秒數
    pub total_play_time: u64,
    /// 是否已軟刪除
    pub deleted: bool,
    /// 目前是否在線（已刪除角色一律視為離線）
    pub online: bool,
}

impl CharacterDto {
    /// 由角色持久化資料建立 DTO；`online_ids` 為 ECS 線上角色鍵集合
    fn from_character(character: CharacterData, online_ids: &HashSet<u64>) -> Self {
        let online = !character.deleted && online_ids.contains(&character.entity_id);
        Self {
            name: character.name,
            entity_id: character.entity_id,
            created_at: character.created_at,
            last_played: character.last_played,
            total_play_time: character.total_play_time,
            deleted: character.deleted,
            online,
        }
    }
}

impl From<CharacterData> for CharacterDto {
    fn from(character: CharacterData) -> Self {
        Self::from_character(character, &HashSet::new())
    }
}

/// 角色排序權重：在線（0）→ 離線（1）→ 已刪除（2）
fn character_status_rank(character: &CharacterDto) -> u8 {
    if character.deleted {
        2
    } else if character.online {
        0
    } else {
        1
    }
}

/// 依「在線 → 離線 → 已刪除」排序角色清單
///
/// 同狀態內以最後登入時間新到舊排序，再以名稱升冪作為穩定決勝鍵，
/// 確保帳號分頁與展開後的角色清單順序一致。
fn sort_characters(characters: &mut [CharacterDto]) {
    characters.sort_by(|left, right| {
        character_status_rank(left)
            .cmp(&character_status_rank(right))
            .then_with(|| right.last_played.cmp(&left.last_played))
            .then_with(|| left.name.cmp(&right.name))
    });
}

/// 帳號 DTO（嚴格遮蔽 `password_hash`／`session_key`／`session_expiry`）
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AccountDto {
    /// 帳號 ID（使用者名稱）
    pub username: String,
    /// 電子郵件
    pub email: String,
    /// 建立時間（Unix 秒）
    pub created_at: u64,
    /// 最後登入時間（Unix 秒）
    pub last_login: u64,
    /// 帳號狀態
    pub status: AccountStatus,
    /// 權限等級
    pub access_level: AccountAccessLevel,
    /// 角色摘要清單
    pub characters: Vec<CharacterDto>,
    /// 最近登入 IP 清單（FIFO，上限由儲存層維護）
    pub ip_addresses: Vec<String>,
    /// 連續登入失敗次數
    pub failed_attempts: u8,
    /// 最後一次登入失敗時間（Unix 秒）
    pub last_failed_attempt: u64,
}

impl AccountDto {
    /// 由帳號資料建立 DTO，並注入線上狀態後排序角色清單
    fn from_account(account: AccountData, online_ids: &HashSet<u64>) -> Self {
        let AccountData {
            username,
            email,
            created_at,
            last_login,
            status,
            access_level,
            characters,
            ip_addresses,
            failed_attempts,
            last_failed_attempt,
            // 明確丟棄：password_hash、session_key、session_expiry
            ..
        } = account;

        let mut characters: Vec<CharacterDto> = characters
            .into_iter()
            .map(|character| CharacterDto::from_character(character, online_ids))
            .collect();
        sort_characters(&mut characters);

        Self {
            username,
            email,
            created_at,
            last_login,
            status,
            access_level,
            characters,
            ip_addresses,
            failed_attempts,
            last_failed_attempt,
        }
    }
}

impl From<AccountData> for AccountDto {
    fn from(account: AccountData) -> Self {
        Self::from_account(account, &HashSet::new())
    }
}

/// 帳號分頁查詢回應
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AccountListResponse {
    /// 符合條件的帳號總數
    pub total: u64,
    /// 實際套用的頁碼
    pub page: u32,
    /// 實際套用的每頁筆數
    pub page_size: u32,
    /// 當頁帳號 DTO
    pub accounts: Vec<AccountDto>,
}

/// 帳號更新回應
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AccountUpdateResponse {
    /// 更新後的帳號 DTO
    pub account: AccountDto,
    /// 封號時實際踢除的在線會話數
    pub kicked_sessions: usize,
    /// 踢線未完成時的原因（成功或未觸發時為 `None`）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kick_warning: Option<String>,
}

/// `GET /api/v1/accounts`
///
/// 以 `spawn_blocking` 執行 SQLite 分頁查詢；`q` 同時比對帳號名稱與電子郵件。
pub async fn list_accounts(
    State(state): State<AdminAppState>,
    Query(query): Query<AccountListQuery>,
) -> ApiResult<AccountListResponse> {
    let store = state
        .account_store()
        .cloned()
        .ok_or_else(|| ApiError::service_unavailable("帳號儲存尚未初始化"))?;

    let search = query.q.unwrap_or_default();
    let page = query.page.unwrap_or(1).max(1);
    let page_size = query
        .page_size
        .unwrap_or(DEFAULT_ACCOUNT_PAGE_SIZE)
        .clamp(1, MAX_ACCOUNT_PAGE_SIZE);

    let page_data = tokio::task::spawn_blocking(move || {
        store.list_accounts_paginated(&search, page, page_size)
    })
    .await
    .map_err(|error| {
        ApiError::internal("等待帳號分頁查詢任務失敗").with_details(error.to_string())
    })?
    .map_err(map_account_store_error)?;

    let online_ids = fetch_online_character_ids(&state).await;

    Ok(Json(account_list_response(
        page_data,
        page,
        page_size,
        &online_ids,
    )))
}

/// `PATCH /api/v1/accounts/{id}`
///
/// 流程：驗證請求 → `spawn_blocking` 更新 SQLite → 封號時經 [`AdminBridge`]
/// 踢除在線會話 → `spawn_blocking` 讀回更新後帳號。稽核紀錄由全域中介層寫入。
pub async fn update_account(
    State(state): State<AdminAppState>,
    Path(account_id): Path<String>,
    payload: Result<Json<UpdateAccountRequest>, JsonRejection>,
) -> ApiResult<AccountUpdateResponse> {
    let Json(request) = payload.map_err(|rejection| {
        ApiError::bad_request("帳號更新請求主體格式錯誤").with_details(rejection.body_text())
    })?;

    if request.status.is_none() && request.access_level.is_none() {
        return Err(ApiError::bad_request(
            "至少需提供 status 或 access_level 其中一項",
        ));
    }

    let store = state
        .account_store()
        .cloned()
        .ok_or_else(|| ApiError::service_unavailable("帳號儲存尚未初始化"))?;

    let target_id = account_id.clone();
    let status = request.status;
    let access_level = request.access_level;
    let update_store = std::sync::Arc::clone(&store);
    tokio::task::spawn_blocking(move || {
        update_store.update_account_admin_fields(&target_id, status, access_level)
    })
    .await
    .map_err(|error| ApiError::internal("等待帳號更新任務失敗").with_details(error.to_string()))?
    .map_err(map_account_store_error)?;

    let mut kicked_sessions = 0;
    let mut kick_warning = None;
    if status == Some(AccountStatus::Banned) {
        if state.bridge().is_closed() {
            kick_warning = Some("ECS 橋接通道已關閉，未能送出踢線指令".to_string());
        } else {
            match state
                .bridge()
                .kick_account(account_id.clone(), "帳號已被管理員封禁")
                .await
            {
                Ok(outcome) => kicked_sessions = outcome.kicked_sessions,
                Err(error) => {
                    warn!(account = %account_id, %error, "封號後踢線指令發送失敗");
                    kick_warning = Some(format!("踢線指令發送失敗: {error}"));
                }
            }
        }
    }

    let fetch_store = std::sync::Arc::clone(&store);
    let fetch_id = account_id.clone();
    let updated = tokio::task::spawn_blocking(move || fetch_store.get_account(&fetch_id))
        .await
        .map_err(|error| {
            ApiError::internal("等待帳號讀取任務失敗").with_details(error.to_string())
        })?
        .map_err(map_account_store_error)?;

    // 封號踢線後重新取得線上角色，確保回應中的角色排序反映最新狀態。
    let online_ids = fetch_online_character_ids(&state).await;

    info!(
        account = %account_id,
        kicked_sessions,
        "管理後台已更新帳號管理欄位"
    );

    Ok(Json(AccountUpdateResponse {
        account: AccountDto::from_account(updated, &online_ids),
        kicked_sessions,
        kick_warning,
    }))
}

/// 將持久化錯誤映射為統一 API 錯誤
fn map_account_store_error(error: PersistenceError) -> ApiError {
    if error.is_not_found() {
        ApiError::not_found("帳號不存在").with_details(error.to_string())
    } else if error.is_validation() {
        ApiError::bad_request("帳號資料驗證失敗").with_details(error.to_string())
    } else {
        ApiError::internal("帳號資料存取失敗").with_details(error.to_string())
    }
}

/// 將儲存層分頁結果轉為 API 回應（套用實際頁碼、頁面大小與線上狀態排序）
fn account_list_response(
    page_data: AccountPage,
    page: u32,
    page_size: u32,
    online_ids: &HashSet<u64>,
) -> AccountListResponse {
    AccountListResponse {
        total: page_data.total,
        page,
        page_size,
        accounts: page_data
            .accounts
            .into_iter()
            .map(|account| AccountDto::from_account(account, online_ids))
            .collect(),
    }
}

/// 將 ECS 線上角色快照轉為可比對持久化實體 ID 的鍵集合
///
/// 新資料以 `character_id` 為鍵；舊存檔可能僅有網路序列號，因此同時納入
/// 非零的 `owner_serial`，避免誤判離線。
fn online_character_keys(snapshots: &[OnlineCharacterSnapshot]) -> HashSet<u64> {
    let mut keys = HashSet::with_capacity(snapshots.len() * 2);
    for snapshot in snapshots {
        keys.insert(snapshot.character_id);
        if snapshot.owner_serial != 0 {
            keys.insert(u64::from(snapshot.owner_serial));
        }
    }
    keys
}

/// 取得目前線上角色鍵集合
///
/// 橋接已關閉視為無線上角色；查詢失敗僅記錄警告並回退為全部離線，
/// 不讓排序輔助資訊阻斷帳號列表查詢。
async fn fetch_online_character_ids(state: &AdminAppState) -> HashSet<u64> {
    let bridge = state.bridge();
    if bridge.is_closed() {
        return HashSet::new();
    }

    match bridge.list_online_characters().await {
        Ok(snapshots) => online_character_keys(&snapshots),
        Err(error) => {
            warn!(%error, "取得線上角色清單失敗，帳號清單暫以全部離線顯示");
            HashSet::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use axum::Router;
    use axum::body::{Body, to_bytes};
    use axum::http::{Request, StatusCode};
    use axum::routing::{get, patch};
    use tower::ServiceExt;

    use crate::persistence::SqliteAccountStore;
    use crate::persistence::traits::AccountStore;
    use crate::web_admin::bridge::{AdminBridge, AdminCommand, KickAccountOutcome};

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn test_app(
        store: SqliteAccountStore,
        bridge: AdminBridge,
    ) -> Result<Router, Box<dyn std::error::Error>> {
        use std::sync::Arc;
        let state = AdminAppState::new("test-token", bridge).with_account_store(Arc::new(store));
        Ok(Router::new()
            .route("/accounts", get(list_accounts))
            .route("/accounts/{id}", patch(update_account))
            .with_state(state))
    }

    #[tokio::test]
    async fn list_accounts_returns_paginated_redacted_dto() -> TestResult {
        let dir = tempfile::tempdir()?;
        let store = SqliteAccountStore::open(dir.path().join("accounts.sqlite"))?;
        store.create_account("alpha", "secret123", "alpha@example.com")?;
        store.create_account("beta", "secret123", "beta@example.com")?;
        store.create_character("beta", "BetaHero", 42)?;

        let (bridge, receiver) = AdminBridge::new(8);
        drop(receiver);
        let app = test_app(store, bridge)?;

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/accounts?q=beta&page=1&page_size=10")
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(response.status(), StatusCode::OK);

        let body = to_bytes(response.into_body(), 64 * 1024).await?;
        let json: serde_json::Value = serde_json::from_slice(&body)?;
        assert_eq!(json["total"], 1);
        assert_eq!(json["page"], 1);
        assert_eq!(json["page_size"], 10);
        assert_eq!(json["accounts"][0]["username"], "beta");
        assert_eq!(json["accounts"][0]["characters"][0]["name"], "BetaHero");
        assert!(json["accounts"][0].get("password_hash").is_none());
        assert!(json["accounts"][0].get("session_key").is_none());
        assert!(json["accounts"][0].get("session_expiry").is_none());
        Ok(())
    }

    #[tokio::test]
    async fn update_account_ban_persists_and_kicks_online_sessions() -> TestResult {
        let dir = tempfile::tempdir()?;
        let store = SqliteAccountStore::open(dir.path().join("accounts.sqlite"))?;
        store.create_account("cheater", "secret123", "cheater@example.com")?;

        let (bridge, mut receiver) = AdminBridge::new(8);
        let app = test_app(store.clone(), bridge)?;
        let payload = serde_json::to_vec(&serde_json::json!({ "status": "Banned" }))?;

        let request = Request::builder()
            .method("PATCH")
            .uri("/accounts/cheater")
            .header("content-type", "application/json")
            .body(Body::from(payload))?;

        let (response, kick_result) = tokio::join!(app.oneshot(request), async {
            let command = receiver.recv().await.ok_or("管理命令通道已關閉")?;
            let AdminCommand::KickAccount {
                account,
                reason,
                respond,
            } = command
            else {
                return Err("預期收到 KickAccount 指令".into());
            };
            assert_eq!(account, "cheater");
            assert!(!reason.is_empty());
            respond
                .send(Ok(KickAccountOutcome {
                    account: account.clone(),
                    kicked_sessions: 1,
                }))
                .map_err(|_| "回應接收端已關閉")?;

            // 封號後 Handler 會再次查詢線上角色以刷新排序。
            let command = receiver.recv().await.ok_or("管理命令通道已關閉")?;
            let AdminCommand::ListOnlineCharacters { respond } = command else {
                return Err("預期收到 ListOnlineCharacters 指令".into());
            };
            respond
                .send(Ok(Vec::new()))
                .map_err(|_| "線上角色回應接收端已關閉")?;
            Ok::<(), Box<dyn std::error::Error>>(())
        });

        let response = response?;
        kick_result?;
        assert_eq!(response.status(), StatusCode::OK);

        let body = to_bytes(response.into_body(), 64 * 1024).await?;
        let json: serde_json::Value = serde_json::from_slice(&body)?;
        assert_eq!(json["account"]["status"], "Banned");
        assert_eq!(json["kicked_sessions"], 1);
        assert_eq!(store.get_account("cheater")?.status, AccountStatus::Banned);
        Ok(())
    }

    #[tokio::test]
    async fn update_account_unban_and_change_access_level() -> TestResult {
        let dir = tempfile::tempdir()?;
        let store = SqliteAccountStore::open(dir.path().join("accounts.sqlite"))?;
        store.create_account("staff", "secret123", "staff@example.com")?;
        store.update_account_admin_fields("staff", Some(AccountStatus::Banned), None)?;

        let (bridge, receiver) = AdminBridge::new(8);
        drop(receiver);
        let app = test_app(store.clone(), bridge)?;
        let payload = serde_json::to_vec(&serde_json::json!({
            "status": "Active",
            "access_level": "GameMaster",
        }))?;

        let response = app
            .oneshot(
                Request::builder()
                    .method("PATCH")
                    .uri("/accounts/staff")
                    .header("content-type", "application/json")
                    .body(Body::from(payload))?,
            )
            .await?;
        assert_eq!(response.status(), StatusCode::OK);

        let body = to_bytes(response.into_body(), 64 * 1024).await?;
        let json: serde_json::Value = serde_json::from_slice(&body)?;
        assert_eq!(json["account"]["status"], "Active");
        assert_eq!(json["account"]["access_level"], "GameMaster");
        assert_eq!(json["kicked_sessions"], 0);
        Ok(())
    }

    #[tokio::test]
    async fn update_account_rejects_empty_payload_and_unknown_account() -> TestResult {
        let dir = tempfile::tempdir()?;
        let store = SqliteAccountStore::open(dir.path().join("accounts.sqlite"))?;
        let (bridge, receiver) = AdminBridge::new(8);
        drop(receiver);
        let app = test_app(store, bridge)?;

        let empty = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PATCH")
                    .uri("/accounts/ghost")
                    .header("content-type", "application/json")
                    .body(Body::from("{}"))?,
            )
            .await?;
        assert_eq!(empty.status(), StatusCode::BAD_REQUEST);

        let missing = app
            .oneshot(
                Request::builder()
                    .method("PATCH")
                    .uri("/accounts/ghost")
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_vec(
                        &serde_json::json!({ "status": "Active" }),
                    )?))?,
            )
            .await?;
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
        Ok(())
    }

    fn character_dto(
        name: &str,
        entity_id: u64,
        deleted: bool,
        online: bool,
        last_played: u64,
    ) -> CharacterDto {
        CharacterDto {
            name: name.to_string(),
            entity_id,
            created_at: 1,
            last_played,
            total_play_time: 0,
            deleted,
            online,
        }
    }

    #[test]
    fn characters_sort_online_then_offline_then_deleted() {
        let mut characters = vec![
            character_dto("Deleted", 4, true, false, 900),
            character_dto("OfflineOld", 3, false, false, 100),
            character_dto("Online", 1, false, true, 50),
            character_dto("OfflineNew", 2, false, false, 200),
        ];

        sort_characters(&mut characters);

        let names: Vec<&str> = characters
            .iter()
            .map(|character| character.name.as_str())
            .collect();
        assert_eq!(names, vec!["Online", "OfflineNew", "OfflineOld", "Deleted"]);
    }

    #[test]
    fn online_character_keys_include_legacy_owner_serial() {
        let snapshots = vec![
            OnlineCharacterSnapshot {
                character_id: 10,
                owner_serial: 0,
                account_name: Some("alpha".to_string()),
                character_name: Some("Alpha".to_string()),
            },
            OnlineCharacterSnapshot {
                character_id: 20,
                owner_serial: 0x4000_0020,
                account_name: Some("beta".to_string()),
                character_name: Some("Beta".to_string()),
            },
        ];

        let keys = online_character_keys(&snapshots);

        assert!(keys.contains(&10));
        assert!(keys.contains(&20));
        assert!(keys.contains(&u64::from(0x4000_0020_u32)));
        assert_eq!(keys.len(), 3);
    }
}
