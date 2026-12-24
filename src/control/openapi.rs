//! ADR 0012: Generated OpenAPI 3.1 contract for Agentcluster Control Plane API v1.
#![allow(dead_code)]

use super::api_v1::{
    AcceptanceResponse, CreateInstallationInput, EventSeqResponse, InstallationView, MeNetworkView,
    MeResourcesView, ProjectInput, ProjectView, PublicBlueprintView, ReservedPortView,
    UserInstanceView,
};
use agentcluster::{
    account::{
        AuditLogEntry, ConfirmDeleteInput, CreateUserInput, MeView, PatchUserInput, RolesPayload,
        UserView,
    },
    deployment::{Deployment, Edit, Overrides},
    gateway_store::UsageSummary,
    installations::Upgrade,
    problem::{FieldError, Problem},
    resources::Quota,
    tasks::{
        AcceptanceInput, ArtifactRef, CreateTaskInput, HelpRequestInput, Page, RunEventInput,
        RunView, SubmitResultInput, TaskEventView, TaskResultView, TaskView,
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
            "bearer_jwt",
            SecurityScheme::Http(
                Http::builder()
                    .scheme(HttpAuthScheme::Bearer)
                    .bearer_format("JWT")
                    .description(Some("Short-lived internal access token (TTL <= 5 min)"))
                    .build(),
            ),
        );
        components.add_security_scheme(
            "run_credential",
            SecurityScheme::Http(
                Http::builder()
                    .scheme(HttpAuthScheme::Bearer)
                    .description(Some("Run-scoped bearer credential for /agent/v1/**"))
                    .build(),
            ),
        );
    }
}

#[utoipa::path(
    get,
    path = "/api/v1/me",
    tag = "me",
    security(("bearer_jwt" = [])),
    responses(
        (status = 200, description = "Current authenticated user", body = MeView),
        (status = 401, description = "Unauthenticated", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "User suspended or forbidden", body = Problem, content_type = "application/problem+json")
    )
)]
fn get_me() {}

#[utoipa::path(
    delete,
    path = "/api/v1/me",
    tag = "me",
    security(("bearer_jwt" = [])),
    request_body = ConfirmDeleteInput,
    responses(
        (status = 202, description = "Account deletion accepted; workspace purge scheduled", body = UserView),
        (status = 401, description = "Reauthentication required", body = Problem, content_type = "application/problem+json"),
        (status = 409, description = "Cannot delete last platform admin", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "Confirmation handle mismatch", body = Problem, content_type = "application/problem+json")
    )
)]
fn delete_me() {}

#[utoipa::path(
    get,
    path = "/api/v1/me/projects",
    tag = "me",
    security(("bearer_jwt" = [])),
    responses((status = 200, description = "List projects in personal tenant", body = Vec<ProjectView>))
)]
fn me_list_projects() {}

#[utoipa::path(
    post,
    path = "/api/v1/me/projects",
    tag = "me",
    security(("bearer_jwt" = [])),
    request_body = ProjectInput,
    responses(
        (status = 201, description = "Project created", body = ProjectView),
        (status = 422, description = "Validation failed", body = Problem, content_type = "application/problem+json")
    )
)]
fn me_create_project() {}

#[utoipa::path(
    get,
    path = "/api/v1/me/projects/{projectId}",
    tag = "me",
    security(("bearer_jwt" = [])),
    params(("projectId" = i64, Path, description = "Project ID")),
    responses(
        (status = 200, description = "Project detail", body = ProjectView),
        (status = 404, description = "Not found", body = Problem, content_type = "application/problem+json")
    )
)]
fn me_get_project() {}

#[utoipa::path(
    patch,
    path = "/api/v1/me/projects/{projectId}",
    tag = "me",
    security(("bearer_jwt" = [])),
    params(("projectId" = i64, Path, description = "Project ID")),
    request_body = ProjectInput,
    responses(
        (status = 200, description = "Project renamed", body = ProjectView),
        (status = 404, description = "Not found", body = Problem, content_type = "application/problem+json")
    )
)]
fn me_patch_project() {}

