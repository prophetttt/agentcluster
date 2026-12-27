//! One named network namespace per allocated IPv4. The host owns the link and
//! route. Containers join via NixOS's nspawn NETWORK_NAMESPACE_PATH setting.
use super::{LlmMode, PathBuf, ResolvedLlmCredential, RuntimeError, command, fs};
use ipnet::Ipv4Net;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::{
    net::Ipv4Addr,
    os::unix::fs::MetadataExt,
    sync::{Mutex, MutexGuard},
};

// Serialize join/start and last-member removal for the same address.
static NETWORK: [Mutex<()>; 256] = [const { Mutex::new(()) }; 256];
pub(super) fn lock(cidr: &str) -> Result<MutexGuard<'static, ()>, RuntimeError> {
    NETWORK[address(cidr)?.octets()[3] as usize]
        .lock()
        .map_err(|_| "network lock poisoned".into())
}
fn address(cidr: &str) -> Result<Ipv4Addr, RuntimeError> {
    let ip: Ipv4Addr = cidr
        .strip_suffix("/32")
        .ok_or("expected a single user IPv4")?
        .parse()?;
    if !ip.is_private() {
        return Err("expected a private IPv4".into());
    }
    Ok(ip)
}
fn namespace(ip: Ipv4Addr) -> String {
    format!("acu-{:08x}", u32::from(ip))
}
fn bridge_network(raw: &str, ip: Ipv4Addr) -> Result<Ipv4Net, RuntimeError> {
    let links: serde_json::Value = serde_json::from_str(raw)?;
    let link = &links[0];

    for a in link["addr_info"].as_array().ok_or("bridge has no IPv4")? {
        let net: Ipv4Net = format!(
            "{}/{}",
            a["local"].as_str().ok_or("invalid gateway")?,
            a["prefixlen"]
        )
        .parse()?;
        if net.contains(&ip) && ip != net.addr() && ip != net.network() && ip != net.broadcast() {
            return Ok(net);
        }
    }
    Err("user IP must be a usable address on AGENTCLUSTER_BRIDGE".into())
}

fn ensure(ip: Ipv4Addr, bridge: &str, tenant: &str) -> Result<(), RuntimeError> {
    if !PathBuf::from(format!("/sys/class/net/{bridge}/bridge")).is_dir() {
        return Err("expected a Linux bridge".into());
    }
    let owner = format!("agentcluster:{tenant}");
    let net = bridge_network(
        &command("ip", &["-j", "-4", "addr", "show", "dev", bridge])?,
        ip,
    )?;
    let ns = namespace(ip);
    let veth = format!("acv{:08x}", u32::from(ip));
    let addr = format!("{ip}/{}", net.prefix_len());
    if PathBuf::from(format!("/run/netns/{ns}")).try_exists()? {
        let data = command(
            "ip",
            &["-n", &ns, "-j", "-4", "addr", "show", "dev", "eth0"],
        )?;
        let doc: serde_json::Value = serde_json::from_str(&data)?;
        let info = &doc[0]["addr_info"][0];
        if info["local"] != ip.to_string()
            || info["prefixlen"] != net.prefix_len()
            || fs::read_link(format!("/sys/class/net/{veth}/master"))?.file_name()
                != Some(bridge.as_ref())
            || fs::read_to_string(format!("/sys/class/net/{veth}/ifalias"))?.trim() != owner
        {
            return Err("unexpected existing user network".into());
        }
        return Ok(());
    }
    command("ip", &["netns", "add", &ns])?;
    let setup = || -> Result<(), RuntimeError> {
        command(
            "ip",
            &[
                "link", "add", &veth, "type", "veth", "peer", "name", "eth0", "netns", &ns,
            ],
        )?;
        command("ip", &["link", "set", &veth, "alias", &owner])?;
        command("ip", &["link", "set", &veth, "master", bridge])?;
        command("bridge", &["link", "set", "dev", &veth, "isolated", "on"])?;
        command("ip", &["link", "set", &veth, "up"])?;
        command("ip", &["-n", &ns, "link", "set", "lo", "up"])?;
        command("ip", &["-n", &ns, "addr", "add", &addr, "dev", "eth0"])?;
        command("ip", &["-n", &ns, "link", "set", "eth0", "up"])?;
        command(
            "ip",
            &[
                "-n",
                &ns,
                "route",
                "add",
                "default",
                "via",
                &net.addr().to_string(),
            ],
        )?;
        Ok(())
    };
    if let Err(e) = setup() {
        let _ = command("ip", &["netns", "del", &ns]);
        return Err(e);
    }
    Ok(())
}

