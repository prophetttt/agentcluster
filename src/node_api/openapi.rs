//! OpenAPI 3.1 contract for the NixOS runtime node agent (`/internal/v1/...`).
#![allow(dead_code)]

use super::{
    DrainInput, NodeStatusView, PutRevisionInput, RetireInput, RetireResultView, SetNetworkInput,
    TenantNetworkView, TurnInput,
};
use crate::{
    blueprint::{Package, Preview},
    problem::Problem,
    resources::{Limits, Quota, TenantResourcesView},
    run_token::{Jwk, Jwks},
    scheduler::{
        CreateExecutionInput, ExecutionLeaseView, ExecutionStatusView, NodeStats, RevisionView,
        UpsertWorkspaceInput, WorkspaceView,
    },
};
use utoipa::{
    Modify, OpenApi,
    openapi::security::{Http, HttpAuthScheme, SecurityScheme},
};

struct SecurityAddon;

impl Modify for SecurityAddon {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        let components = openapi.components.get_or_insert_with(Default::default);
        components.add_security_scheme(
            "node_bearer",
            SecurityScheme::Http(
                Http::builder()
                    .scheme(HttpAuthScheme::Bearer)
                    .description(Some("Shared control-plane to node-agent bearer token"))
                    .build(),
            ),
        );
    }
}

#[utoipa::path(get, path = "/healthz", tag = "node", responses((status = 200, description = "Node agent liveness")))]
fn healthz() {}

#[utoipa::path(
    get,
    path = "/internal/v1/jwks.json",
    tag = "node",
    responses((status = 200, description = "Ed25519 JWKS for verifying Run JWTs at the LLM Gateway", body = Jwks))
)]
fn jwks() {}

#[utoipa::path(
    get,
    path = "/internal/v1/node",
    tag = "node",
    security(("node_bearer" = [])),
    responses((status = 200, body = NodeStatusView))
)]
fn get_node() {}

#[utoipa::path(
    put,
    path = "/internal/v1/node/drain",
    tag = "node",
    security(("node_bearer" = [])),
    request_body = DrainInput,
    responses((status = 200, body = NodeStatusView))
)]
fn set_drain() {}

#[utoipa::path(
    get,
    path = "/internal/v1/workspaces/{workspaceId}",
    tag = "workspaces",
    security(("node_bearer" = [])),
    params(("workspaceId" = String, Path)),
    responses(
        (status = 200, body = WorkspaceView),
        (status = 404, body = Problem, content_type = "application/problem+json")
    )
)]
fn get_workspace() {}

#[utoipa::path(
    put,
    path = "/internal/v1/workspaces/{workspaceId}",
    tag = "workspaces",
    security(("node_bearer" = [])),
    params(("workspaceId" = String, Path)),
    request_body = UpsertWorkspaceInput,
    responses(
        (status = 200, body = WorkspaceView),
        (status = 409, body = Problem, content_type = "application/problem+json")
    )
)]
fn upsert_workspace() {}

#[utoipa::path(
    delete,
    path = "/internal/v1/workspaces/{workspaceId}",
    tag = "workspaces",
    security(("node_bearer" = [])),
    params(("workspaceId" = String, Path)),
    responses(
        (status = 204, description = "Workspace marked deleted and local directory purged"),
        (status = 409, body = Problem, content_type = "application/problem+json")
    )
)]
fn delete_workspace() {}

#[utoipa::path(
    get,
    path = "/internal/v1/tenants/{tenantId}/network",
    tag = "tenants",
    security(("node_bearer" = [])),
    params(("tenantId" = String, Path)),
    responses((status = 200, body = TenantNetworkView))
)]
fn get_network() {}

#[utoipa::path(
    put,
    path = "/internal/v1/tenants/{tenantId}/network",
    tag = "tenants",
    security(("node_bearer" = [])),
    params(("tenantId" = String, Path)),
    request_body = SetNetworkInput,
    responses((status = 200, body = TenantNetworkView))
)]
fn put_network() {}

#[utoipa::path(
    delete,
    path = "/internal/v1/tenants/{tenantId}/network",
    tag = "tenants",
    security(("node_bearer" = [])),
    params(("tenantId" = String, Path)),
    responses((status = 204))
)]
fn delete_network() {}

