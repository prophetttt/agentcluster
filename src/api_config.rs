use diesel::{
    Connection, ExpressionMethods, OptionalExtension, QueryDsl, RunQueryDsl, SelectableHelper,
    SqliteConnection, connection::SimpleConnection,
};
use std::{error::Error, path::Path};

diesel::table! {
    api_configs (id) {
        id -> Text,
        upstream_base -> Text,
        provider_key -> Text,
        client_token -> Text,
    }
}

#[derive(Clone, diesel::Queryable, diesel::Selectable, diesel::Insertable)]
#[diesel(table_name = api_configs)]
pub struct ApiConfig {
    pub id: String,
    pub upstream_base: String,
    pub provider_key: String,
    pub client_token: String,
}

pub fn database_path() -> String {
    std::env::var("AGENTCLUSTER_DB").unwrap_or_else(|_| "agentcluster.sqlite3".into())
}

pub(crate) fn connect(path: &Path) -> Result<SqliteConnection, Box<dyn Error>> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .mode(0o600)
            .open(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    let mut db = SqliteConnection::establish(path.to_str().ok_or("database path is not UTF-8")?)?;
    db.batch_execute("PRAGMA foreign_keys=ON; PRAGMA busy_timeout=5000; PRAGMA journal_mode=WAL;")?;
    diesel::sql_query("CREATE TABLE IF NOT EXISTS api_configs (id TEXT PRIMARY KEY NOT NULL, upstream_base TEXT NOT NULL, provider_key TEXT NOT NULL, client_token TEXT NOT NULL)")
        .execute(&mut db)?;
    Ok(db)
}

pub fn load(path: &Path, key: &str) -> Result<Option<ApiConfig>, Box<dyn Error>> {
    use self::api_configs::dsl::*;
    let mut db = connect(path)?;
    Ok(api_configs
        .filter(id.eq(key))
        .select(ApiConfig::as_select())
        .first(&mut db)
        .optional()?)
}

pub fn list(path: &Path) -> Result<Vec<ApiConfig>, Box<dyn Error>> {
    use self::api_configs::dsl::*;
    let mut db = connect(path)?;
    Ok(api_configs
        .order(id.asc())
        .select(ApiConfig::as_select())
        .load(&mut db)?)
}

pub fn delete(path: &Path, key: &str) -> Result<bool, Box<dyn Error>> {
    use self::api_configs::dsl::*;
    let mut db = connect(path)?;
    Ok(diesel::delete(api_configs.filter(id.eq(key))).execute(&mut db)? > 0)
}

pub fn save(path: &Path, config: &ApiConfig) -> Result<(), Box<dyn Error>> {
    validate(config)?;
    let mut db = connect(path)?;
    upsert(&mut db, config)?;
    Ok(())
}

pub(crate) fn validate(config: &ApiConfig) -> Result<(), Box<dyn Error>> {
    if config.id.is_empty() {
        return Err("invalid API configuration ID".into());
    }
    let url = reqwest::Url::parse(&config.upstream_base)?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(
            "upstream must be an HTTP(S) base URL without credentials/query/fragment".into(),
        );
    }
    if config.id == "model-gateway" && config.client_token.is_empty() {
        return Err("model gateway client token is required".into());
    }
    Ok(())
}

pub(crate) fn upsert(
    db: &mut SqliteConnection,
    config: &ApiConfig,
) -> Result<(), diesel::result::Error> {
    use self::api_configs::dsl::*;
    diesel::insert_into(api_configs)
        .values(config)
        .on_conflict(id)
        .do_update()
        .set((
            upstream_base.eq(&config.upstream_base),
            provider_key.eq(&config.provider_key),
            client_token.eq(&config.client_token),
        ))
        .execute(db)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_reads_updates_lists_and_deletes_config() {
        let path = std::env::temp_dir().join(format!(
            "agentcluster-api-config-{}-{}.sqlite3",
            std::process::id(),
            std::thread::current().name().unwrap_or("test")
        ));
        let original = ApiConfig {
            id: "source:test".into(),
            upstream_base: "https://first.example/v1".into(),
            provider_key: "secret".into(),
            client_token: String::new(),
        };
        save(&path, &original).unwrap();
        assert_eq!(list(&path).unwrap().len(), 1);
        let mut changed = original.clone();
        changed.upstream_base = "https://second.example/v1".into();
        save(&path, &changed).unwrap();
        assert_eq!(
            load(&path, &original.id).unwrap().unwrap().upstream_base,
            changed.upstream_base
        );
        assert_eq!(list(&path).unwrap().len(), 1);
        assert!(delete(&path, &original.id).unwrap());
        assert!(load(&path, &original.id).unwrap().is_none());
        assert!(!delete(&path, &original.id).unwrap());
        std::fs::remove_file(path).unwrap();
    }
}
