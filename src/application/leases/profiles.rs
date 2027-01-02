//! 租约运行中动态挂载、列举与即时撤销用户授权 Profile 的用例。

use super::{LeaseError, Leases, ids};
use crate::{
    application::runtime::{MaterializedProfile, ObjectTransfer},
    concept::profile::{
        MAX_INLINE_PROFILE_BYTES, MAX_PROFILES_PER_RUN, MountedProfileView, ProfileMountInput,
        ProfileSource, valid_profile_name,
    },
};
use std::{collections::BTreeMap, sync::Arc};

pub(super) async fn materialize_profile(
    transfer: &dyn ObjectTransfer,
    input: &ProfileMountInput,
) -> Result<MaterializedProfile, LeaseError> {
    let mut files = BTreeMap::new();
    match &input.source {
        ProfileSource::InlineFiles { files: raw } => {
            for (path, content) in raw {
                files.insert(path.clone(), content.as_bytes().to_vec());
            }
        }
        ProfileSource::HttpGet {
            url,
            sha256,
            headers,
            file_name,
        } => {
            let bytes = transfer
                .get_bytes(url, headers, MAX_INLINE_PROFILE_BYTES as u64)
                .await
                .map_err(|_| LeaseError::Unavailable("拉取授权 Profile 失败"))?;
            if let Some(expected) = sha256
                && ids::sha256_hex(&bytes) != *expected
            {
                return Err(LeaseError::Validation("授权 Profile SHA-256 校验失败"));
            }
            let name = file_name.as_deref().unwrap_or("profile.json").to_owned();
            files.insert(name, bytes);
        }
    }
    Ok(MaterializedProfile {
        name: input.name.clone(),
        read_only: input.read_only,
        files,
    })
}

impl Leases {
    pub fn list_profiles(&self, run: &str) -> Result<Vec<MountedProfileView>, LeaseError> {
        let grant = self
            .lock()?
            .get(run)
            .cloned()
            .ok_or(LeaseError::Conflict("无活动租约"))?;
        if !self.store.active(run) {
            return Err(LeaseError::Conflict("租约已失效"));
        }
        let profiles = grant
            .profiles
            .lock()
            .map_err(|_| LeaseError::State(crate::concept::Failure::Storage))?;
        Ok(profiles.values().cloned().collect())
    }

    pub async fn mount_profile(
        self: Arc<Self>,
        run: String,
        name: String,
        input: ProfileMountInput,
    ) -> Result<MountedProfileView, LeaseError> {
        if !valid_profile_name(&name) || input.name != name || input.validate().is_err() {
            return Err(LeaseError::Validation("无效的 Profile 挂载声明"));
        }
        let permit = self.operation_permit(&run)?;
        {
            let profiles = permit
                .grant()
                .profiles
                .lock()
                .map_err(|_| LeaseError::State(crate::concept::Failure::Storage))?;
            if !profiles.contains_key(&name) && profiles.len() >= MAX_PROFILES_PER_RUN {
                return Err(LeaseError::Conflict("已达到单 Run Profile 挂载上限"));
            }
        }
        let materialized = materialize_profile(self.transfer.as_ref(), &input).await?;
        let driver = self.driver.clone();
        let instance = permit.grant().instance.clone();
        let read_only = materialized.read_only;
        let mount_path =
            tokio::task::spawn_blocking(move || driver.mount_profile(&instance, &materialized))
                .await
                .map_err(|_| LeaseError::State(crate::concept::Failure::Storage))?
                .map_err(|_| LeaseError::Unavailable("动态挂载 Profile 失败"))?;
        let view = MountedProfileView {
            name: name.clone(),
            mount_path,
            read_only,
            mounted_at: ids::now_secs(),
        };
        let mut profiles = permit
            .grant()
            .profiles
            .lock()
            .map_err(|_| LeaseError::State(crate::concept::Failure::Storage))?;
        profiles.insert(name, view.clone());
        Ok(view)
    }

    pub async fn unmount_profile(
        self: Arc<Self>,
        run: String,
        name: String,
    ) -> Result<(), LeaseError> {
        if !valid_profile_name(&name) {
            return Err(LeaseError::Validation("无效的 Profile 名称"));
        }
        let permit = self.operation_permit(&run)?;
        let driver = self.driver.clone();
        let instance = permit.grant().instance.clone();
        let target = name.clone();
        tokio::task::spawn_blocking(move || driver.unmount_profile(&instance, &target))
            .await
            .map_err(|_| LeaseError::State(crate::concept::Failure::Storage))?
            .map_err(|_| LeaseError::Unavailable("撤销 Profile 挂载失败"))?;
        let mut profiles = permit
            .grant()
            .profiles
            .lock()
            .map_err(|_| LeaseError::State(crate::concept::Failure::Storage))?;
        profiles.remove(&name);
        Ok(())
    }
}
