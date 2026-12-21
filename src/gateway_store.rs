use crate::api_config;
use diesel::{
    Connection, RunQueryDsl, SqliteConnection, connection::SimpleConnection, sql_query,
    sql_types::Text,
};
use serde::Serialize;
use std::{error::Error, path::Path};

diesel::table! {
    gateway_agents (id) {
        id -> Text,
        display_name -> Text,
        registered_at -> Text,
        disabled_at -> Nullable<Text>,
    }
}

diesel::table! {
    provider_profiles (id) {
        id -> Text,
        protocol -> Text,
        api_config_id -> Text,
        status -> Text,
        concurrency_limit -> Integer,
        priority -> Integer,
        config_revision -> Integer,
        created_at -> Text,
        updated_at -> Text,
        display_name -> Text,
    }
}

diesel::table! {
    model_routes (id) {
        id -> Text,
        protocol -> Text,
        requested_model -> Text,
        provider_profile_id -> Text,
        actual_model -> Text,
        priority -> Integer,
        enabled -> Integer,
    }
}

diesel::table! {
    llm_requests (request_id) {
        request_id -> Text,
        agent_id -> Text,
        supplied_agent_id -> Nullable<Text>,
        instance_id -> Nullable<Text>,
        run_id -> Nullable<Text>,
        task_id -> Nullable<Text>,
        client_request_id -> Nullable<Text>,
        protocol -> Text,
        requested_model -> Text,
        route_id -> Nullable<Text>,
        status -> Text,
        started_at -> Text,
        ended_at -> Nullable<Text>,
        http_status -> Nullable<Integer>,
        error_category -> Nullable<Text>,
    }
}

diesel::table! {
    llm_attempts (attempt_id) {
        attempt_id -> Text,
        request_id -> Text,
        attempt_no -> Integer,
        provider_profile_id -> Nullable<Text>,
        provider_config_revision -> Nullable<Integer>,
        actual_model -> Text,
        upstream_request_id -> Nullable<Text>,
        status -> Text,
        started_at -> Text,
        first_byte_at -> Nullable<Text>,
        ended_at -> Nullable<Text>,
        downstream_committed -> Integer,
        protocol_complete -> Integer,
        usage_source -> Text,
        usage_completeness -> Text,
        input_tokens -> Nullable<BigInt>,
        input_uncached_tokens -> Nullable<BigInt>,
        cache_read_tokens -> Nullable<BigInt>,
        cache_write_tokens -> Nullable<BigInt>,
        output_tokens -> Nullable<BigInt>,
        reasoning_tokens -> Nullable<BigInt>,
        raw_usage_json -> Nullable<Text>,
        cost_micro_usd -> Nullable<BigInt>,
        cost_completeness -> Text,
        price_version -> Nullable<Text>,
        error_category -> Nullable<Text>,
        first_byte_ms -> Nullable<Integer>,
        duration_ms -> Nullable<Integer>,
    }
}

#[derive(diesel::QueryableByName)]
struct MigrationVersion {
    #[diesel(sql_type = Text)]
    version: String,
}

#[derive(diesel::Insertable)]
#[diesel(table_name = llm_requests)]
pub struct NewRequest<'a> {
    pub request_id: &'a str,
    pub agent_id: &'a str,
    pub supplied_agent_id: Option<&'a str>,
    pub instance_id: Option<&'a str>,
    pub task_id: Option<&'a str>,
    pub run_id: Option<&'a str>,
    pub client_request_id: Option<&'a str>,
    pub protocol: &'a str,
    pub requested_model: &'a str,
    pub status: &'a str,
}

#[derive(diesel::Insertable)]
#[diesel(table_name = llm_attempts)]
pub struct NewAttempt<'a> {
    pub attempt_id: &'a str,
    pub request_id: &'a str,
    pub attempt_no: i32,
    pub provider_profile_id: Option<&'a str>,
    pub provider_config_revision: Option<i32>,
    pub actual_model: &'a str,
    pub status: &'a str,
}

