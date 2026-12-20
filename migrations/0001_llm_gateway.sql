CREATE TABLE gateway_agents (
    id TEXT PRIMARY KEY NOT NULL,
    display_name TEXT NOT NULL,
    registered_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    disabled_at TEXT
);

CREATE TABLE provider_profiles (
    id TEXT PRIMARY KEY NOT NULL,
    protocol TEXT NOT NULL,
    api_config_id TEXT NOT NULL REFERENCES api_configs(id) ON DELETE RESTRICT,
    status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'disabled')),
    concurrency_limit INTEGER NOT NULL DEFAULT 3 CHECK (concurrency_limit > 0),
    priority INTEGER NOT NULL DEFAULT 50,
    config_revision INTEGER NOT NULL DEFAULT 1 CHECK (config_revision > 0),
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);

CREATE TABLE model_routes (
    id TEXT PRIMARY KEY NOT NULL,
    protocol TEXT NOT NULL,
    requested_model TEXT NOT NULL,
    provider_profile_id TEXT NOT NULL REFERENCES provider_profiles(id) ON DELETE RESTRICT,
    actual_model TEXT NOT NULL,
    priority INTEGER NOT NULL DEFAULT 50,
    enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    UNIQUE (protocol, requested_model, provider_profile_id)
);
CREATE INDEX idx_model_routes_lookup ON model_routes(protocol, requested_model, enabled, priority);

CREATE TABLE llm_requests (
    request_id TEXT PRIMARY KEY NOT NULL,
    agent_id TEXT NOT NULL DEFAULT 'unattributed',
    supplied_agent_id TEXT,
    instance_id TEXT,
    run_id TEXT,
    task_id TEXT,
    client_request_id TEXT,
    protocol TEXT NOT NULL,
    requested_model TEXT NOT NULL,
    route_id TEXT REFERENCES model_routes(id) ON DELETE SET NULL,
    status TEXT NOT NULL DEFAULT 'admitted' CHECK (status IN ('admitted', 'queued', 'running', 'succeeded', 'failed', 'cancelled', 'interrupted')),
    started_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    ended_at TEXT,
    http_status INTEGER,
    error_category TEXT,
    CHECK (ended_at IS NULL OR ended_at >= started_at)
);
CREATE INDEX idx_llm_requests_agent_time ON llm_requests(agent_id, started_at DESC, request_id DESC);
CREATE INDEX idx_llm_requests_task_time ON llm_requests(task_id, started_at DESC, request_id DESC) WHERE task_id IS NOT NULL;
CREATE INDEX idx_llm_requests_run_time ON llm_requests(run_id, started_at DESC, request_id DESC) WHERE run_id IS NOT NULL;
CREATE INDEX idx_llm_requests_time ON llm_requests(started_at DESC, request_id DESC);
CREATE INDEX idx_llm_requests_model_time ON llm_requests(requested_model, started_at DESC);

CREATE TABLE llm_attempts (
    attempt_id TEXT PRIMARY KEY NOT NULL,
    request_id TEXT NOT NULL REFERENCES llm_requests(request_id) ON DELETE CASCADE,
    attempt_no INTEGER NOT NULL CHECK (attempt_no > 0),
    provider_profile_id TEXT REFERENCES provider_profiles(id) ON DELETE RESTRICT,
    provider_config_revision INTEGER CHECK (provider_config_revision > 0),
    actual_model TEXT NOT NULL,
    upstream_request_id TEXT,
    status TEXT NOT NULL DEFAULT 'created' CHECK (status IN ('created', 'connecting', 'streaming', 'completed', 'upstream_error', 'transport_error', 'cancelled', 'interrupted')),
    started_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    first_byte_at TEXT,
    ended_at TEXT,
    downstream_committed INTEGER NOT NULL DEFAULT 0 CHECK (downstream_committed IN (0, 1)),
    protocol_complete INTEGER NOT NULL DEFAULT 0 CHECK (protocol_complete IN (0, 1)),
    usage_source TEXT NOT NULL DEFAULT 'unknown' CHECK (usage_source IN ('reported', 'estimated', 'unknown')),
    usage_completeness TEXT NOT NULL DEFAULT 'unknown' CHECK (usage_completeness IN ('complete', 'partial', 'unknown')),
    input_tokens INTEGER CHECK (input_tokens >= 0),
    input_uncached_tokens INTEGER CHECK (input_uncached_tokens >= 0),
    cache_read_tokens INTEGER CHECK (cache_read_tokens >= 0),
    cache_write_tokens INTEGER CHECK (cache_write_tokens >= 0),
    output_tokens INTEGER CHECK (output_tokens >= 0),
    reasoning_tokens INTEGER CHECK (reasoning_tokens >= 0),
    raw_usage_json TEXT CHECK (raw_usage_json IS NULL OR json_valid(raw_usage_json)),
    cost_micro_usd INTEGER CHECK (cost_micro_usd >= 0),
    cost_completeness TEXT NOT NULL DEFAULT 'unknown' CHECK (cost_completeness IN ('complete', 'partial', 'unknown')),
    price_version TEXT,
    error_category TEXT,
    UNIQUE (request_id, attempt_no),
    CHECK (provider_profile_id IS NULL OR provider_config_revision IS NOT NULL),
    CHECK (ended_at IS NULL OR ended_at >= started_at)
);
CREATE INDEX idx_llm_attempts_request ON llm_attempts(request_id, attempt_no);
CREATE INDEX idx_llm_attempts_provider_time ON llm_attempts(provider_profile_id, started_at DESC);
CREATE INDEX idx_llm_attempts_model_time ON llm_attempts(actual_model, started_at DESC);
