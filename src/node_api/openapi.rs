//! OpenAPI 3.1 contract for the NixOS runtime node agent (`/internal/v1/...`).
#![allow(dead_code)]

use super::{
    DrainInput, ExecutionListQuery, LlmCredentialListQuery, NodeStatusView, OutboxListQuery,
    PersonalBlueprintListQuery, PutRevisionInput, RetireInput, RetireResultView, SetNetworkInput,
    TenantNetworkView, TurnInput, WorkspaceListQuery,
};
use crate::{
    artifact_publish::PublishedArtifact,
    blueprint::{Build, Engine, ListenerSpec, Llm, LlmMode, Metadata, Package, Preview},
    listeners::{
        DeleteListenerQuery, ListenerLeaseView, ListenerListQuery, ListenerListView,
        ListenerStatusView, PutListenerInput, RenewListenerLeaseInput,
    },
    outbox::{OutboxEventView, OutboxListView, OutboxQueue},
    problem::Problem,
    resources::{Limits, Quota, TenantResourcesView},
    run_token::{Jwk, Jwks},
    scheduler::{
        CreateExecutionInput, ExecutionLeaseView, ExecutionListView, ExecutionStatusView,
        LlmCredentialListView, LlmCredentialView, LlmWireApi, NodeStats, PersonalBlueprintListView,
        PersonalBlueprintView, PutLlmCredentialInput, PutPersonalBlueprintInput,
        RevisionDetailView, RevisionListView, RevisionSummaryView, RevisionView,
        UpsertWorkspaceInput, WorkspaceListView, WorkspaceView,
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
    get,
    path = "/internal/v1/revisions",
    tag = "revisions",
    security(("node_bearer" = [])),
    responses((status = 200, body = RevisionListView))
)]
fn list_revisions() {}

#[utoipa::path(
    get,
    path = "/internal/v1/revisions/{revisionId}",
    tag = "revisions",
    security(("node_bearer" = [])),
    params(("revisionId" = String, Path)),
    responses(
        (status = 200, body = RevisionDetailView),
        (status = 404, body = Problem, content_type = "application/problem+json")
    )
)]
fn get_revision() {}

#[utoipa::path(
    post,
    path = "/internal/v1/revisions/preview",
    tag = "revisions",
    security(("node_bearer" = [])),
    request_body = Package,
    responses(
        (status = 200, body = Preview),
        (status = 422, body = Problem, content_type = "application/problem+json")
    )
)]
fn preview_revision() {}

#[utoipa::path(
    put,
    path = "/internal/v1/revisions/{revisionId}",
    tag = "revisions",
    security(("node_bearer" = [])),
    params(("revisionId" = String, Path)),
    request_body = PutRevisionInput,
    responses(
        (status = 200, body = RevisionView),
        (status = 409, body = Problem, content_type = "application/problem+json"),
        (status = 422, body = Problem, content_type = "application/problem+json")
    )
)]
fn put_revision() {}

#[utoipa::path(
    delete,
    path = "/internal/v1/revisions/{revisionId}",
    tag = "revisions",
    security(("node_bearer" = [])),
    params(("revisionId" = String, Path)),
    responses(
        (status = 204, description = "Revision removed from node cache"),
        (status = 404, body = Problem, content_type = "application/problem+json"),
        (status = 409, body = Problem, content_type = "application/problem+json")
    )
)]
fn delete_revision() {}

#[utoipa::path(
    get,
    path = "/internal/v1/personal-blueprints",
    tag = "personal-blueprints",
    security(("node_bearer" = [])),
    params(PersonalBlueprintListQuery),
    responses((status = 200, body = PersonalBlueprintListView))
)]
fn list_personal_blueprints() {}

#[utoipa::path(
    get,
    path = "/internal/v1/personal-blueprints/{blueprintId}",
    tag = "personal-blueprints",
    security(("node_bearer" = [])),
    params(("blueprintId" = String, Path)),
    responses(
        (status = 200, body = PersonalBlueprintView),
        (status = 404, body = Problem, content_type = "application/problem+json")
    )
)]
fn get_personal_blueprint() {}