pub struct GatewayStore {
    pub(crate) db: SqliteConnection,
}

pub struct ExchangeStart<'a> {
    pub agent_id: &'a str,
    pub instance_id: Option<&'a str>,
    pub run_id: Option<&'a str>,
    pub task_id: Option<&'a str>,
    pub client_request_id: Option<&'a str>,
    pub requested_model: &'a str,
    pub provider_profile_id: Option<&'a str>,
    pub provider_config_revision: Option<i32>,
}

pub struct ExchangeOutcome {
    pub request_status: &'static str,
    pub attempt_status: &'static str,
    pub http_status: Option<i32>,
    pub protocol_complete: bool,
    pub downstream_committed: bool,
    pub first_byte_ms: Option<i32>,
    pub duration_ms: i32,
    pub input_tokens: Option<i64>,
    pub input_uncached_tokens: Option<i64>,
    pub cache_read_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
    pub reasoning_tokens: Option<i64>,
    pub raw_usage_json: Option<String>,
    pub error_category: Option<&'static str>,
}

#[derive(diesel::QueryableByName)]
struct GeneratedId {
    #[diesel(sql_type = Text)]
    id: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageSummary {
    pub request_count: i64,
    pub attempt_count: i64,
    pub pending_attempts: i64,
    pub unknown_usage_attempts: i64,
    pub partial_usage_attempts: i64,
    pub input_tokens_known: i64,
    pub output_tokens_known: i64,
    pub cache_read_tokens_known: i64,
    pub reasoning_tokens_known: i64,
}

#[derive(diesel::QueryableByName)]
struct RequestCount {
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    request_count: i64,
}

#[derive(diesel::QueryableByName)]
struct AttemptTotals {
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    attempt_count: i64,
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    pending_attempts: i64,
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    unknown_usage_attempts: i64,
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    partial_usage_attempts: i64,
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    input_tokens_known: i64,
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    output_tokens_known: i64,
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    cache_read_tokens_known: i64,
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    reasoning_tokens_known: i64,
}

impl GatewayStore {
    pub fn open(path: &Path) -> Result<Self, Box<dyn Error>> {
        let mut db = api_config::connect(path)?;
        db.batch_execute("CREATE TABLE IF NOT EXISTS schema_migrations (version TEXT PRIMARY KEY NOT NULL, applied_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')))")?;
        let applied: Vec<MigrationVersion> =
            sql_query("SELECT version FROM schema_migrations").load(&mut db)?;
        for (version, script) in [
            (
                "0001_llm_gateway",
                include_str!("../migrations/0001_llm_gateway.sql"),
            ),
            (
                "0002_source_names",
                include_str!("../migrations/0002_source_names.sql"),
            ),
            (
                "0003_attempt_timing",
                include_str!("../migrations/0003_attempt_timing.sql"),
            ),
            (
                "0004_agent_blueprints",
                include_str!("../migrations/0004_agent_blueprints.sql"),
            ),
            (
                "0005_agent_credentials",
                include_str!("../migrations/0005_agent_credentials.sql"),
            ),
            (
                "0006_run_scheduling",
                include_str!("../migrations/0006_run_scheduling.sql"),
            ),
            (
                "0007_agent_packages",
                include_str!("../migrations/0007_agent_packages.sql"),
            ),
            (
                "0008_instance_lifecycle",
                include_str!("../migrations/0008_instance_lifecycle.sql"),
            ),
            ("0009_assets", include_str!("../migrations/0009_assets.sql")),
            (
                "0010_credential_delivery",
                include_str!("../migrations/0010_credential_delivery.sql"),
            ),
        ] {
            if !applied.iter().any(|row| row.version == version) {
                db.transaction::<(), diesel::result::Error, _>(|db| {
                    db.batch_execute(script)?;
                    sql_query("INSERT INTO schema_migrations (version) VALUES (?1)")
                        .bind::<Text, _>(version)
                        .execute(db)?;
                    Ok(())
                })?;
            }
        }
        Ok(Self { db })
    }

