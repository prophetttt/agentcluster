mod nix;
mod pack;
pub use pack::pack;

use crate::{ids::valid_id, scheduler::Policy};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};

pub type Files = BTreeMap<String, String>;

#[derive(Clone, Debug, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Package {
    pub files: Files,
}

#[derive(Clone, Debug, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Settings {
    pub llm: Llm,
    pub network: Network,
    pub filesystem: Filesystem,
    pub environment: BTreeMap<String, String>,
    pub secrets: BTreeMap<String, Secret>,
    pub databases: Vec<Database>,
    // Older immutable revisions contain this field. Never trust or re-emit limits.
    #[serde(default, rename = "resources", skip_serializing)]
    _legacy_resources: Option<serde::de::IgnoredAny>,
    pub instance_policy: Policy,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum LlmMode {
    #[default]
    Gateway,
    Runtime,
    Builtin,
}

impl LlmMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Gateway => "gateway",
            Self::Runtime => "runtime",
            Self::Builtin => "builtin",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Llm {
    pub mode: LlmMode,
    #[serde(default)]
    pub source_ref: Option<String>,
    #[serde(default)]
    pub credential_ref: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Network {
    pub mode: String,
    internet: bool,
    #[schema(value_type = Vec<String>)]
    dns: Vec<std::net::IpAddr>,
    pub ports: Vec<Port>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Port {
    #[serde(alias = "default")]
    pub container: u16,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    editable: bool,
    #[serde(default)]
    environment: Option<String>,
    pub protocol: String,
    #[schema(value_type = Object)]
    host: Value,
}
#[derive(Clone, Debug, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Filesystem {
    root_read_only: bool,
    home: Volume,
    workspace: Workspace,
    pub mounts: Vec<Mount>,
    tmpfs: Vec<Tmpfs>,
}
#[derive(Clone, Debug, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
struct Volume {
    persistent: bool,
    quota: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
struct Workspace {
    path: String,
    persistent: bool,
    quota: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Mount {
    pub source_ref: String,
    target: String,
    pub mode: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
struct Tmpfs {
    target: String,
    size: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Secret {
    pub secret_ref: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Database {
    pub asset_ref: String,
    pub access: String,
    env: String,
}
fn default_listener_restart_sec() -> u32 {
    10
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ListenerSpec {
    pub package: String,
    pub executable: String,
    #[serde(default)]
    pub args: Vec<String>,
    pub events: Vec<String>,
    #[serde(default = "default_listener_restart_sec")]
    pub restart_sec: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Build {
    schema_version: u32,
    pub metadata: Metadata,
    pub engine: Engine,
    #[serde(default)]
    pub listeners: BTreeMap<String, ListenerSpec>,
    #[serde(default)]
    skills: Vec<Skill>,
    #[serde(default)]
    software: Vec<String>,
    #[serde(default)]
    pub lifecycle: BTreeMap<String, String>,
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
pub struct Engine {
    pub r#type: String,
    package: String,
    pub executable: String,
    #[serde(default)]
    args: Vec<String>,
    instructions: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
struct Skill {
    name: String,
    source: String,
}

#[derive(Clone, Debug, Serialize, utoipa::ToSchema)]
pub struct Preview {
    pub build: Build,
    pub settings: Settings,
}

fn relative(path: &str) -> bool {
    !path.contains(['\\', '\0'])
        && path
            .split('/')
            .all(|part| !part.is_empty() && !part.starts_with('.'))
}
fn size(s: &str) -> bool {
    ["KiB", "MiB", "GiB"].iter().any(|unit| {
        s.strip_suffix(unit)
            .is_some_and(|n| !n.starts_with('0') && n.parse::<u32>().is_ok_and(|n| n > 0))
    })
}
fn allowed_env(key: &str) -> bool {
    !key.starts_with("AGENTCLUSTER_")
        && !matches!(
            key,
            "HOME"
                | "CODEX_HOME"
                | "PATH"
                | "GATEWAY_TOKEN_FILE"
                | "AGENT_INSTANCE_ID"
                | "AGENT_RUN_ID"
        )
        && key.as_bytes().first().is_some_and(|b| !b.is_ascii_digit())
        && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

impl Settings {
    pub fn decode(version: i64, json: &str) -> serde_json::Result<Self> {
        match version {
            1 => serde_json::from_str(json),
            _ => Err(serde::de::Error::custom("unsupported settings schema")),
        }
    }
    pub fn runtime_environment(&self) -> BTreeMap<String, String> {
        let mut env = self.environment.clone();
        for port in &self.network.ports {
            if let Some(key) = &port.environment {
                env.insert(key.clone(), port.container.to_string());
            }
        }
        env
    }
    pub fn matches_declaration(&self, defaults: &Settings) -> bool {
        self.network.ports.len() == defaults.network.ports.len()
            && self
                .network
                .ports
                .iter()
                .zip(&defaults.network.ports)
                .all(|(p, d)| {
                    p == d
                        || (d.editable
                            && p.name == d.name
                            && p.protocol == d.protocol
                            && p.environment == d.environment
                            && p.editable
                            && p.host == d.host)
                })
    }
    pub fn config_hash(&self) -> String {
        let bytes = if self.instance_policy.max_concurrent_tasks <= 1 {
            serde_json::to_vec(&(
                &self.network,
                &self.filesystem,
                &self.environment,
                &self.llm,
            ))
        } else {
            serde_json::to_vec(&(
                &self.network,
                &self.filesystem,
                &self.environment,
                &self.llm,
                self.instance_policy.max_concurrent_tasks,
            ))
        }
        .expect("settings serialization is infallible");
        crate::ids::sha256_hex(&bytes)
    }

    pub fn build_inputs(&self) -> Value {
        serde_json::json!({"network":{"dns":self.network.dns},"filesystem":{"tmpfs":self.filesystem.tmpfs},"environment":{}})
    }

    pub fn bridge_runtime_supported(&self) -> bool {
        self.network.mode == "bridge"
            && self.network.internet
            && self.network.ports.iter().all(|p| p.host == "auto")
            && self.filesystem.home.persistent
            && self.filesystem.workspace.persistent
            && self.filesystem.home.quota.is_none()
            && self.filesystem.workspace.quota.is_none()
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.llm.model.as_deref().is_some_and(|m| {
            m.trim().is_empty() || m.len() > 128 || m.chars().any(char::is_control)
        }) {
            return Err("LLM model 无效".into());
        }
        match self.llm.mode {
            LlmMode::Gateway => {
                if self.llm.credential_ref.is_some()
                    || self.llm.source_ref.as_deref().is_some_and(|s| !valid_id(s))
                {
                    return Err("LLM gateway 配置无效".into());
                }
            }
            LlmMode::Runtime => {
                if self.llm.source_ref.is_some()
                    || self
                        .llm
                        .credential_ref
                        .as_deref()
                        .is_some_and(|s| !valid_id(s))
                {
                    return Err("LLM runtime 配置无效".into());
                }
                if self.environment.contains_key("OPENAI_API_KEY")
                    || self.environment.contains_key("OPENAI_BASE_URL")
                {
                    return Err(
                        "runtime 模式下禁止在 environment 中覆盖 OPENAI_API_KEY 或 OPENAI_BASE_URL"
                            .into(),
                    );
                }
            }
            LlmMode::Builtin => {
                if self.llm.source_ref.is_some() || self.llm.credential_ref.is_some() {
                    return Err("LLM builtin 模式不能设置 sourceRef 或 credentialRef".into());
                }
            }
        }
        if !self.instance_policy.valid() {
            return Err("检查实例调度策略".into());
        }
        let net = &self.network;
        let mut names = HashSet::new();
        let mut listeners = std::collections::HashSet::new();
        if !matches!(net.mode.as_str(), "host" | "bridge" | "none")
            || (net.mode == "none" && (net.internet || !net.dns.is_empty()))
            || (net.mode != "bridge" && !net.ports.is_empty())
            || net.ports.iter().any(|p| {
                p.container == 0
                    || p.name
                        .as_ref()
                        .is_some_and(|name| !valid_id(name) || !names.insert(name))
                    || (p.editable && (p.name.is_none() || p.environment.is_none()))
                    || !matches!(p.protocol.as_str(), "tcp" | "udp")
                    || p.host != "auto"
                    || !listeners.insert((&p.protocol, p.container))
            })
        {
            return Err("网络配置冲突。仅 bridge 支持声明监听端口，协议和端口不能重复，none 需关闭外网和 DNS".into());
        }
        let fs = &self.filesystem;
        if fs.workspace.path != "/workspace"
            || [&fs.workspace.quota, &fs.home.quota]
                .into_iter()
                .flatten()
                .any(|q| !size(q))
        {
            return Err("工作目录应为 /workspace，请检查配额单位".into());
        }
        let mut targets = HashSet::new();
        for m in &fs.mounts {
            if !valid_id(&m.source_ref)
                || !matches!(m.mode.as_str(), "ro" | "rw")
                || !m
                    .target
                    .strip_prefix("/mnt/")
                    .is_some_and(|p| relative(p) && p.split('/').all(valid_id))
                || !targets.insert(&m.target)
            {
                return Err("挂载需要唯一的 /mnt/ 子路径、资产引用和 ro/rw 模式".into());
            }
        }
        for t in &fs.tmpfs {
            if !(t.target == "/tmp" || t.target.strip_prefix("/tmp/").is_some_and(relative))
                || !size(&t.size)
                || !targets.insert(&t.target)
            {
                return Err("tmpfs 需要 /tmp 下的唯一路径和有效容量".into());
            }
        }
        let mut keys = HashSet::new();
        for key in self
            .environment
            .keys()
            .chain(net.ports.iter().filter_map(|p| p.environment.as_ref()))
            .chain(self.secrets.keys())
            .chain(self.databases.iter().map(|d| &d.env))
        {
            if !allowed_env(key) || !keys.insert(key) {
                return Err(format!("环境变量保留、重复或无效：{key}"));
            }
        }
        if self
            .environment
            .values()
            .any(|v| v.contains(['\0', '\n', '\r']))
            || self.secrets.values().any(|s| !valid_id(&s.secret_ref))
            || self.databases.iter().any(|d| {
                !valid_id(&d.asset_ref) || !matches!(d.access.as_str(), "read-only" | "read-write")
            })
        {
            return Err("检查环境变量、密钥和数据库引用".into());
        }
        Ok(())
    }
}

fn defaults(value: &mut Value, fallback: Value) {
    if let (Some(map), Value::Object(fields)) = (value.as_object_mut(), fallback) {
        for (key, v) in fields {
            if let Some(current) = map.get_mut(&key) {
                defaults(current, v)
            } else {
                map.insert(key, v);
            }
        }
    }
}

impl Package {
    pub fn preview(&self) -> Result<Preview, String> {
        let source = self
            .files
            .get("agent.nix")
            .ok_or("包根目录缺少 agent.nix")?;
        if self.files.len() > 128
            || source.len() > 256 * 1024
            || self.files.iter().any(|(path, text)| {
                !relative(path)
                    || path.len() > 256
                    || text.contains('\0')
                    || path.ends_with(".env")
                    || path.ends_with(".agent.json")
                    || path.ends_with(".settings.json")
            })
            || self.files.values().map(String::len).sum::<usize>() > 1024 * 1024
        {
            return Err(
                "包路径或内容无效。最多 128 个文本文件，共 1 MiB，agent.nix 上限 256 KiB".into(),
            );
        }
        let mut spec = nix::parse(source)?;
        let fields = spec.as_object_mut().ok_or("Agent 定义必须为属性集")?;
        fields.remove("resources");
        let mut runtime = json!({
            "llm":{"mode":"gateway"},"network":{"mode":"bridge","internet":true,"ports":[],"dns":[]},
            "filesystem":{"rootReadOnly":true,"home":{"persistent":true},"workspace":{"path":"/workspace","persistent":true},"mounts":[],"tmpfs":[]},
            "instancePolicy":{},
            "environment":{},"secrets":{},"databases":[]
        });
        for (key, default) in runtime.as_object_mut().unwrap() {
            if let Some(mut value) = fields.remove(key) {
                defaults(&mut value, default.take());
                *default = value
            }
        }
        for (list, fallback) in [
            ("/network/ports", json!({"protocol":"tcp","host":"auto"})),
            ("/filesystem/mounts", json!({"mode":"ro"})),
            ("/databases", json!({"access":"read-only"})),
        ] {
            if let Some(Value::Array(items)) = runtime.pointer_mut(list) {
                for item in items {
                    defaults(item, fallback.clone())
                }
            }
        }
        let settings: Settings =
            serde_json::from_value(runtime).map_err(|e| format!("运行配置：{e}"))?;
        settings.validate()?;
        if settings.llm.credential_ref.is_some() {
            return Err("agent.nix 不能直接绑定用户 LLM 凭证，请在自定义蓝图时选择".into());
        }
        let build: Build = serde_json::from_value(spec).map_err(|e| format!("构建配置：{e}"))?;
        let engine = &build.engine;
        if build.schema_version != 1
            || [
                &build.metadata.name,
                &build.metadata.version,
                &engine.r#type,
                &engine.executable,
                &engine.package,
            ]
            .into_iter()
            .chain(&build.software)
            .any(|s| !valid_id(s) || s.starts_with('.'))
        {
            return Err("仅支持 schemaVersion = 1，请检查名称、版本和包名".into());
        }
        let check = |path: &str| -> Result<(), String> {
            if !path
                .strip_prefix("./")
                .is_some_and(|p| relative(p) && self.files.contains_key(p))
            {
                return Err(format!("缺少包内文件 {path}，请导入整个目录"));
            }
            Ok(())
        };
        if let Some(file) = &engine.instructions {
            check(file)?
        }
        let mut names = HashSet::new();
        for skill in &build.skills {
            if !valid_id(&skill.name) || skill.name.starts_with('.') || !names.insert(&skill.name) {
                return Err("Skill 名称重复或无效".into());
            }
            check(&format!("{}/SKILL.md", skill.source))?;
        }
        for (event, hook) in &build.lifecycle {
            if !matches!(event.as_str(), "onCreate" | "onStart" | "onStop") {
                return Err("未知生命周期事件".into());
            }
            if hook.starts_with("./") {
                check(hook)?
            }
        }
        for (key, listener) in &build.listeners {
            if !valid_id(key) || key.starts_with('.') {
                return Err(format!("Listener 键名无效：{key}"));
            }
            if !valid_id(&listener.package)
                || listener.package.starts_with('.')
                || !valid_id(&listener.executable)
                || listener.executable.starts_with('.')
            {
                return Err(format!("Listener {key} 包名或可执行文件名无效"));
            }
            if listener.args.iter().any(|a| a.contains('\0')) {
                return Err(format!("Listener {key} 参数包含无效字符"));
            }
            if !(1..=3600).contains(&listener.restart_sec) {
                return Err(format!("Listener {key} restartSec 必须在 1..=3600 秒之间"));
            }
            let mut seen_events = HashSet::new();
            if listener.events.is_empty()
                || listener
                    .events
                    .iter()
                    .any(|ev| !valid_id(ev) || ev.starts_with('.') || !seen_events.insert(ev))
            {
                return Err(format!(
                    "Listener {key} events 必须为非空且不重复的事件类型列表"
                ));
            }
        }
        Ok(Preview { build, settings })
    }
}

#[cfg(test)]
mod runtime_tests {
    use super::*;

    #[test]
    fn blueprint_cannot_select_host_limits() {
        let source = include_str!("../../tests/nix/runtime/agent.nix").replace(
            "schemaVersion =",
            r#"resources = { cpu = 999; memory = "999GiB"; pids = 999; }; schemaVersion ="#,
        );
        assert!(source.contains("999GiB"));
        let package = Package {
            files: [("agent.nix".into(), source)].into(),
        };
        let mut settings = serde_json::to_value(package.preview().unwrap().settings).unwrap();
        assert!(settings.get("resources").is_none());
        settings["resources"] = json!({"cpu":999,"memory":"999GiB","pids":999});
        let decoded = Settings::decode(1, &settings.to_string()).unwrap();
        assert!(
            serde_json::to_value(decoded)
                .unwrap()
                .get("resources")
                .is_none()
        );
    }

    #[test]
    fn versioned_settings_separate_build_inputs() {
        let package = Package {
            files: [(
                "agent.nix".into(),
                include_str!("../../tests/nix/runtime/agent.nix").into(),
            )]
            .into(),
        };
        let settings = package.preview().unwrap().settings;
        assert_eq!(settings.network.ports[0].container, 8080);
        let mut duplicate = serde_json::to_value(&settings).unwrap();
        let ports = duplicate["network"]["ports"].as_array_mut().unwrap();
        ports.push(ports[0].clone());
        assert!(
            serde_json::from_value::<Settings>(duplicate)
                .unwrap()
                .validate()
                .is_err()
        );
        let input = serde_json::to_string(&settings).unwrap();
        assert!(Settings::decode(2, &input).is_err());
        let mut changed = Settings::decode(1, &input).unwrap();
        changed.instance_policy.max_instances += 1;
        changed.llm.source_ref = Some("different".into());
        assert_eq!(settings.build_inputs(), changed.build_inputs());
        changed.environment.insert("LANG".into(), "C".into());
        changed.network.ports[0].container = 9090;
        assert!(changed.matches_declaration(&settings));
        assert_eq!(changed.runtime_environment()["PORT"], "9090");
        assert_eq!(settings.build_inputs(), changed.build_inputs());
        changed.network.ports[0].environment = Some("OTHER".into());
        assert!(!changed.matches_declaration(&settings));
    }

    #[test]
    fn container_driver_rejects_settings_it_cannot_enforce() {
        let package = Package {
            files: [(
                "agent.nix".into(),
                include_str!("../../tests/nix/runtime/agent.nix").into(),
            )]
            .into(),
        };
        let settings = serde_json::to_value(package.preview().unwrap().settings).unwrap();
        assert!(
            serde_json::from_value::<Settings>(settings.clone())
                .unwrap()
                .bridge_runtime_supported()
        );
        for (pointer, value) in [
            ("/network/mode", json!("host")),
            ("/network/internet", json!(false)),
            ("/filesystem/home/persistent", json!(false)),
        ] {
            let mut changed = settings.clone();
            *changed.pointer_mut(pointer).unwrap() = value;
            assert!(
                !serde_json::from_value::<Settings>(changed)
                    .unwrap()
                    .bridge_runtime_supported(),
                "{pointer}"
            );
        }
    }

    #[test]
    fn llm_modes_validation_legacy_decode_and_package_guards() {
        let base = |llm_block: &str| Package {
            files: [(
                "agent.nix".into(),
                format!(
                    r#"{{ pkgs, ... }}: {{
  schemaVersion = 1;
  metadata = {{ name = "llm-agent"; version = "1.0.0"; }};
  engine = {{ type = "codex"; package = pkgs.codex; executable = "codex"; }};
  {llm_block}
}}"#
                ),
            )]
            .into(),
        };

        // Preview accepts gateway, runtime, and builtin.
        assert_eq!(
            base(r#"llm = { mode = "gateway"; };"#)
                .preview()
                .unwrap()
                .settings
                .llm
                .mode,
            LlmMode::Gateway
        );
        let rt = base(r#"llm = { mode = "runtime"; model = "gpt-5.2"; };"#)
            .preview()
            .unwrap()
            .settings;
        assert_eq!(rt.llm.mode, LlmMode::Runtime);
        assert_eq!(rt.llm.model.as_deref(), Some("gpt-5.2"));
        let bi = base(r#"llm = { mode = "builtin"; };"#)
            .preview()
            .unwrap()
            .settings;
        assert_eq!(bi.llm.mode, LlmMode::Builtin);

        // Preview rejects apiKey, apiUrl, and credentialRef in agent.nix.
        assert!(
            base(r#"llm = { mode = "runtime"; apiKey = "sk-bad"; };"#)
                .preview()
                .is_err()
        );
        assert!(
            base(r#"llm = { mode = "runtime"; apiUrl = "https://api.example.com/v1"; };"#)
                .preview()
                .is_err()
        );
        assert!(
            base(r#"llm = { mode = "runtime"; credentialRef = "cred_1"; };"#)
                .preview()
                .is_err()
        );

        // Legacy Settings JSON without credentialRef still decodes.
        let mut raw = serde_json::to_value(&bi).unwrap();
        raw["llm"] = json!({ "mode": "gateway", "sourceRef": "openai-main", "model": "gpt-5.2" });
        let legacy = Settings::decode(1, &raw.to_string()).unwrap();
        assert_eq!(legacy.llm.mode, LlmMode::Gateway);
        assert!(legacy.llm.credential_ref.is_none());

        // Cross-field validation and config_hash sensitivity.
        let mut bad_gw = legacy.clone();
        bad_gw.llm.credential_ref = Some("cred_1".into());
        assert!(bad_gw.validate().is_err());

        let mut bad_rt_src = rt.clone();
        bad_rt_src.llm.source_ref = Some("openai-main".into());
        assert!(bad_rt_src.validate().is_err());

        let mut bad_rt_env = rt.clone();
        bad_rt_env
            .environment
            .insert("OPENAI_API_KEY".into(), "sk-leak".into());
        assert!(bad_rt_env.validate().is_err());

        let mut bad_bi = bi.clone();
        bad_bi.llm.source_ref = Some("openai-main".into());
        assert!(bad_bi.validate().is_err());
        let mut bad_bi_cred = bi.clone();
        bad_bi_cred.llm.credential_ref = Some("cred_1".into());
        assert!(bad_bi_cred.validate().is_err());

        let mut rt_cred = rt.clone();
        rt_cred.llm.credential_ref = Some("cred_1".into());
        assert!(rt_cred.validate().is_ok());
        assert_ne!(rt.config_hash(), rt_cred.config_hash());
        assert_ne!(rt.config_hash(), bi.config_hash());
    }

    #[test]
    fn listeners_schema_supports_dotted_and_nested_declarations_and_validates() {
        let valid = Package {
            files: [(
                "agent.nix".into(),
                r#"{ pkgs, ... }: {
  schemaVersion = 1;
  metadata = { name = "mail-agent"; version = "1.0.0"; };
  engine = { type = "codex"; package = pkgs.codex; executable = "codex"; };
  listeners.inbox = {
    package = pkgs.mailListener;
    executable = "mail-listener";
    events = [ "mail.received.v1" ];
    restartSec = 10;
  };
}"#
                .into(),
            )]
            .into(),
        };
        let preview = valid.preview().unwrap();
        let inbox = &preview.build.listeners["inbox"];
        assert_eq!(inbox.package, "mailListener");
        assert_eq!(inbox.executable, "mail-listener");
        assert_eq!(inbox.events, vec!["mail.received.v1"]);
        assert_eq!(inbox.restart_sec, 10);

        for bad in [
            // String package instead of pkgs.*
            r#"listeners.inbox = { package = "mail"; executable = "mail-listener"; events = [ "mail.received.v1" ]; };"#,
            // Empty events
            r#"listeners.inbox = { package = pkgs.mailListener; executable = "mail-listener"; events = [ ]; };"#,
            // Duplicate events
            r#"listeners.inbox = { package = pkgs.mailListener; executable = "mail-listener"; events = [ "a.v1" "a.v1" ]; };"#,
            // Out-of-range restartSec
            r#"listeners.inbox = { package = pkgs.mailListener; executable = "mail-listener"; events = [ "a.v1" ]; restartSec = 0; };"#,
            // Path traversal executable
            r#"listeners.inbox = { package = pkgs.mailListener; executable = "../bad"; events = [ "a.v1" ]; };"#,
        ] {
            let pkg = Package {
                files: [(
                    "agent.nix".into(),
                    format!(
                        r#"{{ pkgs, ... }}: {{
  schemaVersion = 1;
  metadata = {{ name = "mail-agent"; version = "1.0.0"; }};
  engine = {{ type = "codex"; package = pkgs.codex; executable = "codex"; }};
  {bad}
}}"#
                    ),
                )]
                .into(),
            };
            assert!(pkg.preview().is_err(), "{bad}");
        }
    }
}
