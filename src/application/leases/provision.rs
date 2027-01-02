use super::{
    Arc, EnvironmentInput, EnvironmentLease, Failure, Grant, LeaseError, Leases, Reservation, ids,
    profiles::materialize_profile,
};
use crate::{
    application::{
        runtime::{HydratedInput, Provision, ProvisionedRun},
        startup::StartupLog,
    },
    concept::{
        artifact::{InputArtifact, MAX_INPUT_BYTES},
        profile::{MountedProfileView, ProfileMountInput},
    },
};
use std::{collections::BTreeMap, sync::Mutex};
use tokio::sync::watch;

impl Leases {
    pub async fn create(
        self: Arc<Self>,
        input: EnvironmentInput,
    ) -> Result<EnvironmentLease, LeaseError> {
        input.validate()?;
        let environment = self
            .parser
            .parse(&input.package)
            .map_err(|_| Failure::Invalid)?;
        let inputs = input.inputs.clone();
        let profiles = input.profiles.clone();
        let token = ids::random_hex(32).map_err(|_| Failure::Storage)?;
        let prepared = self.store.reserve(input, environment)?;
        // 独立任务持有预留所有权，即使调用方中途断开 HTTP 连接也能完整收敛状态。
        tokio::spawn(self.provision(prepared, inputs, profiles, token))
            .await
            .map_err(|_| Failure::Storage)?
    }

    async fn hydrate_inputs(
        &self,
        inputs: &[InputArtifact],
    ) -> Result<Vec<HydratedInput>, LeaseError> {
        let mut hydrated = Vec::with_capacity(inputs.len());
        for item in inputs {
            let limit = item.size_bytes.unwrap_or(MAX_INPUT_BYTES);
            let bytes = self
                .transfer
                .get_bytes(&item.download_url, &item.headers, limit)
                .await
                .map_err(|_| LeaseError::Unavailable("拉取只读输入产物失败"))?;
            if let Some(expected_len) = item.size_bytes
                && bytes.len() as u64 != expected_len
            {
                return Err(LeaseError::Validation("输入产物大小与声明不符"));
            }
            if ids::sha256_hex(&bytes) != item.sha256 {
                return Err(LeaseError::Validation("输入产物 SHA-256 校验失败"));
            }
            hydrated.push(HydratedInput {
                mount_name: item.mount_name.clone(),
                sha256: item.sha256.clone(),
                bytes,
            });
        }
        Ok(hydrated)
    }

    async fn provision(
        self: Arc<Self>,
        prepared: Reservation,
        raw_inputs: Vec<InputArtifact>,
        raw_profiles: Vec<ProfileMountInput>,
        token: String,
    ) -> Result<EnvironmentLease, LeaseError> {
        let Reservation {
            run_id,
            instance,
            revision_id,
            environment,
            network,
            limits,
            deadline,
        } = prepared;
        let mut log = StartupLog::new(format!("run={run_id} scope=environment"), "hydrate");
        let tools = environment.stdio_mcp.clone();

        let hydrated_inputs = match self.hydrate_inputs(&raw_inputs).await {
            Ok(v) => v,
            Err(err) => {
                let _ = self.store.provision_failed(
                    &run_id,
                    &instance.instance_id,
                    "input hydration failed",
                );
                log.finish(false);
                self.notify_end();
                return Err(err);
            }
        };

        let mut materialized_profiles = Vec::with_capacity(raw_profiles.len());
        for profile in &raw_profiles {
            match materialize_profile(self.transfer.as_ref(), profile).await {
                Ok(m) => materialized_profiles.push(m),
                Err(err) => {
                    let _ = self.store.provision_failed(
                        &run_id,
                        &instance.instance_id,
                        "profile hydration failed",
                    );
                    log.finish(false);
                    self.notify_end();
                    return Err(err);
                }
            }
        }

        log.next("provision");
        let driver = self.driver.clone();
        let req = Provision {
            instance: instance.clone(),
            run_id: run_id.clone(),
            environment,
            limits,
            network,
            inputs: hydrated_inputs,
            profiles: materialized_profiles.clone(),
        };
        let provisioned = tokio::task::spawn_blocking(move || driver.provision(req)).await;

        let provisioned_run = match provisioned {
            Ok(Ok(ProvisionedRun {
                system_path,
                work_dir,
                artifact_dir,
                input_dir,
                profile_dir,
            })) => {
                log.next("activate");
                match self.store.activate(
                    &run_id,
                    &instance.instance_id,
                    &revision_id,
                    &system_path,
                    deadline,
                ) {
                    Ok(()) => Ok((work_dir, artifact_dir, input_dir, profile_dir)),
                    Err(err) => Err(LeaseError::from(err)),
                }
            }
            failure => {
                let reason = match failure {
                    Ok(Err(e)) => e.to_string(),
                    _ => "provisioning task aborted".to_owned(),
                };
                eprintln!("environment startup failed run={run_id}: {reason}");
                self.store
                    .provision_failed(&run_id, &instance.instance_id, &reason)?;
                Err(LeaseError::Unavailable("环境构建或启动失败"))
            }
        };
        log.finish(provisioned_run.is_ok());
        let (work_dir, artifact_dir, input_dir, profile_dir) = match provisioned_run {
            Ok(paths) => paths,
            Err(err) => {
                self.notify_end();
                return Err(err);
            }
        };

        let now = ids::now_secs();
        let mut mounted_map = BTreeMap::new();
        for p in &materialized_profiles {
            let view = MountedProfileView {
                name: p.name.clone(),
                mount_path: format!("{profile_dir}/{}", p.name),
                read_only: p.read_only,
                mounted_at: now,
            };
            mounted_map.insert(p.name.clone(), view);
        }
        let mounted_profiles: Vec<MountedProfileView> = mounted_map.values().cloned().collect();
        let stdio_mcp = tools.iter().map(|m| m.name.clone()).collect();
        {
            let mut grants = self.lock()?;
            if !self.store.active(&run_id) {
                return Err(LeaseError::Conflict("租约已失效"));
            }
            let (revoked_tx, _) = watch::channel(false);
            grants.insert(
                run_id.clone(),
                Arc::new(Grant {
                    digest: ids::sha256_hex(token.as_bytes()),
                    deadline,
                    directory: work_dir.clone(),
                    artifact_dir: artifact_dir.clone(),
                    tools,
                    instance: instance.clone(),
                    revoked_tx,
                    profiles: Mutex::new(mounted_map),
                }),
            );
        }

        Ok(EnvironmentLease {
            run_id,
            instance_id: instance.instance_id,
            container_name: instance.container_name,
            driver: self.driver.driver_kind().to_owned(),
            expires_at: deadline,
            stdio_token: token,
            work_dir,
            artifact_dir,
            input_dir,
            profile_dir,
            stdio_mcp,
            mounted_profiles,
        })
    }
}
