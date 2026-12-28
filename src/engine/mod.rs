//! Pluggable agent execution engine seam and runtime registry.
//!
//! Node scheduling, workspace fencing, container pooling, and credential delivery
//! are engine-agnostic. Concrete agent runtimes (such as [`codex::CodexEngine`])
//! implement [`AgentEngine`] and register in [`EngineRegistry`].
pub mod codex;

use crate::{blueprint::LlmMode, instance_runtime::RuntimeDriver};
use std::{collections::BTreeMap, future::Future, pin::Pin, sync::Arc};
use tokio::sync::watch;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Parameters for a single agent turn inside a leased container instance.
#[derive(Clone, Debug)]
pub struct TurnRequest {
    pub(crate) continuity: Option<Arc<crate::session::Continuity>>,
    pub run_id: String,
    pub container_name: String,
    pub executable: String,
    pub llm_mode: LlmMode,
    pub model: Option<String>,
    pub goal: String,
    pub shared_instance: bool,
}

/// Lightweight handle identifying a turn during post-turn or cancel teardown.
#[derive(Clone, Debug)]
pub struct TurnHandle {
    pub run_id: String,
    pub container_name: String,
    pub executable: String,
    pub shared_instance: bool,
}

impl TurnRequest {
    pub fn handle(&self) -> TurnHandle {
        TurnHandle {
            run_id: self.run_id.clone(),
            container_name: self.container_name.clone(),
            executable: self.executable.clone(),
            shared_instance: self.shared_instance,
        }
    }
}

/// Deep adapter seam for an in-container agent execution engine.
pub trait AgentEngine: Send + Sync {
    /// Engine type identifier matching `engine.type` in `agent.nix` (e.g. `"codex"`).
    fn engine_type(&self) -> &str;

    /// Validates whether `engine.executable` declared in `agent.nix` is supported.
    fn supports_executable(&self, executable: &str) -> bool {
        executable == self.engine_type()
    }

    /// Optional NixOS module source (`{ pkgs, bundle, settings }: ...`) baked into
    /// the guest system image when provisioning containers for this engine.
    fn nixos_service_module(&self) -> Option<&'static str> {
        None
    }

    /// Executes a single turn inside the running container and returns final text output.
    ///
    /// When `abort` transitions to `true` (cancellation or lease expiry), the engine
    /// should stop the in-flight turn as quickly as possible without disturbing
    /// sibling concurrent turns when `request.shared_instance` is `true`.
    fn execute_turn<'a>(
        &'a self,
        driver: &'a Arc<dyn RuntimeDriver>,
        request: &'a TurnRequest,
        abort: watch::Receiver<bool>,
    ) -> BoxFuture<'a, Result<String, String>>;

    /// Stops any per-run resources after [`execute_turn`](Self::execute_turn) finishes
    /// or when an active execution is cancelled externally.
    fn cleanup_turn<'a>(
        &'a self,
        driver: &'a Arc<dyn RuntimeDriver>,
        handle: &'a TurnHandle,
    ) -> BoxFuture<'a, Result<(), String>> {
        let _ = (driver, handle);
        Box::pin(async { Ok(()) })
    }
}

/// Registry mapping `engine.type` names in `agent.nix` to [`AgentEngine`] adapters.
#[derive(Clone, Default)]
pub struct EngineRegistry {
    engines: BTreeMap<String, Arc<dyn AgentEngine>>,
}

impl EngineRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns a registry pre-populated with built-in engine adapters (`codex`).
    pub fn with_defaults() -> Self {
        let mut registry = Self::new();
        registry.register(Arc::new(codex::CodexEngine));
        registry
    }

    pub fn register(&mut self, engine: Arc<dyn AgentEngine>) -> &mut Self {
        self.engines.insert(engine.engine_type().to_owned(), engine);
        self
    }

    pub fn get(&self, engine_type: &str) -> Option<Arc<dyn AgentEngine>> {
        self.engines.get(engine_type).cloned()
    }

    pub fn resolve(
        &self,
        engine_type: &str,
        executable: &str,
    ) -> Result<Arc<dyn AgentEngine>, String> {
        let Some(engine) = self.get(engine_type) else {
            return Err(format!("不支持的 Agent 引擎类型：{engine_type}"));
        };
        if !engine.supports_executable(executable) {
            return Err(format!(
                "Agent 引擎 {engine_type} 不支持可执行文件 {executable}"
            ));
        }
        Ok(engine)
    }
}
