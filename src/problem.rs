//! RFC 9457 `application/problem+json` error responses (ADR 0012).
use axum::{
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Serialize;

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct FieldError {
    pub pointer: String,
    pub code: String,
}

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Problem {
    #[serde(rename = "type")]
    pub kind: String,
    pub title: String,
    pub status: u16,
    pub code: &'static str,
    pub detail: String,
    pub request_id: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<FieldError>,
}

impl Problem {
    pub fn new(status: StatusCode, code: &'static str, title: &str, detail: impl Into<String>) -> Self {
        Self {
            kind: format!("https://agentcluster.dev/problems/{code}"),
            title: title.into(),
            status: status.as_u16(),
            code,
            detail: detail.into(),
            request_id: crate::ids::ulid("req_"),
            errors: Vec::new(),
        }
    }

    pub fn with_errors(mut self, errors: Vec<FieldError>) -> Self {
        self.errors = errors;
        self
    }

    pub fn validation(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::UNPROCESSABLE_ENTITY, "validation_failed", "请求校验失败", detail)
    }

    pub fn unauthenticated(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "unauthenticated", "未认证", detail)
    }

    pub fn reauth_required(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "reauthentication_required", "需要重新认证", detail)
    }

    pub fn forbidden(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, "forbidden", "权限不足", detail)
    }

    pub fn user_suspended(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, "user_suspended", "用户已停用或正在注销", detail)
    }

    pub fn not_found(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, "not_found", "资源不存在", detail)
    }

    pub fn precondition_failed(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::PRECONDITION_FAILED, "precondition_failed", "版本冲突", detail)
    }

    pub fn conflict(code: &'static str, title: &str, detail: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, code, title, detail)
    }

    pub fn idempotency_reused() -> Self {
        Self::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "idempotency_key_reused",
            "幂等键已被不同请求使用",
            "同一个 Idempotency-Key 不能用于不同的请求体",
        )
    }

    pub fn confirmation_mismatch() -> Self {
        Self::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "confirmation_mismatch",
            "确认信息不匹配",
            "confirmHandle 与用户的 handle 不一致",
        )
    }

    pub fn dependency_cycle() -> Self {
        Self::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "dependency_cycle",
            "任务依赖存在环",
            "dependsOn 不能形成循环依赖",
        )
    }

    pub fn internal() -> Self {
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            "内部错误",
            "服务处理请求时发生内部错误",
        )
    }

    pub fn from_failure(err: crate::credentials::Failure) -> Self {
        match err {
            crate::credentials::Failure::Invalid => Self::validation("输入参数无效"),
            crate::credentials::Failure::Conflict => {
                Self::conflict("stale_revision", "状态或版本冲突", "资源当前状态不允许此操作")
            }
            crate::credentials::Failure::Storage => Self::internal(),
        }
    }
}

impl IntoResponse for Problem {
    fn into_response(self) -> Response {
        let status = StatusCode::from_u16(self.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let body = serde_json::to_string(&self).unwrap_or_else(|_| {
            r#"{"type":"https://agentcluster.dev/problems/internal_error","title":"internal_error","status":500,"code":"internal_error","detail":""}"#.into()
        });
        (
            status,
            [(header::CONTENT_TYPE, "application/problem+json")],
            body,
        )
            .into_response()
    }
}
