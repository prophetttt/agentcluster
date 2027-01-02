//! 执行租约请求、交付凭据、运行状态、完成上传与隔离凭证引用动作。

use super::{
    Failure,
    artifact::{ArtifactUploadTarget, InputArtifact, MAX_INPUT_ARTIFACTS, PublishedArtifact},
    environment::Package,
    ids::{valid_id, valid_run_id},
    profile::{MAX_PROFILES_PER_RUN, MountedProfileView, ProfileMountInput},
    resources::Limits,
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeStats {
    pub active_executions: u32,
    pub running_instances: u32,
    pub preparing_instances: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EnvironmentInput {
    pub run_id: String,
    pub tenant_id: String,
    pub user_id: String,
    pub revision_id: String,
    pub package: Package,
    pub ttl_seconds: i64,
    #[serde(default)]
    pub limits: Option<Limits>,
    #[serde(default)]
    pub inputs: Vec<InputArtifact>,
    #[serde(default)]
    pub profiles: Vec<ProfileMountInput>,
}

impl EnvironmentInput {
    pub fn validate(&self) -> Result<(), Failure> {
        if !valid_id(&self.tenant_id)
            || !valid_id(&self.user_id)
            || !valid_id(&self.revision_id)
            || !valid_run_id(&self.run_id)
            || !(1..=3600).contains(&self.ttl_seconds)
            || self.inputs.len() > MAX_INPUT_ARTIFACTS
            || self.profiles.len() > MAX_PROFILES_PER_RUN
        {
            return Err(Failure::Invalid);
        }
        if let Some(limits) = self.limits {
            limits.validate_resize()?;
        }
        let mut mounts = HashSet::with_capacity(self.inputs.len());
        for input in &self.inputs {
            input.validate()?;
            if !mounts.insert(&input.mount_name) {
                return Err(Failure::Invalid);
            }
        }
        let mut profile_names = HashSet::with_capacity(self.profiles.len());
        for profile in &self.profiles {
            profile.validate()?;
            if !profile_names.insert(&profile.name) {
                return Err(Failure::Invalid);
            }
        }
        Ok(())
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvironmentLease {
    pub run_id: String,
    pub instance_id: String,
    pub container_name: String,
    pub driver: String,
    pub expires_at: i64,
    pub stdio_token: String,
    pub work_dir: String,
    pub artifact_dir: String,
    pub input_dir: String,
    pub profile_dir: String,
    pub stdio_mcp: Vec<String>,
    pub mounted_profiles: Vec<MountedProfileView>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvironmentStatus {
    pub run_id: String,
    pub instance_id: String,
    pub state: String,
    pub outcome: Option<String>,
    pub deadline: i64,
    pub artifacts: Vec<PublishedArtifact>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CompleteEnvironmentInput {
    #[serde(default)]
    pub output_upload: Option<ArtifactUploadTarget>,
}

impl CompleteEnvironmentInput {
    pub fn validate(&self) -> Result<(), Failure> {
        if let Some(ref target) = self.output_upload {
            target.validate()?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompleteEnvironmentResult {
    pub run_id: String,
    pub outcome: String,
    pub artifacts: Vec<PublishedArtifact>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LeaseIdentity {
    pub tenant_id: String,
    pub user_id: String,
    pub deadline: i64,
}

/// 隔离凭证服务操作请求：仅接受预签发的 `grant_...` 引用，禁止夹带原始密钥或自由命令。
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CredentialAction {
    pub grant_id: String,
    pub action: Action,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    BrowserFill,
    BrowserSession,
    CliOperation,
}

impl CredentialAction {
    pub fn validate(&self) -> Result<(), Failure> {
        if !valid_id(&self.grant_id) || !self.grant_id.starts_with("grant_") {
            return Err(Failure::Invalid);
        }
        Ok(())
    }
}