    pub fn start_request(&mut self, request: &NewRequest<'_>) -> Result<(), diesel::result::Error> {
        diesel::insert_into(llm_requests::table)
            .values(request)
            .execute(&mut self.db)?;
        Ok(())
    }

    pub fn start_attempt(&mut self, attempt: &NewAttempt<'_>) -> Result<(), diesel::result::Error> {
        diesel::insert_into(llm_attempts::table)
            .values(attempt)
            .execute(&mut self.db)?;
        Ok(())
    }

    pub fn start_exchange(
        &mut self,
        input: ExchangeStart<'_>,
    ) -> Result<(String, String), diesel::result::Error> {
        let request_id = sql_query("SELECT lower(hex(randomblob(16))) AS id")
            .get_result::<GeneratedId>(&mut self.db)?
            .id;
        let attempt_id = sql_query("SELECT lower(hex(randomblob(16))) AS id")
            .get_result::<GeneratedId>(&mut self.db)?
            .id;
        self.db.transaction::<(), diesel::result::Error, _>(|db| {
            diesel::insert_into(llm_requests::table)
                .values(NewRequest {
                    request_id: &request_id,
                    agent_id: input.agent_id,
                    supplied_agent_id: Some(input.agent_id),
                    instance_id: input.instance_id,
                    task_id: input.task_id,
                    run_id: input.run_id,
                    client_request_id: input.client_request_id,
                    protocol: "openai-chat",
                    requested_model: input.requested_model,
                    status: "running",
                })
                .execute(db)?;
            diesel::insert_into(llm_attempts::table)
                .values(NewAttempt {
                    attempt_id: &attempt_id,
                    request_id: &request_id,
                    attempt_no: 1,
                    provider_profile_id: input.provider_profile_id,
                    provider_config_revision: input.provider_config_revision,
                    actual_model: input.requested_model,
                    status: "connecting",
                })
                .execute(db)?;
            Ok(())
        })?;
        Ok((request_id, attempt_id))
    }

    pub fn finish_exchange(
        &mut self,
        request_id: &str,
        attempt_id: &str,
        outcome: ExchangeOutcome,
    ) -> Result<(), diesel::result::Error> {
        use diesel::{ExpressionMethods, QueryDsl, dsl::sql, sql_types::Nullable};
        self.db.transaction::<(), diesel::result::Error, _>(|db| {
            diesel::update(llm_attempts::table.filter(llm_attempts::attempt_id.eq(attempt_id)))
                .set((
                    llm_attempts::status.eq(outcome.attempt_status),
                    llm_attempts::ended_at.eq(sql::<Nullable<Text>>(
                        "strftime('%Y-%m-%dT%H:%M:%fZ', 'now')",
                    )),
                    llm_attempts::protocol_complete.eq(if outcome.protocol_complete {
                        1
                    } else {
                        0
                    }),
                    llm_attempts::downstream_committed.eq(if outcome.downstream_committed {
                        1
                    } else {
                        0
                    }),
                    llm_attempts::first_byte_ms.eq(outcome.first_byte_ms),
                    llm_attempts::duration_ms.eq(outcome.duration_ms),
                    llm_attempts::usage_source.eq(
                        if outcome.input_tokens.is_some() || outcome.output_tokens.is_some() {
                            "reported"
                        } else {
                            "unknown"
                        },
                    ),
                    llm_attempts::usage_completeness.eq(
                        if outcome.input_tokens.is_some() || outcome.output_tokens.is_some() {
                            if outcome.input_tokens.is_some()
                                && outcome.output_tokens.is_some()
                                && outcome.protocol_complete
                            {
                                "complete"
                            } else {
                                "partial"
                            }
                        } else {
                            "unknown"
                        },
                    ),
                    llm_attempts::input_tokens.eq(outcome.input_tokens),
                    llm_attempts::input_uncached_tokens.eq(outcome.input_uncached_tokens),
                    llm_attempts::cache_read_tokens.eq(outcome.cache_read_tokens),
                    llm_attempts::output_tokens.eq(outcome.output_tokens),
                    llm_attempts::reasoning_tokens.eq(outcome.reasoning_tokens),
                    llm_attempts::raw_usage_json.eq(outcome.raw_usage_json),
                    llm_attempts::error_category.eq(outcome.error_category),
                ))
                .execute(db)?;
            diesel::update(llm_requests::table.filter(llm_requests::request_id.eq(request_id)))
                .set((
                    llm_requests::status.eq(outcome.request_status),
                    llm_requests::ended_at.eq(sql::<Nullable<Text>>(
                        "strftime('%Y-%m-%dT%H:%M:%fZ', 'now')",
                    )),
                    llm_requests::http_status.eq(outcome.http_status),
                    llm_requests::error_category.eq(outcome.error_category),
                ))
                .execute(db)?;
            Ok(())
        })
    }

