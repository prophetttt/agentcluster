//! v2 无状态执行环境包声明与工具命令解析规则。

use super::ids::valid_id;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

pub type Files = BTreeMap<String, String>;

#[derive(Clone, Debug, Serialize, Deserialize)]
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
    network: EnvironmentNetwork,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct EnvironmentNetwork {
    #[serde(default)]
    dns: Vec<std::net::IpAddr>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Metadata {
    pub name: String,
    pub version: String,
    pub display_name: Option<String>,
    pub description: Option<String>,
    pub author: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StdioMcp {
    pub name: String,
    package: String,
    executable: String,
    #[serde(default)]
    pub args: Vec<String>,
}

impl Environment {
    pub fn validate(&self, allowed_packages: &str) -> Result<(), String> {
        let valid = |name: &str| valid_id(name) && !name.starts_with(['.', '-']);
        let package = |name: &str| {
            valid(name) && !name.contains('.') && allowed_packages.lines().any(|p| p == name)
        };
        if self.schema_version != 2
            || !valid(&self.metadata.name)
            || !valid(&self.metadata.version)
            || !self.software.iter().all(|p| package(p))
        {
            return Err(
                "环境需要 schemaVersion = 2、有效的名称、版本和白名单内的顶层软件包名".into(),
            );
        }
        let mut names = HashSet::new();
        for tool in &self.stdio_mcp {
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
        Ok(())
    }
}

impl StdioMcp {
    pub fn resolve_command(tools: &[Self], tool: &str) -> Option<(String, Vec<String>)> {
        if tool == "shell" {
            return Some((
                "bash".to_owned(),
                vec!["--noprofile".into(), "--norc".into(), "-s".into()],
            ));
        }
        let mcp = tools.iter().find(|m| m.name == tool)?;
        Some((format!("ac-mcp-{}", mcp.name), mcp.args.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_builtin_shell_and_declared_stdio_mcp() {
        let tools = vec![StdioMcp {
            name: "echo".into(),
            package: "coreutils".into(),
            executable: "cat".into(),
            args: vec!["--stdio".into()],
        }];
        let (prog, args) = StdioMcp::resolve_command(&tools, "shell").unwrap();
        assert_eq!(prog, "bash");
        assert_eq!(args, ["--noprofile", "--norc", "-s"]);

        let (prog, args) = StdioMcp::resolve_command(&tools, "echo").unwrap();
        assert_eq!(prog, "ac-mcp-echo");
        assert_eq!(args, ["--stdio"]);
        assert!(StdioMcp::resolve_command(&tools, "missing").is_none());
    }
}