fn environment_file(
    settings: &super::Settings,
    llm_credential: Option<&ResolvedLlmCredential>,
) -> String {
    let mut env = settings.runtime_environment();
    if settings.llm.mode == LlmMode::Runtime
        && let Some(cred) = llm_credential
    {
        env.insert("AGENTCLUSTER_LLM_API_URL".into(), cred.api_url.clone());
        env.insert("AGENTCLUSTER_LLM_API_KEY".into(), cred.api_key.clone());
        env.insert(
            "AGENTCLUSTER_LLM_WIRE_API".into(),
            cred.wire_api.as_str().into(),
        );
        env.insert("OPENAI_BASE_URL".into(), cred.api_url.clone());
        env.insert("OPENAI_API_KEY".into(), cred.api_key.clone());
    }
    let mut file = String::new();
    for (key, value) in env {
        file.push_str(&format!("{key}=\""));
        for c in value.chars() {
            if matches!(c, '\\' | '"' | '$' | '`') {
                file.push('\\')
            }
            file.push(c)
        }
        file.push_str("\"\n");
    }
    file
}
fn marker(name: &str) -> PathBuf {
    PathBuf::from(format!("/run/agentcluster-links/{name}"))
}
#[allow(clippy::too_many_arguments)]
pub(super) fn attach(
    name: &str,
    network: &super::UserNetwork,
    bridge: &str,
    workspace: &std::path::Path,
    output: Option<&std::path::Path>,
    listener_ipc: Option<&std::path::Path>,
    settings: &super::Settings,
    llm_credential: Option<&ResolvedLlmCredential>,
) -> Result<(), RuntimeError> {
    let cidr = &network.cidr;
    let ip = address(cidr)?;
    let ns = namespace(ip);
    let unit = format!("container@{name}.service");
    let start = command("systemctl", &["show", &unit, "-p", "ExecStart", "--value"])?;
    let script = start
        .split_once("path=")
        .and_then(|(_, s)| s.split_whitespace().next())
        .filter(|s| s.starts_with("/nix/store/"))
        .ok_or("cannot identify NixOS container launcher")?;
    let launcher = fs::read_to_string(script)?;
    if !launcher.contains("--network-namespace-path=") || !launcher.contains("EXTRA_NSPAWN_FLAGS") {
        return Err("NixOS launcher lacks network namespace support".into());
    }
    let config = ["/etc/nixos-containers", "/etc/containers"]
        .map(|d| PathBuf::from(format!("{d}/{name}.conf")))
        .into_iter()
        .find(|p| p.is_file() && !p.is_symlink())
        .ok_or("missing imperative NixOS container configuration")?;
    let mut body = fs::read_to_string(&config)?;
    if !body.lines().any(|l| l.starts_with("HOST_BRIDGE=")) {
        return Err("unexpected container network configuration".into());
    }
    // Last assignment wins in systemd EnvironmentFile. Never start the guest
    // through the host namespace if the native launcher lacks this feature.
    let workspace = workspace.display();
    let (mut binds, output_env) = if let Some(output) = output {
        let target = format!("/workspace/out/{name}");
        let options = if std::env::var("AGENTCLUSTER_WORKSPACE_IDMAP").as_deref() == Ok("1") {
            "norbind,idmap"
        } else {
            "norbind"
        };
        (
            format!(
                "--bind-ro={workspace}:/workspace/shared:{options} --bind={}:{target}:{options}",
                output.display()
            ),
            format!("AGENTCLUSTER_OUTPUT_DIR=\"{target}\"\n"),
        )
    } else {
        (format!("--bind={workspace}:/workspace"), String::new())
    };
    if let Some(ipc) = listener_ipc {
        if !ipc.to_str().is_some_and(|s| {
            s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"/_.-".contains(&c))
        }) {
            return Err("unsupported listener IPC directory path".into());
        }
        binds.push_str(&format!(
            " --bind={}:/run/agentcluster:norbind",
            ipc.display()
        ));
    }
    let links_dir = "/run/agentcluster-links";
    let env_file = format!("{links_dir}/{name}.env");
    fs::create_dir_all(links_dir)?;
    #[cfg(unix)]
    fs::set_permissions(links_dir, fs::Permissions::from_mode(0o700))?;
    fs::write(
        &env_file,
        environment_file(settings, llm_credential) + &output_env,
    )?;
    body.push_str(&format!("\nPRIVATE_NETWORK=0\nHOST_BRIDGE=\nHOST_ADDRESS=\nLOCAL_ADDRESS=\nNETWORK_NAMESPACE_PATH=/run/netns/{ns}\nEXTRA_NSPAWN_FLAGS=\"--drop-capability=CAP_NET_ADMIN,CAP_NET_RAW {binds} --bind-ro={env_file}:/opt/agentcluster.env\"\n"));
    fs::write(config, body)?;
    ensure(ip, bridge, &network.tenant_id)?;
    fs::write(marker(name), cidr)?;
    Ok(())
}

