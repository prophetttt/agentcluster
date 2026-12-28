//! OpenAPI 3.1 contract for the NixOS runtime node agent (`/internal/v1/...`).
#![allow(dead_code)]
use super::environments::{Action, CredentialAction, EnvironmentLease};
use super::{
    DrainInput, NodeStatusView, OutboxListQuery, RetireInput, RetireResultView, SetNetworkInput,
    TenantNetworkView, WorkspaceListQuery,
};
use crate::{
    artifact_publish::PublishedArtifact,
    blueprint::Package,
    outbox::{OutboxEventView, OutboxListView, OutboxQueue},
    problem::Problem,
    resources::{Limits, Quota, TenantResourcesView},
    scheduler::{
        EnvironmentInput, EnvironmentStatus, NodeStats, UpsertWorkspaceInput, WorkspaceListView,
        WorkspaceView,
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
    path = "/internal/v1/workspaces",
    tag = "workspaces",
    security(("node_bearer" = [])),
    params(WorkspaceListQuery),
    responses((status = 200, body = WorkspaceListView))
)]
fn list_workspaces() {}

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
    path = "/internal/v1/instances/retire",
    tag = "instances",
    security(("node_bearer" = [])),
    request_body = RetireInput,
    responses((status = 200, body = RetireResultView))
)]
fn retire_instances() {}

#[utoipa::path(
    get,
    path = "/internal/v1/outbox",
    tag = "outbox",
    security(("node_bearer" = [])),
    params(OutboxListQuery),
    responses((status = 200, body = OutboxListView))
)]
fn list_outbox() {}

#[utoipa::path(
    post,
    path = "/internal/v1/outbox/{eventId}/replay",
    tag = "outbox",
    security(("node_bearer" = [])),
    params(("eventId" = String, Path)),
    responses(
        (status = 200, body = OutboxEventView),
        (status = 404, body = Problem, content_type = "application/problem+json"),
        (status = 409, body = Problem, content_type = "application/problem+json")
    )
)]
fn replay_outbox_event() {}

#[utoipa::path(
    delete,
    path = "/internal/v1/outbox/{eventId}",
    tag = "outbox",
    security(("node_bearer" = [])),
    params(("eventId" = String, Path)),
    responses(
        (status = 204, description = "Outbox event explicitly disposed"),
        (status = 404, body = Problem, content_type = "application/problem+json")
    )
)]
fn dispose_outbox_event() {}
#[utoipa::path(post,path="/internal/v1/environments",tag="environment",security(("node_bearer"=[])),request_body=EnvironmentInput,
    responses((status=201,body=EnvironmentLease),(status=409,body=Problem),(status=422,body=Problem)))]
fn create_environment() {}

#[utoipa::path(get,path="/internal/v1/environments/{runId}",tag="environment",security(("node_bearer"=[])),params(("runId"=String,Path)),
    responses((status=200,body=EnvironmentStatus)))]
fn environment_status() {}

#[utoipa::path(delete,path="/internal/v1/environments/{runId}",tag="environment",security(("node_bearer"=[])),params(("runId"=String,Path)),
    responses((status=204,description="Cancel lease and schedule destruction")))]
fn cancel_environment() {}

#[utoipa::path(post,path="/internal/v1/environments/{runId}/complete",tag="environment",security(("node_bearer"=[])),params(("runId"=String,Path)),
    responses((status=204,description="Publish artifacts and close lease"),(status=409,body=Problem)))]
fn complete_environment() {}

#[utoipa::path(post,path="/internal/v1/environments/{runId}/credential-actions",tag="environment",security(("node_bearer"=[])),params(("runId"=String,Path)),request_body=CredentialAction,
    responses((status=204,description="Isolated broker acknowledged"),(status=403,body=Problem),(status=503,body=Problem)))]
fn credential_action() {}

#[utoipa::path(get,path="/internal/v1/environments/{runId}/stdio/{tool}",tag="environment",security(("stdio_bearer"=[])),params(("runId"=String,Path),("tool"=String,Path)),
    responses((status=101,description="WebSocket: binary stdin, text eof. Output binary tagged 1=stdout or 2=stderr. Final text JSON exitCode."),(status=401,body=Problem)))]
fn environment_stdio() {}

#[derive(OpenApi)]
#[openapi(
    info(title="Agentcluster Environment Node API",version="0.2.0"),
    modifiers(&SecurityAddon),
    paths(healthz,get_node,set_drain,list_workspaces,get_workspace,upsert_workspace,delete_workspace,
        get_network,put_network,delete_network,get_resources,put_quota,resize_instance,retire_instances,
        list_outbox,replay_outbox_event,dispose_outbox_event,create_environment,environment_status,cancel_environment,
        complete_environment,credential_action,environment_stdio),
    components(schemas(Problem,NodeStats,NodeStatusView,DrainInput,UpsertWorkspaceInput,WorkspaceView,
        WorkspaceListView,SetNetworkInput,TenantNetworkView,Limits,Quota,TenantResourcesView,Package,
        RetireInput,RetireResultView,PublishedArtifact,OutboxQueue,OutboxEventView,OutboxListView,
        EnvironmentInput,EnvironmentLease,EnvironmentStatus,CredentialAction,Action))
)]
struct EnvironmentDoc;
pub fn json() -> String {
    let mut doc = EnvironmentDoc::openapi();
    doc.components.as_mut().unwrap().add_security_scheme(
        "stdio_bearer",
        SecurityScheme::Http(
            Http::builder()
                .scheme(HttpAuthScheme::Bearer)
                .description(Some("Run-scoped stdioToken"))
                .build(),
        ),
    );
    doc.to_pretty_json()
        .expect("environment OpenAPI serialization")
}