#[utoipa::path(
    get,
    path = "/api/v1/me/blueprints",
    tag = "me",
    security(("bearer_jwt" = [])),
    responses((status = 200, description = "Read-only blueprint catalog (no nixSource)", body = Vec<PublicBlueprintView>))
)]
fn me_list_blueprints() {}

#[utoipa::path(
    get,
    path = "/api/v1/me/installations",
    tag = "me",
    security(("bearer_jwt" = [])),
    responses((status = 200, description = "List active installations", body = Vec<InstallationView>))
)]
fn me_list_installations() {}

#[utoipa::path(
    post,
    path = "/api/v1/me/installations",
    tag = "me",
    security(("bearer_jwt" = [])),
    params(("Idempotency-Key" = Option<String>, Header, description = "Optional idempotency key (max 128 chars)")),
    request_body = CreateInstallationInput,
    responses(
        (status = 201, description = "Installation created", body = InstallationView),
        (status = 422, description = "Validation failed or idempotency key reused", body = Problem, content_type = "application/problem+json")
    )
)]
fn me_create_installation() {}

#[utoipa::path(
    get,
    path = "/api/v1/me/installations/{installationId}",
    tag = "me",
    security(("bearer_jwt" = [])),
    params(("installationId" = String, Path, description = "Installation ID")),
    responses(
        (status = 200, description = "Installation detail", body = InstallationView),
        (status = 404, description = "Not found", body = Problem, content_type = "application/problem+json")
    )
)]
fn me_get_installation() {}

#[utoipa::path(
    delete,
    path = "/api/v1/me/installations/{installationId}",
    tag = "me",
    security(("bearer_jwt" = [])),
    params(("installationId" = String, Path, description = "Installation ID")),
    responses(
        (status = 204, description = "Installation removed"),
        (status = 409, description = "Has unmounted instances", body = Problem, content_type = "application/problem+json")
    )
)]
fn me_delete_installation() {}

#[utoipa::path(
    post,
    path = "/api/v1/me/installations/{installationId}/upgrade",
    tag = "me",
    security(("bearer_jwt" = [])),
    params(("installationId" = String, Path, description = "Installation ID")),
    request_body = Upgrade,
    responses(
        (status = 204, description = "Installation upgraded"),
        (status = 409, description = "Stale revision or conflict", body = Problem, content_type = "application/problem+json")
    )
)]
fn me_upgrade_installation() {}

#[utoipa::path(
    get,
    path = "/api/v1/me/installations/{installationId}/settings",
    tag = "me",
    security(("bearer_jwt" = [])),
    params(("installationId" = String, Path, description = "Installation ID")),
    responses((status = 200, description = "Effective deployment settings", body = Deployment))
)]
fn me_get_settings() {}

#[utoipa::path(
    put,
    path = "/api/v1/me/installations/{installationId}/settings",
    tag = "me",
    security(("bearer_jwt" = [])),
    params(("installationId" = String, Path, description = "Installation ID")),
    request_body = Edit,
    responses(
        (status = 200, description = "Updated deployment settings", body = Deployment),
        (status = 409, description = "Stale revision", body = Problem, content_type = "application/problem+json")
    )
)]
fn me_put_settings() {}

#[utoipa::path(
    get,
    path = "/api/v1/me/tasks",
    tag = "me",
    security(("bearer_jwt" = [])),
    params(
        ("projectId" = Option<i64>, Query, description = "Filter by project ID"),
        ("state" = Option<String>, Query, description = "Filter by task state"),
        ("installationId" = Option<String>, Query, description = "Filter by installation ID"),
        ("cursor" = Option<String>, Query, description = "Opaque pagination cursor"),
        ("limit" = Option<i64>, Query, description = "Page size (default 50, max 200)")
    ),
    responses((status = 200, description = "Paginated tasks", body = Page<TaskView>))
)]
fn me_list_tasks() {}

