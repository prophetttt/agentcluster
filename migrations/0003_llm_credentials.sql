-- Tenant-scoped runtime LLM API credentials (stored in node SQLite, never in Nix store).

CREATE TABLE llm_credentials (
    credential_id TEXT PRIMARY KEY NOT NULL,
    tenant_id TEXT NOT NULL,
    name TEXT NOT NULL,
    api_url TEXT NOT NULL,
    api_key TEXT NOT NULL,
    wire_api TEXT NOT NULL DEFAULT 'responses'
        CHECK (wire_api IN ('responses', 'chat')),
    default_model TEXT,
    created_at INTEGER NOT NULL DEFAULT (unixepoch()),
    updated_at INTEGER NOT NULL DEFAULT (unixepoch())
) STRICT;

CREATE INDEX idx_llm_credentials_tenant ON llm_credentials(tenant_id, updated_at DESC);