#[utoipa::path(
    get,
    path = "/internal/v1/tenants/{tenantId}/resources",
    tag = "tenants",
    security(("node_bearer" = [])),
    params(("tenantId" = String, Path)),
    responses((status = 200, body = TenantResourcesView))
)]
fn get_resources() {}

#[utoipa::path(
    put,
    path = "/internal/v1/tenants/{tenantId}/resources",
    tag = "tenants",
    security(("node_bearer" = [])),
    params(("tenantId" = String, Path)),
    request_body = Quota,
    responses((status = 200, body = TenantResourcesView))
)]
fn put_quota() {}

#[utoipa::path(
    put,
    path = "/internal/v1/tenants/{tenantId}/instances/{instanceId}/resources",
    tag = "tenants",
    security(("node_bearer" = [])),
    params(("tenantId" = String, Path), ("instanceId" = String, Path)),
    request_body = Limits,
    responses((status = 204))
)]
fn resize_instance() {}

#[utoipa::path(
    post,
    path = "/internal/v1/revisions/preview",
    tag = "revisions",
    security(("node_bearer" = [])),
    request_body = Package,
    responses((status = 200, body = Preview))
)]
fn preview_revision() {}

#[utoipa::path(
    put,
    path = "/internal/v1/revisions/{revisionId}",
    tag = "revisions",
    security(("node_bearer" = [])),
    params(("revisionId" = String, Path)),
    request_body = PutRevisionInput,
    responses((status = 200, body = RevisionView))
)]
fn put_revision() {}

#[utoipa::path(
    post,
    path = "/internal/v1/instances/retire",
    tag = "instances",
    security(("node_bearer" = [])),
    request_body = RetireInput,
    responses((status = 200, body = RetireResultView))
)]
fn retire_instances() {}

#[utoipa::path(
    post,
    path = "/internal/v1/executions",
    tag = "executions",
    security(("node_bearer" = [])),
    request_body = CreateExecutionInput,
    responses(
        (status = 201, body = ExecutionLeaseView),
        (status = 409, body = Problem, content_type = "application/problem+json"),
        (status = 503, body = Problem, content_type = "application/problem+json")
    )
)]
fn create_execution() {}

#[utoipa::path(
    get,
    path = "/internal/v1/executions/{runId}",
    tag = "executions",
    security(("node_bearer" = [])),
    params(("runId" = String, Path)),
    responses((status = 200, body = ExecutionStatusView))
)]
fn get_execution() {}

#[utoipa::path(
    delete,
    path = "/internal/v1/executions/{runId}",
    tag = "executions",
    security(("node_bearer" = [])),
    params(("runId" = String, Path)),
    responses((status = 202), (status = 204))
)]
fn cancel_execution() {}

#[utoipa::path(
    post,
    path = "/internal/v1/executions/{runId}/turn",
    tag = "executions",
    security(("node_bearer" = [])),
    params(("runId" = String, Path)),
    request_body = TurnInput,
    responses((status = 202))
)]
fn submit_turn() {}

#[derive(OpenApi)]
#[openapi(
    info(
        title = "Agentcluster NixOS Node Agent API",
        version = "0.2.0",
        description = "Internal HTTP contract executed on each NixOS runtime host for workspace binding, container pooling, Ed25519 Run JWT issuance, and Codex turn execution."
    ),
    modifiers(&SecurityAddon),
    paths(
        healthz,
        jwks,
        get_node,
        set_drain,
        get_workspace,
        upsert_workspace,
        delete_workspace,
        get_network,
        put_network,
        delete_network,
        get_resources,
        put_quota,
        resize_instance,
        preview_revision,
        put_revision,
        retire_instances,
        create_execution,
        get_execution,
        cancel_execution,
        submit_turn
    ),
    components(schemas(
        Problem,
        Jwk,
        Jwks,
        NodeStats,
        NodeStatusView,
        DrainInput,
        UpsertWorkspaceInput,
        WorkspaceView,
        TenantNetworkView,
        SetNetworkInput,
        Limits,
        Quota,
        TenantResourcesView,
        Package,
        Preview,
        PutRevisionInput,
        RevisionView,
        RetireInput,
        RetireResultView,
        CreateExecutionInput,
        ExecutionLeaseView,
        ExecutionStatusView,
        TurnInput
    ))
)]
struct ApiDoc;

pub fn json() -> String {
    ApiDoc::openapi()
        .to_pretty_json()
        .expect("OpenAPI JSON serialization")
}
