mod nix;
mod pack;
pub use pack::pack;

use crate::ids::valid_id;
use serde::{Deserialize, Serialize};

use std::collections::{BTreeMap, HashSet};

pub type Files = BTreeMap<String, String>;

#[derive(Clone, Debug, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Package {
    pub files: Files,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Environment {
    schema_version: u32,
    pub metadata: Metadata,
    #[serde(default)]
    software: Vec<String>,
    #[serde(default)]
    pub stdio_mcp: Vec<StdioMcp>,
    #[serde(default)]
    network: Network,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Network {
    #[serde(default)]
    dns: Vec<std::net::IpAddr>,
}

#[derive(Clone, Debug, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Metadata {
    pub name: String,
    pub version: String,
    pub display_name: Option<String>,
    pub description: Option<String>,
    pub author: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct StdioMcp {
    pub name: String,
    package: String,
    executable: String,
    #[serde(default)]
    pub args: Vec<String>,
}

impl Package {
    pub fn preview(&self) -> Result<Environment, String> {
        let source = self.files.get("agent.nix").ok_or("缺少 agent.nix")?;
        if self.files.len() != 1 || source.len() > 256 * 1024 || source.contains('\0') {
            return Err("环境只接受一个不超过 256 KiB 的 agent.nix".into());
        }
        let spec: Environment = serde_json::from_value(nix::parse(source)?)
            .map_err(|err| format!("环境配置无效：{err}"))?;
        let valid = |name: &str| valid_id(name) && !name.starts_with(['.', '-']);
        let package = |name: &str| valid(name) && !name.contains('.');
        if spec.schema_version != 2
            || !valid(&spec.metadata.name)
            || !valid(&spec.metadata.version)
            || !spec.software.iter().all(|p| package(p))
        {
            return Err("环境需要 schemaVersion = 2、有效的名称、版本和顶层软件包名".into());
        }
        let mut names = HashSet::new();
        for tool in &spec.stdio_mcp {
            if tool.name == "shell"
                || !names.insert(&tool.name)
                || !valid(&tool.name)
                || !package(&tool.package)
                || !valid(&tool.executable)
                || tool.args.len() > 64
                || tool
                    .args
                    .iter()
                    .any(|a| a.len() > 4096 || a.chars().any(char::is_control))
            {
                return Err("无效的 stdio MCP 名称、包、可执行文件或参数".into());
            }
        }
        Ok(spec)
    }
}
