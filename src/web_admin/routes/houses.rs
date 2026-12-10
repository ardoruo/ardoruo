//! 房屋列表查詢與強制拆除路由（`T3.4.2`）
//!
//! `GET /api/v1/houses` 支援依屋主、地圖與老化狀態篩選及分頁；
//! `DELETE /api/v1/houses/{id}` 經 [`HouseService`] 派發強制拆除指令，
//! 回收屋內儲物箱／鎖定物件後刪除 SQLite 紀錄，並回傳回收摘要。
//!
//! Handler 僅持有儲存 Handle 與 [`AdminBridge`](crate::web_admin::bridge::AdminBridge)，
//! 不直接持有或鎖定 Bevy ECS `World`；所有阻塞式 SQLite 操作皆由 [`HouseService`]
//! 包裝於 `tokio::task::spawn_blocking`。寫入類請求由全域稽核中介層自動記錄。

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, Query, State};
use serde::{Deserialize, Serialize};

use crate::web_admin::ApiResult;
use crate::web_admin::bridge::{AdminBridgeError, DemolishHouseOutcome};
use crate::web_admin::character_service::HouseAgingState;
use crate::web_admin::error::ApiError;
use crate::web_admin::house_service::{
    AdminHouseSummary, HouseListFilter, HouseService, HouseServiceError,
};
use crate::web_admin::state::AdminAppState;

/// `page_size` 預設值
pub const DEFAULT_HOUSE_PAGE_SIZE: u32 = 20;
/// `page_size` 上限
pub const MAX_HOUSE_PAGE_SIZE: u32 = 200;

/// `GET /api/v1/houses` 查詢參數
#[derive(Debug, Clone, Default, Deserialize)]
pub struct HouseListQuery {
    /// 屋主網絡序列號（十進位／`0x` 十六進位）或屋主名稱
    #[serde(default, alias = "owner_serial", alias = "owner_id")]
    pub owner: Option<String>,
    /// 地圖 ID
    #[serde(default, alias = "map_id")]
    pub map: Option<String>,
    /// 老化／衰敗狀態（`unknown`／`active`／`idle`／`condemned`）
    #[serde(default, alias = "aging_state", alias = "status")]
    pub aging: Option<String>,
    /// 頁碼（從 1 開始，缺省或 0 視為第 1 頁）
    #[serde(default)]
    pub page: Option<u32>,
    /// 每頁筆數（缺省 [`DEFAULT_HOUSE_PAGE_SIZE`]，上限 [`MAX_HOUSE_PAGE_SIZE`]）
    #[serde(default)]
    pub page_size: Option<u32>,
}

/// `DELETE /api/v1/houses/{id}` 查詢參數
#[derive(Debug, Clone, Default, Deserialize)]
pub struct DeleteHouseQuery {
    /// 是否將回收物件送入屋主銀行箱（預設 `true`；`false` 改放安全回收箱）
    #[serde(default, alias = "refund")]
    pub refund_to_bank: Option<String>,
}

/// 房屋分頁查詢回應
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HouseListResponse {
    /// 符合條件的房屋總數（不受分頁限制）
    pub total: usize,
    /// 實際套用的頁碼
    pub page: u32,
    /// 實際套用的每頁筆數
    pub page_size: u32,
    /// 當頁房屋摘要
    pub houses: Vec<AdminHouseSummary>,
}

/// 房屋強制拆除回應
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HouseDemolitionResponse {
    /// 房屋持久化 ID
    pub house_id: u64,
    /// 實際移除的 ECS 實體數
    pub removed_entities: usize,
    /// 回收的物件根數
    pub recovered_items: usize,
    /// 回收物件中的容器數
    pub recovered_containers: usize,
    /// 是否送入屋主銀行箱
    pub refunded_to_bank: bool,
    /// 回收目標容器序列號
    pub target_container_serial: u32,
}

impl From<DemolishHouseOutcome> for HouseDemolitionResponse {
    fn from(outcome: DemolishHouseOutcome) -> Self {
        Self {
            house_id: outcome.house_id,
            removed_entities: outcome.removed_entities,
            recovered_items: outcome.recovered_items,
            recovered_containers: outcome.recovered_containers,
            refunded_to_bank: outcome.refunded_to_bank,
            target_container_serial: outcome.target_container_serial,
        }
    }
}

/// 屋主篩選條件（序列號或名稱）
enum OwnerFilter {
    Serial(u32),
    Name(String),
}