#[utoipa::path(
    post,
    path = "/api/v1/me/tasks",
    tag = "me",
    security(("bearer_jwt" = [])),
    params(("Idempotency-Key" = Option<String>, Header, description = "Optional idempotency key (max 128 chars)")),
    request_body = CreateTaskInput,
    responses(
        (status = 202, description = "Task accepted and queued", body = TaskView, headers(
            ("Location" = String, description = "Task resource URI"),
            ("ETag" = String, description = "Task version for If-Match")
        )),
        (status = 404, description = "Project or installation not found", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "Validation error, dependency cycle, or idempotency key reused", body = Problem, content_type = "application/problem+json")
    )
)]
fn me_create_task() {}

#[utoipa::path(
    get,
    path = "/api/v1/me/tasks/{taskId}",
    tag = "me",
    security(("bearer_jwt" = [])),
    params(("taskId" = String, Path, description = "Task ID")),
    responses(
        (status = 200, description = "Task detail", body = TaskView, headers(("ETag" = String, description = "Task version"))),
        (status = 404, description = "Not found", body = Problem, content_type = "application/problem+json")
    )
)]
fn me_get_task() {}

#[utoipa::path(
    post,
    path = "/api/v1/me/tasks/{taskId}/cancel",
    tag = "me",
    security(("bearer_jwt" = [])),
    params(
        ("taskId" = String, Path, description = "Task ID"),
        ("If-Match" = Option<String>, Header, description = "Expected ETag version")
    ),
    responses(
        (status = 202, description = "Task cancelled or cancellation requested", body = TaskView),
        (status = 409, description = "Task already delivered", body = Problem, content_type = "application/problem+json"),
        (status = 412, description = "ETag mismatch", body = Problem, content_type = "application/problem+json")
    )
)]
fn me_cancel_task() {}

#[utoipa::path(
    post,
    path = "/api/v1/me/tasks/{taskId}/retry",
    tag = "me",
    security(("bearer_jwt" = [])),
    params(
        ("taskId" = String, Path, description = "Task ID"),
        ("If-Match" = Option<String>, Header, description = "Expected ETag version")
    ),
    responses(
        (status = 202, description = "Task re-queued", body = TaskView),
        (status = 409, description = "Task state does not allow retry", body = Problem, content_type = "application/problem+json"),
        (status = 412, description = "ETag mismatch", body = Problem, content_type = "application/problem+json")
    )
)]
fn me_retry_task() {}

#[utoipa::path(
    post,
    path = "/api/v1/me/tasks/{taskId}/acceptance",
    tag = "me",
    security(("bearer_jwt" = [])),
    params(("taskId" = String, Path, description = "Task ID")),
    request_body = AcceptanceInput,
    responses(
        (status = 200, description = "Acceptance decision recorded", body = AcceptanceResponse),
        (status = 409, description = "Task not delivered", body = Problem, content_type = "application/problem+json")
    )
)]
fn me_accept_task() {}

#[utoipa::path(
    get,
    path = "/api/v1/me/tasks/{taskId}/runs",
    tag = "me",
    security(("bearer_jwt" = [])),
    params(("taskId" = String, Path, description = "Task ID")),
    responses((status = 200, description = "Run history for task", body = Vec<RunView>))
)]
fn me_list_task_runs() {}

#[utoipa::path(
    get,
    path = "/api/v1/me/tasks/{taskId}/events",
    tag = "me",
    security(("bearer_jwt" = [])),
    params(
        ("taskId" = String, Path, description = "Task ID"),
        ("after" = Option<i64>, Query, description = "Return events with seq > after"),
        ("limit" = Option<i64>, Query, description = "Max events (default 100, max 200)"),
        ("Last-Event-ID" = Option<String>, Header, description = "SSE resume sequence")
    ),
    responses(
        (status = 200, description = "Task timeline events (JSON or text/event-stream)", body = Vec<TaskEventView>)
    )
)]
fn me_list_task_events() {}