    pub fn mark_response(
        &mut self,
        request_id: &str,
        attempt_id: &str,
        http_status: i32,
    ) -> Result<(), diesel::result::Error> {
        use diesel::{ExpressionMethods, QueryDsl};
        self.db.transaction::<(), diesel::result::Error, _>(|db| {
            diesel::update(llm_attempts::table.filter(llm_attempts::attempt_id.eq(attempt_id)))
                .set(llm_attempts::status.eq("streaming"))
                .execute(db)?;
            diesel::update(llm_requests::table.filter(llm_requests::request_id.eq(request_id)))
                .set(llm_requests::http_status.eq(http_status))
                .execute(db)?;
            Ok(())
        })
    }

    pub fn recover_incomplete(&mut self) -> Result<(), diesel::result::Error> {
        use diesel::{ExpressionMethods, QueryDsl, dsl::sql, sql_types::Nullable};
        self.db.transaction::<(), diesel::result::Error, _>(|db| {
            diesel::update(llm_attempts::table.filter(llm_attempts::status.eq_any([
                "created",
                "connecting",
                "streaming",
            ])))
            .set((
                llm_attempts::status.eq("interrupted"),
                llm_attempts::ended_at.eq(sql::<Nullable<Text>>(
                    "strftime('%Y-%m-%dT%H:%M:%fZ', 'now')",
                )),
                llm_attempts::error_category.eq("gateway_restart"),
            ))
            .execute(db)?;
            diesel::update(
                llm_requests::table
                    .filter(llm_requests::status.eq_any(["admitted", "queued", "running"])),
            )
            .set((
                llm_requests::status.eq("interrupted"),
                llm_requests::ended_at.eq(sql::<Nullable<Text>>(
                    "strftime('%Y-%m-%dT%H:%M:%fZ', 'now')",
                )),
                llm_requests::error_category.eq("gateway_restart"),
            ))
            .execute(db)?;
            Ok(())
        })
    }