pub(super) fn verify(name: &str, cidr: &str) -> Result<(), RuntimeError> {
    let ns = namespace(address(cidr)?);
    let pid = command(
        "machinectl",
        &["show", name, "--property=Leader", "--value"],
    )?
    .parse::<u32>()?;
    let guest = fs::metadata(format!("/proc/{pid}/ns/net"))?;
    let expected = fs::metadata(format!("/run/netns/{ns}"))?;
    if (guest.dev(), guest.ino()) != (expected.dev(), expected.ino()) {
        return Err("wrong user network namespace".into());
    }
    Ok(())
}

pub(super) fn release(name: &str) -> Result<(), RuntimeError> {
    let _ = fs::remove_file(format!("/run/agentcluster-links/{name}.env"));
    let file = marker(name);
    if !file.try_exists()? {
        return Ok(());
    }
    let cidr = fs::read_to_string(&file)?;
    let _guard = lock(&cidr)?;
    let ns = namespace(address(&cidr)?);
    if PathBuf::from(format!("/run/netns/{ns}")).try_exists()?
        && command("ip", &["netns", "pids", &ns])?.is_empty()
    {
        command("ip", &["netns", "del", &ns])?;
    }
    fs::remove_file(file)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bridge_supplies_the_prefix_and_gateway() {
        let data = r#"[{"linkinfo":{"info_kind":"bridge"},"addr_info":[{"local":"10.247.0.1","prefixlen":24}]}]"#;
        let ip = address("10.247.0.16/32").unwrap();
        assert_eq!(
            bridge_network(data, ip).unwrap().to_string(),
            "10.247.0.1/24"
        );
        for invalid in ["10.247.0.0", "10.247.0.1", "10.247.0.255", "10.247.1.16"] {
            assert!(bridge_network(data, invalid.parse().unwrap()).is_err());
        }
    }

    #[test]
    fn environment_file_injects_only_for_runtime_mode() {
        use crate::blueprint::Package;
        use crate::scheduler::LlmWireApi;

        let pkg = |llm: &str| Package {
            files: [(
                "agent.nix".into(),
                format!(
                    r#"{{ pkgs, ... }}: {{
  schemaVersion = 1;
  metadata = {{ name = "env-test"; version = "1.0.0"; }};
  engine = {{ type = "codex"; package = pkgs.codex; executable = "codex"; }};
  llm = {{ {llm} }};
}}"#
                ),
            )]
            .into(),
        };
        let cred = ResolvedLlmCredential {
            credential_id: "cred_1".into(),
            api_url: "https://api.example.com/v1".into(),
            api_key: r#"sk-a"b$c`d\e"#.into(),
            wire_api: LlmWireApi::Chat,
            default_model: Some("gpt-5.2".into()),
        };

        let gw = pkg(r#"mode = "gateway";"#).preview().unwrap().settings;
        let gw_env = environment_file(&gw, Some(&cred));
        assert!(!gw_env.contains("OPENAI_API_KEY"));
        assert!(!gw_env.contains("AGENTCLUSTER_LLM_API_KEY"));

        let bi = pkg(r#"mode = "builtin";"#).preview().unwrap().settings;
        let bi_env = environment_file(&bi, Some(&cred));
        assert!(!bi_env.contains("OPENAI_API_KEY"));
        assert!(!bi_env.contains("AGENTCLUSTER_LLM_API_KEY"));

        let rt = pkg(r#"mode = "runtime";"#).preview().unwrap().settings;
        let rt_env = environment_file(&rt, Some(&cred));
        assert!(rt_env.contains("AGENTCLUSTER_LLM_API_URL=\"https://api.example.com/v1\"\n"));
        assert!(rt_env.contains("OPENAI_BASE_URL=\"https://api.example.com/v1\"\n"));
        assert!(rt_env.contains("AGENTCLUSTER_LLM_WIRE_API=\"chat\"\n"));
        assert!(rt_env.contains(r#"AGENTCLUSTER_LLM_API_KEY="sk-a\"b\$c\`d\\e""#));
        assert!(rt_env.contains(r#"OPENAI_API_KEY="sk-a\"b\$c\`d\\e""#));
    }
}