/// `GET /api/v1/houses`
///
/// 房屋資料由 [`HouseService`] 於 `spawn_blocking` 內彙整，再於本層套用
/// 屋主名稱篩選與分頁；不會阻塞非同步執行器。
pub async fn list_houses(
    State(state): State<AdminAppState>,
    Query(query): Query<HouseListQuery>,
) -> ApiResult<HouseListResponse> {
    let service = resolve_house_service(&state)?;
    let owner_filter = parse_owner_filter(query.owner.as_deref())?;
    let map_id = parse_optional_u8(query.map.as_deref(), "地圖 ID")?;
    let aging_state = parse_optional_aging(query.aging.as_deref())?;

    let owner_serial = match &owner_filter {
        Some(OwnerFilter::Serial(serial)) => Some(*serial),
        _ => None,
    };
    let filter = HouseListFilter {
        owner_serial,
        map_id,
        aging_state,
    };

    let page = query.page.unwrap_or(1).max(1);
    let page_size = query
        .page_size
        .unwrap_or(DEFAULT_HOUSE_PAGE_SIZE)
        .clamp(1, MAX_HOUSE_PAGE_SIZE);

    let mut houses = service
        .list_houses_filtered(filter)
        .await
        .map_err(map_house_service_error)?;

    if let Some(OwnerFilter::Name(name)) = owner_filter {
        let needle = name.to_ascii_lowercase();
        houses.retain(|house| {
            house
                .owner_name
                .as_deref()
                .is_some_and(|owner| owner.to_ascii_lowercase().contains(&needle))
        });
    }

    let total = houses.len();
    let skip = usize::try_from(page.saturating_sub(1))
        .unwrap_or(usize::MAX)
        .saturating_mul(page_size as usize)
        .min(total);
    let houses = houses
        .into_iter()
        .skip(skip)
        .take(page_size as usize)
        .collect();

    Ok(Json(HouseListResponse {
        total,
        page,
        page_size,
        houses,
    }))
}

/// `DELETE /api/v1/houses/{id}`
///
/// 房屋不存在時回傳 `404 Not Found`；存在則經 [`AdminBridge`] 執行強制拆除，
/// 由 [`HouseService`] 於 ECS 完成回收後刪除 SQLite 紀錄。稽核日誌由全域
/// 中介層依 `DELETE` 方法自動寫入。
pub async fn delete_house(
    State(state): State<AdminAppState>,
    Path(raw_id): Path<String>,
    Query(query): Query<DeleteHouseQuery>,
) -> ApiResult<HouseDemolitionResponse> {
    let house_id = parse_house_id(&raw_id)?;
    let refund_to_bank =
        parse_optional_bool(query.refund_to_bank.as_deref(), "refund_to_bank")?.unwrap_or(true);
    let service = resolve_house_service(&state)?;

    let outcome = service
        .demolish_house(state.bridge(), house_id, refund_to_bank)
        .await
        .map_err(map_house_service_error)?;

    Ok(Json(HouseDemolitionResponse::from(outcome)))
}

fn resolve_house_service(state: &AdminAppState) -> Result<HouseService, ApiError> {
    let character_service = state
        .character_service()
        .ok_or_else(|| ApiError::service_unavailable("房屋管理服務尚未初始化"))?;
    Ok(HouseService::new(
        Arc::clone(character_service.entity_store()),
        Arc::clone(character_service.house_store()),
    ))
}

fn parse_house_id(raw: &str) -> Result<u64, ApiError> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix("house:")
        .or_else(|| trimmed.strip_prefix("house_id:"))
        .or_else(|| trimmed.strip_prefix("id:"))
        .unwrap_or(trimmed)
        .trim();
    if stripped.is_empty() {
        return Err(ApiError::bad_request("房屋 ID 不可為空"));
    }

    let (radix, digits) = match stripped
        .strip_prefix("0x")
        .or_else(|| stripped.strip_prefix("0X"))
    {
        Some(hex) => (16, hex),
        None => (10, stripped),
    };
    if digits.is_empty() {
        return Err(ApiError::bad_request("房屋 ID 格式不正確")
            .with_details(format!("無法解析房屋 ID：{raw}")));
    }

    u64::from_str_radix(digits, radix).map_err(|error| {
        ApiError::bad_request("房屋 ID 格式不正確")
            .with_details(format!("無法解析房屋 ID {raw}：{error}"))
    })
}

