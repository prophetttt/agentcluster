//! OpenAPI 3.1 规范文档生成。`utoipa` 契约定义严格收拢在此模块，不侵入概念层与应用层。
#![allow(dead_code)]

use super::{
    DrainInput, RetireInput, RetireResultView, SetNetworkInput, TenantNetworkView, problem::Problem,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use utoipa::{
    IntoParams, Modify, OpenApi, ToSchema,
    openapi::security::{Http, HttpAuthScheme, SecurityScheme},
};

type Files = BTreeMap<String, String>;

#[derive(ToSchema)]
#[serde(deny_unknown_fields)]
struct Package {
    files: Files,
}

#[derive(ToSchema)]
#[serde(rename_all = "camelCase")]
struct NodeStats {
    active_executions: u32,
    running_instances: u32,
    preparing_instances: u32,
}

#[derive(ToSchema)]
#[serde(rename_all = "camelCase")]
struct NodeStatusView {
    node_id: String,
    draining: bool,
    stats: NodeStats,
}

#[derive(ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct InputArtifact {
    artifact_id: String,
    version: u64,
    mount_name: String,
    sha256: String,
    #[serde(default)]
    size_bytes: Option<u64>,
    #[serde(default)]
    media_type: Option<String>,
    download_url: String,
    #[serde(default)]
    headers: BTreeMap<String, String>,
}

#[derive(ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PresignedUpload {
    file_name: String,
    object_key: String,
    upload_url: String,
    #[serde(default)]
    headers: BTreeMap<String, String>,
}

#[derive(ToSchema)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
enum ArtifactUploadTarget {
    PresignedPut {
        files: Vec<PresignedUpload>,
    },
    HttpPut {
        endpoint: String,
        #[serde(default, rename = "objectPrefix")]
        object_prefix: Option<String>,
        #[serde(default)]
        headers: BTreeMap<String, String>,
    },
}

#[derive(ToSchema)]
#[serde(rename_all = "camelCase")]
struct PublishedArtifact {
    original_name: String,
    object_key: String,
    sha256: String,
    media_type: String,
    size_bytes: u64,
    producer_run_id: String,
}

#[derive(ToSchema)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
enum ProfileSource {
    HttpGet {
        url: String,
        #[serde(default)]
        sha256: Option<String>,
        #[serde(default)]
        headers: BTreeMap<String, String>,
        #[serde(default, rename = "fileName")]
        file_name: Option<String>,
    },
    InlineFiles {
        files: BTreeMap<String, String>,
    },
}

#[derive(ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProfileMountInput {
    name: String,
    #[serde(default)]
    read_only: bool,
    source: ProfileSource,
}

#[derive(ToSchema)]
#[serde(rename_all = "camelCase")]
struct MountedProfileView {
    name: String,
    mount_path: String,
    read_only: bool,
    mounted_at: i64,
}

#[derive(ToSchema)]
#[serde(rename_all = "camelCase")]
struct MountedProfileListView {
    profiles: Vec<MountedProfileView>,
}

#[derive(ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Limits {
    cpu_percent: u32,
    memory_bytes: i64,
    tasks_max: u32,
}

#[derive(ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Quota {
    max_instances: u32,
    max_cpu_percent: u32,
    max_memory_bytes: i64,
}

#[derive(ToSchema)]
#[serde(rename_all = "camelCase")]
struct InstanceAllocationView {
    instance_id: String,
    container_name: String,
    state: String,
    cpu_percent: u32,
    memory_bytes: i64,
    tasks_max: u32,
    changing: i64,
}

#[derive(ToSchema)]
#[serde(rename_all = "camelCase")]
struct TenantResourcesView {
    tenant_id: String,
    quota: Quota,
    used_instances: u32,
    used_cpu_percent: i64,
    used_memory_bytes: i64,
    instances: Vec<InstanceAllocationView>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
enum OutboxQueue {
    Run,
}

#[derive(Deserialize, IntoParams)]
#[serde(rename_all = "camelCase")]
struct OutboxListQuery {
    queue: Option<OutboxQueue>,
    state: Option<String>,
    limit: Option<usize>,
}

#[derive(ToSchema)]
#[serde(rename_all = "camelCase")]
struct OutboxEventView {
    queue: OutboxQueue,
    event_id: String,
    event_type: String,
    tenant_id: String,
    target_id: String,
    delivery_state: String,
    attempts: u32,
    next_attempt_at: i64,
    last_error: Option<String>,
    created_at: i64,
    delivered_at: Option<i64>,
}

#[derive(ToSchema)]
#[serde(rename_all = "camelCase")]
struct OutboxListView {
    events: Vec<OutboxEventView>,
}

#[derive(ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct EnvironmentInput {
    run_id: String,
    tenant_id: String,
    user_id: String,
    revision_id: String,
    package: Package,
    ttl_seconds: i64,
    #[serde(default)]
    limits: Option<Limits>,
    #[serde(default)]
    inputs: Vec<InputArtifact>,
    #[serde(default)]
    profiles: Vec<ProfileMountInput>,
}

#[derive(ToSchema)]
#[serde(rename_all = "camelCase")]
struct EnvironmentLease {
    run_id: String,
    instance_id: String,
    container_name: String,
    driver: String,
    expires_at: i64,
    /// One-time delivery. Never place this in a model prompt or guest.
    stdio_token: String,
    work_dir: String,
    artifact_dir: String,
    input_dir: String,
    profile_dir: String,
    stdio_mcp: Vec<String>,
    mounted_profiles: Vec<MountedProfileView>,
}

#[derive(ToSchema)]
#[serde(rename_all = "camelCase")]
struct EnvironmentStatus {
    run_id: String,
    instance_id: String,
    state: String,
    outcome: Option<String>,
    deadline: i64,
    artifacts: Vec<PublishedArtifact>,
}