#[utoipa::path(
    get,
    path = "/api/v1/me/runs/{runId}",
    tag = "me",
    security(("bearer_jwt" = [])),
    params(("runId" = String, Path, description = "Run ID")),
    responses(
        (status = 200, description = "Run status (no host details)", body = RunView),
        (status = 404, description = "Not found", body = Problem, content_type = "application/problem+json")
    )
)]
fn me_get_run() {}

#[utoipa::path(
    get,
    path = "/api/v1/me/runs/{runId}/result",
    tag = "me",
    security(("bearer_jwt" = [])),
    params(("runId" = String, Path, description = "Run ID")),
    responses(
        (status = 200, description = "Submitted Run result", body = TaskResultView),
        (status = 404, description = "Not found", body = Problem, content_type = "application/problem+json")
    )
)]
fn me_get_run_result() {}

#[utoipa::path(
    get,
    path = "/api/v1/me/usage/summary",
    tag = "me",
    security(("bearer_jwt" = [])),
    responses((status = 200, description = "Personal LLM usage summary", body = UsageSummary))
)]
fn me_usage_summary() {}

#[utoipa::path(
    get,
    path = "/api/v1/me/resources",
    tag = "me",
    security(("bearer_jwt" = [])),
    responses((status = 200, description = "Personal quota and allocated resources", body = MeResourcesView))
)]
fn me_get_resources() {}

#[utoipa::path(
    get,
    path = "/api/v1/me/network",
    tag = "me",
    security(("bearer_jwt" = [])),
    responses((status = 200, description = "Personal CIDR and reserved ports", body = MeNetworkView))
)]
fn me_get_network() {}

// --- Admin plane ---

#[utoipa::path(
    get,
    path = "/api/v1/admin/users",
    tag = "admin",
    security(("bearer_jwt" = [])),
    params(("handle" = Option<String>, Query, description = "Filter by exact handle")),
    responses((status = 200, description = "List users", body = Vec<UserView>))
)]
fn admin_list_users() {}

#[utoipa::path(
    post,
    path = "/api/v1/admin/users",
    tag = "admin",
    security(("bearer_jwt" = [])),
    request_body = CreateUserInput,
    responses(
        (status = 201, description = "User created with personal tenant and workspace", body = UserView),
        (status = 409, description = "Handle already taken", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "Validation failed", body = Problem, content_type = "application/problem+json")
    )
)]
fn admin_create_user() {}

#[utoipa::path(
    get,
    path = "/api/v1/admin/users/{userId}",
    tag = "admin",
    security(("bearer_jwt" = [])),
    params(("userId" = String, Path, description = "User ID")),
    responses(
        (status = 200, description = "User detail including purgeState", body = UserView),
        (status = 404, description = "Not found", body = Problem, content_type = "application/problem+json")
    )
)]
fn admin_get_user() {}

#[utoipa::path(
    patch,
    path = "/api/v1/admin/users/{userId}",
    tag = "admin",
    security(("bearer_jwt" = [])),
    params(("userId" = String, Path, description = "User ID")),
    request_body = PatchUserInput,
    responses((status = 200, description = "User updated", body = UserView))
)]
fn admin_patch_user() {}

#[utoipa::path(
    delete,
    path = "/api/v1/admin/users/{userId}",
    tag = "admin",
    security(("bearer_jwt" = [])),
    params(("userId" = String, Path, description = "User ID")),
    request_body = ConfirmDeleteInput,
    responses(
        (status = 202, description = "Deletion accepted; workspace purge scheduled", body = UserView),
        (status = 409, description = "Cannot delete last platform admin", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "Confirmation handle mismatch", body = Problem, content_type = "application/problem+json")
    )
)]
fn admin_delete_user() {}

#[utoipa::path(
    post,
    path = "/api/v1/admin/users/{userId}/suspend",
    tag = "admin",
    security(("bearer_jwt" = [])),
    params(("userId" = String, Path, description = "User ID")),
    responses((status = 200, description = "User suspended", body = UserView))
)]
fn admin_suspend_user() {}