#[utoipa::path(
    put,
    path = "/internal/v1/personal-blueprints/{blueprintId}",
    tag = "personal-blueprints",
    security(("node_bearer" = [])),
    params(("blueprintId" = String, Path)),
    request_body = PutPersonalBlueprintInput,
    responses(
        (status = 200, body = PersonalBlueprintView),
        (status = 404, body = Problem, content_type = "application/problem+json"),
        (status = 422, body = Problem, content_type = "application/problem+json")
    )
)]
fn put_personal_blueprint() {}

#[utoipa::path(
    delete,
    path = "/internal/v1/personal-blueprints/{blueprintId}",
    tag = "personal-blueprints",
    security(("node_bearer" = [])),
    params(("blueprintId" = String, Path)),
    responses(
        (status = 204, description = "Personal blueprint deleted"),
        (status = 404, body = Problem, content_type = "application/problem+json")
    )
)]
fn delete_personal_blueprint() {}

#[utoipa::path(
    get,
    path = "/internal/v1/llm-credentials",
    tag = "llm-credentials",
    security(("node_bearer" = [])),
    params(LlmCredentialListQuery),
    responses((status = 200, body = LlmCredentialListView))
)]
fn list_llm_credentials() {}

#[utoipa::path(
    get,
    path = "/internal/v1/llm-credentials/{credentialId}",
    tag = "llm-credentials",
    security(("node_bearer" = [])),
    params(("credentialId" = String, Path)),
    responses(
        (status = 200, body = LlmCredentialView),
        (status = 404, body = Problem, content_type = "application/problem+json")
    )
)]
fn get_llm_credential() {}

#[utoipa::path(
    put,
    path = "/internal/v1/llm-credentials/{credentialId}",
    tag = "llm-credentials",
    security(("node_bearer" = [])),
    params(("credentialId" = String, Path)),
    request_body = PutLlmCredentialInput,
    responses(
        (status = 200, body = LlmCredentialView),
        (status = 409, body = Problem, content_type = "application/problem+json"),
        (status = 422, body = Problem, content_type = "application/problem+json")
    )
)]
fn put_llm_credential() {}

#[utoipa::path(
    delete,
    path = "/internal/v1/llm-credentials/{credentialId}",
    tag = "llm-credentials",
    security(("node_bearer" = [])),
    params(("credentialId" = String, Path)),
    responses(
        (status = 204, description = "LLM credential deleted"),
        (status = 404, body = Problem, content_type = "application/problem+json"),
        (status = 409, body = Problem, content_type = "application/problem+json")
    )
)]
fn delete_llm_credential() {}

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
    path = "/internal/v1/executions",
    tag = "executions",
    security(("node_bearer" = [])),
    params(ExecutionListQuery),
    responses((status = 200, body = ExecutionListView))
)]
fn list_executions() {}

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

#[utoipa::path(
    get,
    path = "/internal/v1/listeners",
    tag = "listeners",
    security(("node_bearer" = [])),
    params(ListenerListQuery),
    responses((status = 200, body = ListenerListView))
)]
fn list_listeners() {}

#[utoipa::path(
    get,
    path = "/internal/v1/listeners/{listenerId}",
    tag = "listeners",
    security(("node_bearer" = [])),
    params(("listenerId" = String, Path)),
    responses(
        (status = 200, body = ListenerStatusView),
        (status = 404, body = Problem, content_type = "application/problem+json")
    )
)]
fn get_listener() {}

#[utoipa::path(
    put,
    path = "/internal/v1/listeners/{listenerId}",
    tag = "listeners",
    security(("node_bearer" = [])),
    params(("listenerId" = String, Path)),
    request_body = PutListenerInput,
    responses(
        (status = 202, body = ListenerStatusView, headers(("Location" = String, description = "Status poll URL"))),
        (status = 403, body = Problem, content_type = "application/problem+json"),
        (status = 404, body = Problem, content_type = "application/problem+json"),
        (status = 409, body = Problem, content_type = "application/problem+json"),
        (status = 422, body = Problem, content_type = "application/problem+json"),
        (status = 503, body = Problem, content_type = "application/problem+json")
    )
)]
fn put_listener() {}