#[derive(ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CompleteEnvironmentInput {
    #[serde(default)]
    output_upload: Option<ArtifactUploadTarget>,
}

#[derive(ToSchema)]
#[serde(rename_all = "camelCase")]
struct CompleteEnvironmentResult {
    run_id: String,
    outcome: String,
    artifacts: Vec<PublishedArtifact>,
}

#[derive(ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CredentialAction {
    grant_id: String,
    action: Action,
}

#[derive(ToSchema)]
#[serde(rename_all = "snake_case")]
enum Action {
    BrowserFill,
    BrowserSession,
    CliOperation,
}

struct SecurityAddon;

impl Modify for SecurityAddon {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        let components = openapi.components.get_or_insert_with(Default::default);
        components.add_security_scheme(
            "node_bearer",
            SecurityScheme::Http(
                Http::builder()
                    .scheme(HttpAuthScheme::Bearer)
                    .description(Some("Shared service-to-node bearer token"))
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

#[utoipa::path(
    post,
    path = "/internal/v1/environments",
    tag = "environment",
    security(("node_bearer" = [])),
    request_body = EnvironmentInput,
    responses((status = 201, body = EnvironmentLease), (status = 409, body = Problem), (status = 422, body = Problem))
)]
fn create_environment() {}

#[utoipa::path(
    get,
    path = "/internal/v1/environments/{runId}",
    tag = "environment",
    security(("node_bearer" = [])),
    params(("runId" = String, Path)),
    responses((status = 200, body = EnvironmentStatus))
)]
fn environment_status() {}

#[utoipa::path(
    delete,
    path = "/internal/v1/environments/{runId}",
    tag = "environment",
    security(("node_bearer" = [])),
    params(("runId" = String, Path)),
    responses((status = 204, description = "Cancel lease and schedule destruction without uploading artifacts"))
)]
fn cancel_environment() {}

#[utoipa::path(
    post,
    path = "/internal/v1/environments/{runId}/complete",
    tag = "environment",
    security(("node_bearer" = [])),
    params(("runId" = String, Path)),
    request_body = CompleteEnvironmentInput,
    responses(
        (status = 200, body = CompleteEnvironmentResult),
        (status = 409, body = Problem),
        (status = 422, body = Problem)
    )
)]
fn complete_environment() {}

#[utoipa::path(
    get,
    path = "/internal/v1/environments/{runId}/profiles",
    tag = "profiles",
    security(("node_bearer" = [])),
    params(("runId" = String, Path)),
    responses((status = 200, body = MountedProfileListView), (status = 409, body = Problem))
)]
fn list_profiles() {}

#[utoipa::path(
    put,
    path = "/internal/v1/environments/{runId}/profiles/{name}",
    tag = "profiles",
    security(("node_bearer" = [])),
    params(("runId" = String, Path), ("name" = String, Path)),
    request_body = ProfileMountInput,
    responses((status = 200, body = MountedProfileView), (status = 409, body = Problem), (status = 422, body = Problem))
)]
fn mount_profile() {}

#[utoipa::path(
    delete,
    path = "/internal/v1/environments/{runId}/profiles/{name}",
    tag = "profiles",
    security(("node_bearer" = [])),
    params(("runId" = String, Path), ("name" = String, Path)),
    responses((status = 204, description = "Profile unmounted and wiped from ephemeral memory"), (status = 409, body = Problem))
)]
fn unmount_profile() {}

#[utoipa::path(
    post,
    path = "/internal/v1/environments/{runId}/credential-actions",
    tag = "environment",
    security(("node_bearer" = [])),
    params(("runId" = String, Path)),
    request_body = CredentialAction,
    responses((status = 204, description = "Isolated broker acknowledged"), (status = 403, body = Problem), (status = 503, body = Problem))
)]
fn credential_action() {}

#[utoipa::path(
    get,
    path = "/internal/v1/environments/{runId}/stdio/{tool}",
    tag = "environment",
    security(("stdio_bearer" = [])),
    params(("runId" = String, Path), ("tool" = String, Path)),
    responses((status = 101, description = "WebSocket: binary stdin, text eof or JSON control frame. Output binary tagged 1=stdout or 2=stderr. Final text JSON exitCode."), (status = 401, body = Problem))
)]
fn environment_stdio() {}

#[derive(OpenApi)]
#[openapi(
    info(title = "Agentcluster Stateless Execution Node API", version = "0.3.0"),
    modifiers(&SecurityAddon),
    paths(
        healthz,
        get_node,
        set_drain,
        get_network,
        put_network,
        delete_network,
        get_resources,
        put_quota,
        resize_instance,
        retire_instances,
        list_outbox,
        replay_outbox_event,
        dispose_outbox_event,
        create_environment,
        environment_status,
        cancel_environment,
        complete_environment,
        list_profiles,
        mount_profile,
        unmount_profile,
        credential_action,
        environment_stdio
    ),
    components(schemas(
        Problem,
        NodeStats,
        NodeStatusView,
        DrainInput,
        SetNetworkInput,
        TenantNetworkView,
        Limits,
        Quota,
        TenantResourcesView,
        Package,
        RetireInput,
        RetireResultView,
        InputArtifact,
        PresignedUpload,
        ArtifactUploadTarget,
        PublishedArtifact,
        ProfileSource,
        ProfileMountInput,
        MountedProfileView,
        MountedProfileListView,
        OutboxQueue,
        OutboxEventView,
        OutboxListView,
        EnvironmentInput,
        EnvironmentLease,
        EnvironmentStatus,
        CompleteEnvironmentInput,
        CompleteEnvironmentResult,
        CredentialAction,
        Action
    ))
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
