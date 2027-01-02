//! Language-agnostic loopback fixture for external microservice integration suites.
//! The driver compares bytes against one known probe and never evaluates arbitrary input as code.
mod support;
use agentcluster::{
    application::{
        ApplicationPorts, NodeApplication,
        runtime::{
            CollectedArtifact, GuestProcess, GuestProcessControl, InstanceHandle,
            MaterializedProfile, Provision, ProvisionedRun, RuntimeDriver, RuntimeError,
            StdioProcess,
        },
    },
    concept::resources::Limits,
    implementation::{artifacts, blueprint, broker, http, object_transfer, sqlite, transport},
};
use futures_util::future::BoxFuture;
use std::{fs, path::PathBuf, process::Stdio, sync::Arc, time::Duration};

struct Probe(PathBuf);

struct ProbeControl(Arc<tokio::sync::Mutex<Option<u32>>>);

impl GuestProcessControl for ProbeControl {
    fn kill(&self) -> BoxFuture<'_, ()> {
        let slot = self.0.clone();
        Box::pin(async move {
            if let Some(pid) = slot.lock().await.take() {
                let _ = tokio::process::Command::new("kill")
                    .args(["-9", &pid.to_string()])
                    .status()
                    .await;
            }
        })
    }
}

impl RuntimeDriver for Probe {
    fn driver_kind(&self) -> &'static str {
        "probe"
    }

    fn provision(&self, req: Provision) -> Result<ProvisionedRun, RuntimeError> {
        let run_root = self.0.join("runs").join(&req.instance.instance_id);
        let out = run_root
            .join("out")
            .join("runs")
            .join(&req.run_id)
            .join("artifacts");
        fs::create_dir_all(&out)?;
        fs::write(
            self.0.join(&req.instance.container_name),
            out.to_str().unwrap(),
        )?;
        let work_dir = format!(
            "/workspace/out/{}/runs/{}",
            req.instance.container_name, req.run_id
        );
        Ok(ProvisionedRun {
            system_path: "/nix/store/fixture".into(),
            artifact_dir: format!("{work_dir}/artifacts"),
            work_dir,
            input_dir: "/workspace/inputs".into(),
            profile_dir: "/run/profiles".into(),
        })
    }

    fn spawn_stdio(&self, spec: &StdioProcess) -> std::io::Result<GuestProcess> {
        assert_eq!(spec.program, "bash");
        let output = fs::read_to_string(self.0.join(&spec.instance.container_name))?;
        let mut child = tokio::process::Command::new("sh")
            .args([
                "-c",
                r#"input=$(cat); test "$input" = 'echo verified > "$ARTIFACT_DIR/report.txt"' && echo verified > report.txt"#,
            ])
            .current_dir(output)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let pid = Arc::new(tokio::sync::Mutex::new(child.id()));
        let control = Arc::new(ProbeControl(pid.clone()));
        let wait = Box::pin(async move {
            let status = child.wait().await?;
            *pid.lock().await = None;
            Ok(status.code().unwrap_or(-1))
        });
        Ok(GuestProcess {
            stdin: Box::pin(stdin),
            stdout: Box::pin(stdout),
            stderr: Box::pin(stderr),
            wait,
            control,
        })
    }

    fn mount_profile(
        &self,
        _instance: &InstanceHandle,
        profile: &MaterializedProfile,
    ) -> Result<String, RuntimeError> {
        Ok(format!("/run/profiles/{}", profile.name))
    }

    fn unmount_profile(&self, _instance: &InstanceHandle, _name: &str) -> Result<(), RuntimeError> {
        Ok(())
    }

    fn collect_artifacts(
        &self,
        instance: &InstanceHandle,
        run_id: &str,
    ) -> Result<Vec<CollectedArtifact>, RuntimeError> {
        Ok(artifacts::collect_run_artifacts(
            &self.0,
            &instance.instance_id,
            run_id,
        )?)
    }

    fn destroy(&self, instance: &InstanceHandle) -> Result<(), RuntimeError> {
        let _ = fs::remove_dir_all(self.0.join("runs").join(&instance.instance_id));
        Ok(())
    }

    fn set_limits(&self, _: &InstanceHandle, _: Limits) -> Result<(), RuntimeError> {
        Ok(())
    }
}

#[tokio::test]
#[ignore = "launched by external integration tests only"]
async fn serve_probe() {
    let Ok(ready) = std::env::var("AC_FIXTURE_READY") else {
        return;
    };
    let tmp = support::SocketDir::create();
    let store = Arc::new(
        sqlite::SqliteStore::open(&tmp.0.join("node.db"), Some("10.247.0.16/28".into())).unwrap(),
    );
    let driver = Arc::new(Probe(tmp.0.clone()));
    let app = NodeApplication::start(
        "probe-node".into(),
        None,
        ApplicationPorts {
            leases: store.clone(),
            tenants: store.clone(),
            outbox: store.clone(),
            lifecycle: store,
            parser: Arc::new(blueprint::NixPackageParser),
            driver,
            transfer: Arc::new(object_transfer::HttpObjectTransfer),
            broker: Arc::new(broker::UnixCredentialBroker),
            outbox_transport: Arc::new(transport::DefaultOutboxTransport::default()),
        },
    )
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let router = http::router(app, std::env::var("AC_FIXTURE_TOKEN").unwrap());
    fs::write(&ready, format!("http://{}", listener.local_addr().unwrap())).unwrap();
    axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            for _ in 0..1200 {
                tokio::time::sleep(Duration::from_millis(100)).await;
                if !std::path::Path::new(&ready).exists() {
                    break;
                }
            }
        })
        .await
        .unwrap();
}
