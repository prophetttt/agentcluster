//! Domain failure enum and RFC 9457 `application/problem+json` error responses.
use axum::{
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    Invalid,
    Forbidden,
    NotFound,
    Conflict,
    IpPoolMissing,
    IpPoolExhausted,
    StaleEpoch,
    IdempotencyKeyReused,
    PayloadTooLarge,
    Draining,
    Unavailable,
    Storage,
}

impl From<rusqlite::Error> for Failure {
    fn from(_: rusqlite::Error) -> Self {
        Self::Storage
    }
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
}

impl Problem {
    pub fn new(
        status: StatusCode,
        code: &'static str,
        title: &str,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            kind: format!("https://agentcluster.dev/problems/{code}"),
            title: title.into(),
            status: status.as_u16(),
            code,
            detail: detail.into(),
            request_id: crate::ids::ulid("req_"),
        }
    }

    pub fn validation(detail: impl Into<String>) -> Self {
        Self::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_failed",
            "请求校验失败",
            detail,
        )
    }

    pub fn idempotency_key_reused(detail: impl Into<String>) -> Self {
        Self::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "idempotency_key_reused",
            "幂等键内容冲突",
            detail,
        )
    }

    pub fn payload_too_large(detail: impl Into<String>) -> Self {
        Self::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "payload_too_large",
            "请求体过大",
            detail,
        )
    }

    pub fn unauthenticated(detail: impl Into<String>) -> Self {
        Self::new(
            StatusCode::UNAUTHORIZED,
            "unauthenticated",
            "未认证",
            detail,
        )
    }

    pub fn forbidden(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, "forbidden", "禁止访问", detail)
    }

    pub fn not_found(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, "not_found", "资源不存在", detail)
    }

    pub fn conflict(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, "conflict", "状态冲突", detail)
    }

    pub fn unavailable(detail: impl Into<String>) -> Self {
        Self::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "runtime_unavailable",
            "运行时不可用",
            detail,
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

    pub fn from_failure(err: Failure) -> Self {
        match err {
            Failure::Invalid => Self::validation("输入参数无效"),
            Failure::Forbidden => Self::forbidden("无权操作该租户或节点的资源"),
            Failure::NotFound => Self::not_found("目标资源不存在"),
            Failure::Conflict => Self::conflict("资源当前状态不允许此操作"),
            Failure::IpPoolMissing => Self::new(
                StatusCode::CONFLICT,
                "ip_pool_missing",
                "租户缺少 IPv4 地址",
                "请在节点服务进程配置 AGENTCLUSTER_IP_POOL，或先为该租户分配独立的私网 IPv4 /32 地址",
            ),
            Failure::IpPoolExhausted => Self::new(
                StatusCode::CONFLICT,
                "ip_pool_exhausted",
                "节点 IPv4 地址池已耗尽",
                "请释放不再使用的租户地址，或扩展节点 AGENTCLUSTER_IP_POOL",
            ),
            Failure::StaleEpoch => Self::new(
                StatusCode::CONFLICT,
                "stale_epoch",
                "工作区代次冲突",
                "工作区 epoch 已过期或不匹配",
            ),
            Failure::IdempotencyKeyReused => {
                Self::idempotency_key_reused("同一幂等键对应了不同的业务内容")
            }
            Failure::PayloadTooLarge => Self::payload_too_large("事件消息体超过 256 KiB 上限"),
            Failure::Draining => Self::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "node_draining",
                "节点正在排空维护",
                "当前 NixOS 节点正在排空维护，拒绝接收新执行或新监听部署",
            ),
            Failure::Unavailable => Self::unavailable("容器运行时构建、启动或凭证投递失败"),
            Failure::Storage => Self::internal(),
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
