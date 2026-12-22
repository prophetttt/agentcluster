use crate::{
    api_config::{self, ApiConfig},
    gateway_store::{GatewayStore, provider_profiles},
};
use diesel::{
    Connection, ExpressionMethods, OptionalExtension, QueryDsl, RunQueryDsl, SelectableHelper,
    TextExpressionMethods,
};
use serde::{Deserialize, Serialize};
use std::{error::Error, path::Path};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceInput {
    pub id: String,
    pub name: String,
    pub protocol: String,
    pub upstream_base: String,
    pub provider_key: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceSummary {
    pub id: String,
    pub name: String,
    pub protocol: String,
    pub upstream_base: String,
    pub has_provider_key: bool,
}

pub struct ResolvedSource {
    pub protocol: String,
    pub config: ApiConfig,
    pub config_revision: i32,
}

#[derive(diesel::Insertable)]
#[diesel(table_name = provider_profiles)]
struct NewProfile<'a> {
    id: &'a str,
    display_name: &'a str,
    protocol: &'a str,
    api_config_id: &'a str,
}

pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

pub fn save(path: &Path, input: SourceInput) -> Result<SourceSummary, Box<dyn Error>> {
    if !valid_id(&input.id) || input.name.trim().is_empty() || input.name.chars().count() > 100 {
        return Err("invalid LLM source ID or name".into());
    }
    if !matches!(input.protocol.as_str(), "openai-chat" | "openai-responses") {
        return Err("unsupported OpenAI protocol".into());
    }
    let profile_id = format!("source:{}", input.id);
    let config_id = profile_id.clone();
    let mut store = GatewayStore::open(path)?;
    let config = store.db.transaction::<ApiConfig, Box<dyn Error>, _>(|db| {
        use api_config::api_configs::dsl as configs;
        let previous = configs::api_configs
            .filter(configs::id.eq(&config_id))
            .select(ApiConfig::as_select())
            .first::<ApiConfig>(db)
            .optional()?;
        let config = ApiConfig {
            id: config_id.clone(),
            upstream_base: input.upstream_base.clone(),
            provider_key: input
                .provider_key
                .clone()
                .unwrap_or_else(|| previous.map_or(String::new(), |old| old.provider_key)),
            client_token: String::new(),
        };
        api_config::validate(&config)?;
        api_config::upsert(db, &config)?;
        use provider_profiles::dsl as profiles;
        diesel::insert_into(profiles::provider_profiles)
            .values(NewProfile {
                id: &profile_id,
                display_name: input.name.trim(),
                protocol: &input.protocol,
                api_config_id: &config_id,
            })
            .on_conflict(profiles::id)
            .do_update()
            .set((
                profiles::display_name.eq(input.name.trim()),
                profiles::protocol.eq(&input.protocol),
                profiles::status.eq("active"),
                profiles::config_revision.eq(profiles::config_revision + 1),
            ))
            .execute(db)?;
        Ok(config)
    })?;
    Ok(SourceSummary {
        id: input.id,
        name: input.name.trim().to_owned(),
        protocol: input.protocol,
        upstream_base: config.upstream_base,
        has_provider_key: !config.provider_key.is_empty(),
    })
}

pub fn list(path: &Path) -> Result<Vec<SourceSummary>, Box<dyn Error>> {
    let mut store = GatewayStore::open(path)?;
    use api_config::api_configs::dsl as configs;
    use provider_profiles::dsl as profiles;
    let rows: Vec<(String, String, String, String)> = profiles::provider_profiles
        .filter(profiles::id.like("source:%"))
        .filter(profiles::status.eq("active"))
        .select((
            profiles::id,
            profiles::display_name,
            profiles::protocol,
            profiles::api_config_id,
        ))
        .order(profiles::id.asc())
        .load(&mut store.db)?;
    let mut result = Vec::with_capacity(rows.len());
    for (profile_id, name, protocol, config_id) in rows {
        let config: ApiConfig = configs::api_configs
            .filter(configs::id.eq(config_id))
            .select(ApiConfig::as_select())
            .first(&mut store.db)?;
        result.push(SourceSummary {
            id: profile_id.trim_start_matches("source:").to_owned(),
            name,
            protocol,
            upstream_base: config.upstream_base,
            has_provider_key: !config.provider_key.is_empty(),
        });
    }
    Ok(result)
}

pub fn resolve(path: &Path, source_id: &str) -> Result<Option<ResolvedSource>, Box<dyn Error>> {
    if !valid_id(source_id) {
        return Ok(None);
    }
    let mut store = GatewayStore::open(path)?;
    use api_config::api_configs::dsl as configs;
    use provider_profiles::dsl as profiles;
    let profile: Option<(String, i32, String)> = profiles::provider_profiles
        .filter(profiles::id.eq(format!("source:{source_id}")))
        .filter(profiles::status.eq("active"))
        .select((
            profiles::api_config_id,
            profiles::config_revision,
            profiles::protocol,
        ))
        .first(&mut store.db)
        .optional()?;
    match profile {
        Some((config_id, config_revision, protocol)) => Ok(configs::api_configs
            .filter(configs::id.eq(config_id))
            .select(ApiConfig::as_select())
            .first(&mut store.db)
            .optional()?
            .map(|config| ResolvedSource {
                protocol,
                config,
                config_revision,
            })),
        None => Ok(None),
    }
}

pub fn delete(path: &Path, source_id: &str) -> Result<bool, Box<dyn Error>> {
    if !valid_id(source_id) {
        return Ok(false);
    }
    let mut store = GatewayStore::open(path)?;
    let key = format!("source:{source_id}");
    store.db.transaction::<bool, Box<dyn Error>, _>(|db| {
        use api_config::api_configs::dsl as configs;
        use provider_profiles::dsl as profiles;
        let disabled = diesel::update(
            profiles::provider_profiles
                .filter(profiles::id.eq(&key))
                .filter(profiles::status.eq("active")),
        )
        .set(profiles::status.eq("disabled"))
        .execute(db)?;
        if disabled > 0 {
            diesel::update(configs::api_configs.filter(configs::id.eq(&key)))
                .set(configs::provider_key.eq(""))
                .execute(db)?;
        }
        Ok(disabled > 0)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_crud_keeps_secret_out_of_summary() {
        let dir = std::env::temp_dir().join(format!("agentcluster-source-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("db.sqlite3");
        let first = save(
            &path,
            SourceInput {
                id: "primary".into(),
                name: "Primary".into(),
                protocol: "openai-chat".into(),
                upstream_base: "https://first.example/v1".into(),
                provider_key: Some("secret".into()),
            },
        )
        .unwrap();
        assert!(first.has_provider_key);
        assert!(!serde_json::to_string(&first).unwrap().contains("secret"));
        save(
            &path,
            SourceInput {
                id: "primary".into(),
                name: "Updated".into(),
                protocol: "openai-chat".into(),
                upstream_base: "https://second.example/v1".into(),
                provider_key: None,
            },
        )
        .unwrap();
        assert_eq!(list(&path).unwrap().len(), 1);
        let resolved = resolve(&path, "primary").unwrap().unwrap();
        assert_eq!(resolved.config.provider_key, "secret");
        assert_eq!(resolved.config.upstream_base, "https://second.example/v1");
        assert_eq!(resolved.config_revision, 2);
        assert!(delete(&path, "primary").unwrap());
        assert!(resolve(&path, "primary").unwrap().is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