#[utoipa::path(
    post,
    path = "/api/v1/admin/users/{userId}/restore",
    tag = "admin",
    security(("bearer_jwt" = [])),
    params(("userId" = String, Path, description = "User ID")),
    responses((status = 200, description = "User restored", body = UserView))
)]
fn admin_restore_user() {}

#[utoipa::path(
    get,
    path = "/api/v1/admin/users/{userId}/roles",
    tag = "admin",
    security(("bearer_jwt" = [])),
    params(("userId" = String, Path, description = "User ID")),
    responses((status = 200, description = "Platform roles", body = RolesPayload))
)]
fn admin_get_roles() {}

#[utoipa::path(
    put,
    path = "/api/v1/admin/users/{userId}/roles",
    tag = "admin",
    security(("bearer_jwt" = [])),
    params(("userId" = String, Path, description = "User ID")),
    request_body = RolesPayload,
    responses(
        (status = 200, description = "Platform roles updated", body = RolesPayload),
        (status = 409, description = "Cannot remove last platform admin", body = Problem, content_type = "application/problem+json")
    )
)]
fn admin_put_roles() {}

#[utoipa::path(
    get,
    path = "/api/v1/admin/users/{userId}/tasks",
    tag = "admin",
    security(("bearer_jwt" = [])),
    params(("userId" = String, Path, description = "User ID")),
    responses((status = 200, description = "User tasks", body = Page<TaskView>))
)]
fn admin_list_user_tasks() {}

#[utoipa::path(
    get,
    path = "/api/v1/admin/users/{userId}/instances",
    tag = "admin",
    security(("bearer_jwt" = [])),
    params(("userId" = String, Path, description = "User ID")),
    responses((status = 200, description = "User instances", body = Vec<UserInstanceView>))
)]
fn admin_list_user_instances() {}

#[utoipa::path(
    get,
    path = "/api/v1/admin/runs",
    tag = "admin",
    security(("bearer_jwt" = [])),
    params(
        ("userId" = Option<String>, Query, description = "Filter by user ID"),
        ("state" = Option<String>, Query, description = "Filter by run state"),
        ("installationId" = Option<String>, Query, description = "Filter by installation ID"),
        ("limit" = Option<i64>, Query, description = "Max rows (default 50, max 200)")
    ),
    responses((status = 200, description = "List runs", body = Vec<RunView>))
)]
fn admin_list_runs() {}

#[utoipa::path(
    get,
    path = "/api/v1/admin/runs/{runId}",
    tag = "admin",
    security(("bearer_jwt" = [])),
    params(("runId" = String, Path, description = "Run ID")),
    responses((status = 200, description = "Run detail including host container name", body = RunView))
)]
fn admin_get_run() {}

#[utoipa::path(
    post,
    path = "/api/v1/admin/runs/{runId}/cancel",
    tag = "admin",
    security(("bearer_jwt" = [])),
    params(("runId" = String, Path, description = "Run ID")),
    responses((status = 204, description = "Run cancellation requested"))
)]
fn admin_cancel_run() {}

#[utoipa::path(
    get,
    path = "/api/v1/admin/audit-log",
    tag = "admin",
    security(("bearer_jwt" = [])),
    params(("limit" = Option<i64>, Query, description = "Max entries (default 50, max 200)")),
    responses((status = 200, description = "Audit log entries", body = Vec<AuditLogEntry>))
)]
fn admin_audit_log() {}

// --- Agent execution plane ---

#[utoipa::path(
    post,
    path = "/agent/v1/runs/{runId}/result",
    tag = "agent",
    security(("run_credential" = [])),
    params(("runId" = String, Path, description = "Run ID matching credential")),
    request_body = SubmitResultInput,
    responses(
        (status = 200, description = "Result accepted", body = TaskResultView),
        (status = 403, description = "Credential belongs to another Run", body = Problem, content_type = "application/problem+json"),
        (status = 409, description = "Stale Run generation or already submitted", body = Problem, content_type = "application/problem+json")
    )
)]
fn agent_submit_result() {}