    pub fn usage_summary(
        &mut self,
        agent: Option<&str>,
        task: Option<&str>,
        user: Option<&str>,
    ) -> Result<UsageSummary, diesel::result::Error> {
        use diesel::sql_types::Nullable;
        let requests = sql_query("SELECT COUNT(*) AS request_count FROM llm_requests WHERE (?1 IS NULL OR agent_id = ?1) AND (?2 IS NULL OR task_id = ?2) AND (?3 IS NULL OR user_id=?3)")
            .bind::<Nullable<Text>, _>(agent)
            .bind::<Nullable<Text>, _>(task).bind::<Nullable<Text>, _>(user)
            .get_result::<RequestCount>(&mut self.db)?;
        let attempts = sql_query("SELECT COUNT(*) AS attempt_count, COALESCE(SUM(CASE WHEN a.status IN ('created', 'connecting', 'streaming') THEN 1 ELSE 0 END), 0) AS pending_attempts, COALESCE(SUM(CASE WHEN a.status NOT IN ('created', 'connecting', 'streaming') AND a.usage_source = 'unknown' THEN 1 ELSE 0 END), 0) AS unknown_usage_attempts, COALESCE(SUM(CASE WHEN a.status NOT IN ('created', 'connecting', 'streaming') AND a.usage_completeness = 'partial' THEN 1 ELSE 0 END), 0) AS partial_usage_attempts, COALESCE(SUM(a.input_tokens), 0) AS input_tokens_known, COALESCE(SUM(a.output_tokens), 0) AS output_tokens_known, COALESCE(SUM(a.cache_read_tokens), 0) AS cache_read_tokens_known, COALESCE(SUM(a.reasoning_tokens), 0) AS reasoning_tokens_known FROM llm_attempts a JOIN llm_requests r ON r.request_id = a.request_id WHERE (?1 IS NULL OR r.agent_id = ?1) AND (?2 IS NULL OR r.task_id = ?2) AND (?3 IS NULL OR user_id=?3)")
            .bind::<Nullable<Text>, _>(agent)
            .bind::<Nullable<Text>, _>(task).bind::<Nullable<Text>, _>(user)
            .get_result::<AttemptTotals>(&mut self.db)?;
        Ok(UsageSummary {
            request_count: requests.request_count,
            attempt_count: attempts.attempt_count,
            pending_attempts: attempts.pending_attempts,
            unknown_usage_attempts: attempts.unknown_usage_attempts,
            partial_usage_attempts: attempts.partial_usage_attempts,
            input_tokens_known: attempts.input_tokens_known,
            output_tokens_known: attempts.output_tokens_known,
            cache_read_tokens_known: attempts.cache_read_tokens_known,
            reasoning_tokens_known: attempts.reasoning_tokens_known,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use diesel::{ExpressionMethods, QueryDsl};

    #[test]
    fn migrates_database_assets_to_generic_assets() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch("PRAGMA foreign_keys=ON; CREATE TABLE provider_profiles(id TEXT PRIMARY KEY); CREATE TABLE agent_instances(id TEXT PRIMARY KEY);").unwrap();
        db.execute_batch(include_str!("../migrations/0004_agent_blueprints.sql"))
            .unwrap();
        db.execute_batch(include_str!("../migrations/0007_agent_packages.sql"))
            .unwrap();
        db.execute("INSERT INTO database_assets(name,kind,connection_ref) VALUES ('Primary','postgres','primary')",[]).unwrap();
        db.execute("INSERT INTO agent_blueprints(name,nix_file_name,nix_source,stream_loop_engine,network_mode,filesystem_mode) VALUES ('A','agent.nix','{}','codex','bridge','isolated')",[]).unwrap();
        db.execute(
            "UPDATE agent_blueprints SET database_asset_id=1 WHERE id=1",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO blueprint_assets(blueprint_id,asset_id) VALUES (1,1)",
            [],
        )
        .unwrap();

        db.execute_batch(include_str!("../migrations/0009_assets.sql"))
            .unwrap();

        let saved:(String,String,String)=db.query_row("SELECT a.kind,a.resource_ref,r.role FROM assets a JOIN blueprint_asset_requirements r ON r.asset_id=a.id WHERE r.blueprint_id=1",[],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?))).unwrap();
        assert_eq!(
            saved,
            ("postgres".into(), "primary".into(), "database".into())
        );
    }