fn parse_owner_filter(raw: Option<&str>) -> Result<Option<OwnerFilter>, ApiError> {
    let Some(raw) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };

    let prefixed = raw
        .strip_prefix("owner:")
        .or_else(|| raw.strip_prefix("owner_serial:"))
        .or_else(|| raw.strip_prefix("serial:"))
        .map(str::trim)
        .unwrap_or(raw);

    let looks_numeric = prefixed
        .strip_prefix("0x")
        .or_else(|| prefixed.strip_prefix("0X"))
        .is_some_and(|hex| !hex.is_empty() && hex.chars().all(|c| c.is_ascii_hexdigit()))
        || (!prefixed.is_empty() && prefixed.chars().all(|c| c.is_ascii_digit()));

    if !looks_numeric {
        return Ok(Some(OwnerFilter::Name(raw.to_string())));
    }

    let (radix, digits) = match prefixed
        .strip_prefix("0x")
        .or_else(|| prefixed.strip_prefix("0X"))
    {
        Some(hex) => (16, hex),
        None => (10, prefixed),
    };
    let serial = u32::from_str_radix(digits, radix).map_err(|error| {
        ApiError::bad_request("屋主序列號格式不正確")
            .with_details(format!("無法解析屋主序列號 {raw}：{error}"))
    })?;
    Ok(Some(OwnerFilter::Serial(serial)))
}

fn parse_optional_u8(raw: Option<&str>, label: &str) -> Result<Option<u8>, ApiError> {
    let Some(raw) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    raw.parse::<u8>().map(Some).map_err(|error| {
        ApiError::bad_request(format!("{label} 格式不正確"))
            .with_details(format!("無法解析 {label} {raw}：{error}"))
    })
}

fn parse_optional_aging(raw: Option<&str>) -> Result<Option<HouseAgingState>, ApiError> {
    let Some(raw) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    match raw.to_ascii_lowercase().as_str() {
        "unknown" => Ok(Some(HouseAgingState::Unknown)),
        "active" => Ok(Some(HouseAgingState::Active)),
        "idle" => Ok(Some(HouseAgingState::Idle)),
        "condemned" | "decayed" | "condemned_for_demolition" => {
            Ok(Some(HouseAgingState::Condemned))
        }
        other => Err(
            ApiError::bad_request("老化狀態不合法").with_details(format!(
                "不支援的老化狀態 {other}；可用值：unknown、active、idle、condemned"
            )),
        ),
    }
}

fn parse_optional_bool(raw: Option<&str>, label: &str) -> Result<Option<bool>, ApiError> {
    let Some(raw) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    match raw.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(Some(true)),
        "0" | "false" | "no" | "off" => Ok(Some(false)),
        _ => Err(ApiError::bad_request(format!("{label} 格式不正確"))
            .with_details(format!("{label} 僅接受 true／false，收到：{raw}"))),
    }
}

fn map_house_service_error(error: HouseServiceError) -> ApiError {
    match error {
        HouseServiceError::NotFound { house_id } => {
            ApiError::not_found("房屋不存在").with_details(format!("house_id={house_id}"))
        }
        HouseServiceError::Persistence(error) if error.is_not_found() => {
            ApiError::not_found("房屋不存在").with_details(error.to_string())
        }
        HouseServiceError::Persistence(error) => {
            ApiError::internal("房屋資料存取失敗").with_details(error.to_string())
        }
        HouseServiceError::Bridge(error) => map_bridge_error(error),
        HouseServiceError::TaskJoin { message } => {
            ApiError::internal("等待房屋管理任務失敗").with_details(message)
        }
    }
}

fn map_bridge_error(error: AdminBridgeError) -> ApiError {
    match &error {
        AdminBridgeError::HandlerFailed { message } if message.contains("找不到房屋") => {
            ApiError::not_found("房屋不存在").with_details(message.clone())
        }
        AdminBridgeError::HandlerFailed { .. } => {
            ApiError::internal("強制拆除房屋失敗").with_details(error.to_string())
        }
        AdminBridgeError::ChannelFull { .. }
        | AdminBridgeError::ChannelClosed
        | AdminBridgeError::ResponseTimeout { .. }
        | AdminBridgeError::ResponseDropped => {
            ApiError::service_unavailable("ECS 管理橋接暫時不可用").with_details(error.to_string())
        }
    }
}
