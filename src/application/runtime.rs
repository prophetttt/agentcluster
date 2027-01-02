//! 运行时驱动、后端无关进程流（nspawn / Firecracker vsock）、对象传输与环境包解析端口。

use crate::concept::{
    environment::{Environment, Package},
    network::UserNetwork,
    resources::Limits,
};
use futures_util::future::BoxFuture;
use std::{collections::BTreeMap, error::Error, pin::Pin, sync::Arc};
use tokio::io::{AsyncRead, AsyncWrite};

pub type RuntimeError = Box<dyn Error + Send + Sync>;

/// 单次 Run 实例句柄。对 nspawn 表示容器标识，对 Firecracker 表示 microVM 标识。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstanceHandle {
    pub instance_id: String,
    pub container_name: String,
}

/// 经节点拉取并通过 SHA-256 校验后的只读输入产物字节。
#[derive(Clone, Debug)]
pub struct HydratedInput {
    pub mount_name: String,
    pub sha256: String,
    pub bytes: Vec<u8>,
}

/// 经内存物化的用户授权 Profile 文件集合，严禁落入节点持久存储。
#[derive(Clone, Debug)]
pub struct MaterializedProfile {
    pub name: String,
    pub read_only: bool,
    pub files: BTreeMap<String, Vec<u8>>,
}

/// 节点从 `$ARTIFACT_DIR` 采集并完成单遍哈希的最终产物。
#[derive(Clone, Debug)]
pub struct CollectedArtifact {
    pub original_name: String,
    pub sha256: String,
    pub media_type: String,
    pub size_bytes: u64,
    pub bytes: Vec<u8>,
}

pub struct Provision {
    pub instance: InstanceHandle,
    pub run_id: String,
    pub environment: Environment,
    pub limits: Limits,
    pub network: UserNetwork,
    pub inputs: Vec<HydratedInput>,
    pub profiles: Vec<MaterializedProfile>,
}

/// 实例启动就绪后返回给租约层的容器/VM 内逻辑路径。
#[derive(Clone, Debug)]
pub struct ProvisionedRun {
    pub system_path: String,
    pub work_dir: String,
    pub artifact_dir: String,
    pub input_dir: String,
    pub profile_dir: String,
}

pub struct StdioProcess {
    pub instance: InstanceHandle,
    pub unit: String,
    pub directory: String,
    pub artifact_dir: String,
    pub program: String,
    pub args: Vec<String>,
    pub seconds: i64,
}

/// 后端无关的客体进程控制句柄（nspawn 停 systemd unit，Firecracker 通过 vsock 终止进程）。
pub trait GuestProcessControl: Send + Sync {
    fn kill(&self) -> BoxFuture<'_, ()>;
}

/// 后端无关的双向 stdio 进程流，解耦 WebSocket 桥接与具体虚拟化/容器后端。
pub struct GuestProcess {
    pub stdin: Pin<Box<dyn AsyncWrite + Send>>,
    pub stdout: Pin<Box<dyn AsyncRead + Send>>,
    pub stderr: Pin<Box<dyn AsyncRead + Send>>,
    pub wait: BoxFuture<'static, std::io::Result<i32>>,
    pub control: Arc<dyn GuestProcessControl>,
}

pub trait RuntimeDriver: Send + Sync {
    /// 驱动标识，如 `"nspawn"` 或 `"firecracker"`。
    fn driver_kind(&self) -> &'static str {
        "nspawn"
    }

    /// 仅在隔离环境内拉起进程，严禁回退到宿主机本地执行。
    fn spawn_stdio(&self, _spec: &StdioProcess) -> std::io::Result<GuestProcess> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    fn provision(&self, request: Provision) -> Result<ProvisionedRun, RuntimeError>;

    fn set_limits(&self, instance: &InstanceHandle, limits: Limits) -> Result<(), RuntimeError>;

    /// 运行中动态挂载用户显式允许的 Profile（nspawn 写入宿主 tmpfs，Firecracker 经 vsock 写入 VM tmpfs）。
    fn mount_profile(
        &self,
        _instance: &InstanceHandle,
        _profile: &MaterializedProfile,
    ) -> Result<String, RuntimeError> {
        Err("profile mount unsupported by runtime driver".into())
    }

    /// 运行中即时撤销并清理已挂载的 Profile。
    fn unmount_profile(&self, _instance: &InstanceHandle, _name: &str) -> Result<(), RuntimeError> {
        Err("profile unmount unsupported by runtime driver".into())
    }

    /// 仅收集 `$ARTIFACT_DIR` 下的最终产物（绝不收集临时工作目录）。
    fn collect_artifacts(
        &self,
        _instance: &InstanceHandle,
        _run_id: &str,
    ) -> Result<Vec<CollectedArtifact>, RuntimeError> {
        Ok(Vec::new())
    }

    /// 销毁容器或 microVM，并彻底清理本次 Run 的全部临时输入、Profile 与 scratch 数据。
    fn destroy(&self, instance: &InstanceHandle) -> Result<(), RuntimeError>;
}

/// 语言无关的对象存储 / HTTP 传输端口（输入下载、Profile 拉取、最终产物上传到用户 S3）。
pub trait ObjectTransfer: Send + Sync {
    fn get_bytes<'a>(
        &'a self,
        url: &'a str,
        headers: &'a BTreeMap<String, String>,
        max_bytes: u64,
    ) -> BoxFuture<'a, Result<Vec<u8>, RuntimeError>>;

    fn put_bytes<'a>(
        &'a self,
        url: &'a str,
        headers: &'a BTreeMap<String, String>,
        content_type: &'a str,
        sha256: &'a str,
        body: &'a [u8],
    ) -> BoxFuture<'a, Result<(), RuntimeError>>;
}

pub trait PackageParser: Send + Sync {
    fn parse(&self, package: &Package) -> Result<Environment, String>;
}