    #[test]
    fn migrates_existing_database_and_preserves_request_attempt_relationship() {
        let dir =
            std::env::temp_dir().join(format!("agentcluster-gateway-store-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("gateway.sqlite3");
        api_config::save(
            &path,
            &api_config::ApiConfig {
                id: "model-gateway".into(),
                upstream_base: "https://provider.example/v1".into(),
                provider_key: "secret".into(),
                client_token: "local-token".into(),
            },
        )
        .unwrap();
        let mut store = GatewayStore::open(&path).unwrap();
        sql_query("INSERT INTO provider_profiles (id, protocol, api_config_id) VALUES ('profile-1', 'openai-chat', 'model-gateway')")
            .execute(&mut store.db)
            .unwrap();
        store
            .start_request(&NewRequest {
                request_id: "req-1",
                agent_id: "agent-1",
                supplied_agent_id: Some("agent-1"),
                instance_id: None,
                task_id: Some("task-1"),
                run_id: Some("run-1"),
                client_request_id: None,
                protocol: "openai-chat",
                requested_model: "model-alias",
                status: "running",
            })
            .unwrap();
        store
            .start_attempt(&NewAttempt {
                attempt_id: "attempt-1",
                request_id: "req-1",
                attempt_no: 1,
                provider_profile_id: Some("profile-1"),
                provider_config_revision: Some(1),
                actual_model: "model-real",
                status: "connecting",
            })
            .unwrap();
        store
            .start_attempt(&NewAttempt {
                attempt_id: "attempt-2",
                request_id: "req-1",
                attempt_no: 2,
                provider_profile_id: Some("profile-1"),
                provider_config_revision: Some(1),
                actual_model: "model-real",
                status: "connecting",
            })
            .unwrap();
        store
            .start_request(&NewRequest {
                request_id: "req-2",
                agent_id: "agent-1",
                supplied_agent_id: Some("agent-1"),
                instance_id: None,
                task_id: Some("task-2"),
                run_id: Some("run-2"),
                client_request_id: None,
                protocol: "openai-chat",
                requested_model: "model-alias",
                status: "running",
            })
            .unwrap();
        assert!(
            store
                .start_attempt(&NewAttempt {
                    attempt_id: "attempt-3",
                    request_id: "missing",
                    attempt_no: 1,
                    provider_profile_id: None,
                    provider_config_revision: None,
                    actual_model: "model-real",
                    status: "connecting",
                })
                .is_err()
        );
        assert_eq!(
            llm_requests::table
                .filter(llm_requests::task_id.eq("task-1"))
                .count()
                .get_result::<i64>(&mut store.db)
                .unwrap(),
            1
        );
        assert_eq!(
            llm_attempts::table
                .filter(llm_attempts::request_id.eq("req-1"))
                .count()
                .get_result::<i64>(&mut store.db)
                .unwrap(),
            2
        );
        assert_eq!(
            llm_requests::table
                .filter(llm_requests::agent_id.eq("agent-1"))
                .count()
                .get_result::<i64>(&mut store.db)
                .unwrap(),
            2
        );
        assert_eq!(
            llm_attempts::table
                .filter(llm_attempts::input_tokens.is_null())
                .count()
                .get_result::<i64>(&mut store.db)
                .unwrap(),
            2
        );
        let all = store.usage_summary(Some("agent-1"), None, None).unwrap();
        assert_eq!(
            (
                all.request_count,
                all.attempt_count,
                all.pending_attempts,
                all.unknown_usage_attempts
            ),
            (2, 2, 2, 0)
        );
        let task = store
            .usage_summary(Some("agent-1"), Some("task-1"), None)
            .unwrap();
        assert_eq!((task.request_count, task.attempt_count), (1, 2));
        store.recover_incomplete().unwrap();
        let recovered = store.usage_summary(Some("agent-1"), None, None).unwrap();
        assert_eq!(
            (recovered.pending_attempts, recovered.unknown_usage_attempts),
            (0, 2)
        );
        assert_eq!(
            llm_requests::table
                .filter(llm_requests::status.eq("interrupted"))
                .count()
                .get_result::<i64>(&mut store.db)
                .unwrap(),
            2
        );
        drop(store);
        GatewayStore::open(&path).unwrap();
        assert!(api_config::load(&path, "model-gateway").unwrap().is_some());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