#[utoipa::path(
    post,
    path = "/agent/v1/runs/{runId}/events",
    tag = "agent",
    security(("run_credential" = [])),
    params(("runId" = String, Path, description = "Run ID matching credential")),
    request_body = RunEventInput,
    responses(
        (status = 201, description = "Event appended", body = EventSeqResponse),
        (status = 403, description = "Credential belongs to another Run", body = Problem, content_type = "application/problem+json")
    )
)]
fn agent_submit_event() {}

#[utoipa::path(
    post,
    path = "/agent/v1/runs/{runId}/help-requests",
    tag = "agent",
    security(("run_credential" = [])),
    params(("runId" = String, Path, description = "Run ID matching credential")),
    request_body = HelpRequestInput,
    responses(
        (status = 202, description = "Help request recorded; task blocked", body = EventSeqResponse),
        (status = 403, description = "Credential belongs to another Run", body = Problem, content_type = "application/problem+json")
    )
)]
fn agent_submit_help() {}

#[derive(OpenApi)]
#[openapi(
    info(
        title = "Agentcluster Control Plane API",
        version = "1.0.0",
        description = "Control plane API v1 implementing ADR 0010 (identity), ADR 0011 (task model & async dispatch), and ADR 0012 (API contract)."
    ),
    modifiers(&SecurityAddon),
    tags(
        (name = "me", description = "Authenticated user plane (/api/v1/me/**)"),
        (name = "admin", description = "Platform administration plane (/api/v1/admin/**)"),
        (name = "agent", description = "Run execution plane (/agent/v1/**)")
    ),
    paths(
        get_me,
        delete_me,
        me_list_projects,
        me_create_project,
        me_get_project,
        me_patch_project,
        me_list_blueprints,
        me_list_installations,
        me_create_installation,
        me_get_installation,
        me_delete_installation,
        me_upgrade_installation,
        me_get_settings,
        me_put_settings,
        me_list_tasks,
        me_create_task,
        me_get_task,
        me_cancel_task,
        me_retry_task,
        me_accept_task,
        me_list_task_runs,
        me_list_task_events,
        me_get_run,
        me_get_run_result,
        me_usage_summary,
        me_get_resources,
        me_get_network,
        admin_list_users,
        admin_create_user,
        admin_get_user,
        admin_patch_user,
        admin_delete_user,
        admin_suspend_user,
        admin_restore_user,
        admin_get_roles,
        admin_put_roles,
        admin_list_user_tasks,
        admin_list_user_instances,
        admin_list_runs,
        admin_get_run,
        admin_cancel_run,
        admin_audit_log,
        agent_submit_result,
        agent_submit_event,
        agent_submit_help,
    ),
    components(schemas(
        Problem,
        FieldError,
        MeView,
        UserView,
        CreateUserInput,
        PatchUserInput,
        ConfirmDeleteInput,
        RolesPayload,
        AuditLogEntry,
        ProjectView,
        ProjectInput,
        PublicBlueprintView,
        InstallationView,
        CreateInstallationInput,
        Upgrade,
        Overrides,
        Edit,
        Deployment,
        ArtifactRef,
        CreateTaskInput,
        TaskView,
        Page<TaskView>,
        TaskEventView,
        RunView,
        TaskResultView,
        AcceptanceInput,
        AcceptanceResponse,
        SubmitResultInput,
        RunEventInput,
        HelpRequestInput,
        EventSeqResponse,
        UsageSummary,
        Quota,
        MeResourcesView,
        ReservedPortView,
        MeNetworkView,
        UserInstanceView,
    ))
)]
pub struct ApiDoc;

pub fn json() -> String {
    serde_json::to_string_pretty(&ApiDoc::openapi()).expect("serialize OpenAPI JSON")
}
