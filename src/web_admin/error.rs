//! Web 管理後台統一錯誤與回應格式
//!
//! 所有 Handler 皆透過 [`ApiError`] 回傳統一 JSON 結構：
//! `{ "code", "message", "details" }`；不得使用 `.unwrap()` / `.expect()` /
//! `panic!()` 處理可預期錯誤。

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use thiserror::Error;

/// 統一 API 錯誤回應主體
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ApiErrorBody {
    /// 機器可讀錯誤代碼（例如 `not_found`）
    pub code: &'static str,
    /// 人類可讀錯誤訊息
    pub message: String,
    /// 補充細節（無細節時為 `null`，確保欄位恆存在）
    pub details: Option<String>,
}

/// API 錯誤類型，對應 `400` / `401` / `403` / `404` / `409` / `422` / `500` / `503`
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ApiError {
    /// `400 Bad Request`：請求格式或參數不合法
    #[error("{message}")]
    BadRequest {
        message: String,
        details: Option<String>,
    },

    /// `401 Unauthorized`：缺少或無效的 Bearer Token
    #[error("{message}")]
    Unauthorized {
        message: String,
        details: Option<String>,
    },

    /// `403 Forbidden`：已驗證但權限不足
    #[error("{message}")]
    Forbidden {
        message: String,
        details: Option<String>,
    },

    /// `404 Not Found`：資源不存在
    #[error("{message}")]
    NotFound {
        message: String,
        details: Option<String>,
    },

    /// `409 Conflict`：資源狀態衝突（例如重複建立）
    #[error("{message}")]
    Conflict {
        message: String,
        details: Option<String>,
    },

    /// `422 Unprocessable Entity`：語意或語法錯誤，伺服器無法處理
    #[error("{message}")]
    UnprocessableEntity {
        message: String,
        details: Option<String>,
    },

    /// `500 Internal Server Error`：未預期內部錯誤
    #[error("{message}")]
    Internal {
        message: String,
        details: Option<String>,
    },

    /// `503 Service Unavailable`：ECS 或後端服務暫時不可用
    #[error("{message}")]
    ServiceUnavailable {
        message: String,
        details: Option<String>,
    },
}

impl ApiError {
    /// `400 Bad Request`
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::BadRequest {
            message: message.into(),
            details: None,
        }
    }

    /// `401 Unauthorized`
    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::Unauthorized {
            message: message.into(),
            details: None,
        }
    }

    /// `403 Forbidden`
    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::Forbidden {
            message: message.into(),
            details: None,
        }
    }

    /// `404 Not Found`
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::NotFound {
            message: message.into(),
            details: None,
        }
    }

    /// `409 Conflict`
    pub fn conflict(message: impl Into<String>) -> Self {
        Self::Conflict {
            message: message.into(),
            details: None,
        }
    }

    /// `422 Unprocessable Entity`
    pub fn unprocessable_entity(message: impl Into<String>) -> Self {
        Self::UnprocessableEntity {
            message: message.into(),
            details: None,
        }
    }

    /// `500 Internal Server Error`
    pub fn internal(message: impl Into<String>) -> Self {
        Self::Internal {
            message: message.into(),
            details: None,
        }
    }

    /// `503 Service Unavailable`
    pub fn service_unavailable(message: impl Into<String>) -> Self {
        Self::ServiceUnavailable {
            message: message.into(),
            details: None,
        }
    }

    /// 附加補充細節（覆寫既有 `details`）
    pub fn with_details(mut self, details: impl Into<String>) -> Self {
        let details = Some(details.into());
        match &mut self {
            Self::BadRequest { details: slot, .. }
            | Self::Unauthorized { details: slot, .. }
            | Self::Forbidden { details: slot, .. }
            | Self::NotFound { details: slot, .. }
            | Self::Conflict { details: slot, .. }
            | Self::UnprocessableEntity { details: slot, .. }
            | Self::Internal { details: slot, .. }
            | Self::ServiceUnavailable { details: slot, .. } => *slot = details,
        }
        self
    }

    /// 共用欄位存取，避免各方法重複展開列舉
    fn parts(&self) -> (StatusCode, &'static str, &str, Option<&str>) {
        match self {
            Self::BadRequest { message, details } => (
                StatusCode::BAD_REQUEST,
                "bad_request",
                message.as_str(),
                details.as_deref(),
            ),
            Self::Unauthorized { message, details } => (
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                message.as_str(),
                details.as_deref(),
            ),
            Self::Forbidden { message, details } => (
                StatusCode::FORBIDDEN,
                "forbidden",
                message.as_str(),
                details.as_deref(),
            ),
            Self::NotFound { message, details } => (
                StatusCode::NOT_FOUND,
                "not_found",
                message.as_str(),
                details.as_deref(),
            ),
            Self::Conflict { message, details } => (
                StatusCode::CONFLICT,
                "conflict",
                message.as_str(),
                details.as_deref(),
            ),
            Self::UnprocessableEntity { message, details } => (
                StatusCode::UNPROCESSABLE_ENTITY,
                "unprocessable_entity",
                message.as_str(),
                details.as_deref(),
            ),
            Self::Internal { message, details } => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
                message.as_str(),
                details.as_deref(),
            ),
            Self::ServiceUnavailable { message, details } => (
                StatusCode::SERVICE_UNAVAILABLE,
                "service_unavailable",
                message.as_str(),
                details.as_deref(),
            ),
        }
    }

    /// 對應的 HTTP 狀態碼
    pub fn status(&self) -> StatusCode {
        self.parts().0
    }

    /// 機器可讀錯誤代碼
    pub fn code(&self) -> &'static str {
        self.parts().1
    }

    /// 人類可讀錯誤訊息
    pub fn message(&self) -> &str {
        self.parts().2
    }

    /// 補充細節
    pub fn details(&self) -> Option<&str> {
        self.parts().3
    }

    /// 轉為統一 JSON 主體
    pub fn to_body(&self) -> ApiErrorBody {
        ApiErrorBody {
            code: self.code(),
            message: self.message().to_string(),
            details: self.details().map(str::to_string),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = self.status();
        (status, Json(self.to_body())).into_response()
    }
}

/// 統一成功回應包裹型別
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ApiResponse<T> {
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<T>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ApiErrorBody>,
}

impl<T> ApiResponse<T> {
    /// 成功回應
    pub fn ok(data: T) -> Self {
        Self {
            success: true,
            data: Some(data),
            error: None,
        }
    }

    /// 失敗回應（狀態碼沿用 [`ApiError::status`]）
    pub fn from_error(error: &ApiError) -> Self {
        Self {
            success: false,
            data: None,
            error: Some(error.to_body()),
        }
    }
}

impl<T: Serialize> IntoResponse for ApiResponse<T> {
    fn into_response(self) -> Response {
        Json(self).into_response()
    }
}