#[utoipa::path(
    put,
    path = "/internal/v1/listeners/{listenerId}/lease",
    tag = "listeners",
    security(("node_bearer" = [])),
    params(("listenerId" = String, Path)),
    request_body = RenewListenerLeaseInput,
    responses(
        (status = 200, body = ListenerLeaseView),
        (status = 404, body = Problem, content_type = "application/problem+json"),
        (status = 409, body = Problem, content_type = "application/problem+json"),
        (status = 422, body = Problem, content_type = "application/problem+json")
    )
)]
fn renew_listener_lease() {}

#[utoipa::path(
    delete,
    path = "/internal/v1/listeners/{listenerId}",
    tag = "listeners",
    security(("node_bearer" = [])),
    params(("listenerId" = String, Path), DeleteListenerQuery),
    responses(
        (status = 202, body = ListenerStatusView, headers(("Location" = String, description = "Status poll URL"))),
        (status = 204, description = "Listener already stopped"),
        (status = 404, body = Problem, content_type = "application/problem+json"),
        (status = 409, body = Problem, content_type = "application/problem+json")
    )
)]
fn delete_listener() {}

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

#[derive(OpenApi)]
#[openapi(
    info(
        title = "Agentcluster NixOS Node Agent API",
        version = "0.2.0",
        description = "Internal HTTP contract executed on each NixOS runtime host for workspace binding, container pooling, Ed25519 Run JWT issuance, and pluggable agent turn execution."
    ),
    modifiers(&SecurityAddon),
    paths(
        healthz,
        jwks,
        get_node,
        set_drain,
        list_workspaces,
        get_workspace,
        upsert_workspace,
        delete_workspace,
        get_network,
        put_network,
        delete_network,
        get_resources,
        put_quota,
        resize_instance,
        list_revisions,
        get_revision,
        preview_revision,
        put_revision,
        delete_revision,
        list_personal_blueprints,
        get_personal_blueprint,
        put_personal_blueprint,
        delete_personal_blueprint,
        list_llm_credentials,
        get_llm_credential,
        put_llm_credential,
        delete_llm_credential,
        retire_instances,
        list_executions,
        create_execution,
        get_execution,
        cancel_execution,
        submit_turn,
        list_listeners,
        get_listener,
        put_listener,
        renew_listener_lease,
        delete_listener,
        list_outbox,
        replay_outbox_event,
        dispose_outbox_event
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
        WorkspaceListView,
        TenantNetworkView,
        SetNetworkInput,
        Limits,
        Quota,
        TenantResourcesView,
        Metadata,
        Engine,
        ListenerSpec,
        Build,
        Package,
        Preview,
        PutRevisionInput,
        RevisionView,
        RevisionSummaryView,
        RevisionDetailView,
        RevisionListView,
        PutPersonalBlueprintInput,
        PersonalBlueprintView,
        PersonalBlueprintListView,
        LlmMode,
        Llm,
        LlmWireApi,
        PutLlmCredentialInput,
        LlmCredentialView,
        LlmCredentialListView,
        RetireInput,
        RetireResultView,
        CreateExecutionInput,
        ExecutionLeaseView,
        ExecutionStatusView,
        PublishedArtifact,
        ExecutionListView,
        TurnInput,
        PutListenerInput,
        ListenerStatusView,
        ListenerListView,
        RenewListenerLeaseInput,
        ListenerLeaseView,
        OutboxQueue,
        OutboxEventView,
        OutboxListView
    ))
)]
struct ApiDoc;

pub fn json() -> String {
    ApiDoc::openapi()
        .to_pretty_json()
        .expect("OpenAPI JSON serialization")
}
