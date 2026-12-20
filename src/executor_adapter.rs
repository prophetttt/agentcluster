//! Contract for a specialist execution process.
//!
//! This module is intentionally independent of the current HTTP worker. The
//! `MemoryExecutor` exercises orchestration behavior only. It never calls a
//! model, MCP server, shell, or the user's planned Codex fork.

use std::collections::HashMap;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TaskInput {
    pub task_id: String,
    pub run_id: String,
    pub goal: String,
    pub artifact_refs: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EventKind {
    Started,
    ToolRequested { name: String },
    ToolReturned { name: String },
    Completed,
    Stopped,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExecutionEvent {
    pub sequence: u64,
    pub kind: EventKind,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TaskResult {
    pub summary: String,
    pub artifact_refs: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Capabilities {
    pub resume_session: bool,
    pub mcp_tools: bool,
    pub dynamic_model_binding: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AdapterError {
    DuplicateRun,
    UnknownRun,
    NotRunning,
    AlreadyStopped,
    ResumeUnsupported,
}

pub trait ExecutionAdapter {
    fn capabilities(&self) -> Capabilities;
    fn submit(&mut self, task: TaskInput) -> Result<(), AdapterError>;
    fn events_since(
        &self,
        run_id: &str,
        sequence: u64,
    ) -> Result<Vec<ExecutionEvent>, AdapterError>;
    fn result(&self, run_id: &str) -> Result<Option<TaskResult>, AdapterError>;
    fn stop(&mut self, run_id: &str) -> Result<(), AdapterError>;
    fn resume(&mut self, run_id: &str) -> Result<(), AdapterError>;
}

#[derive(Default)]
pub struct MemoryExecutor {
    runs: HashMap<String, MemoryRun>,
}

struct MemoryRun {
    events: Vec<ExecutionEvent>,
    result: Option<TaskResult>,
    stopped: bool,
}

impl MemoryExecutor {
    pub fn mock_tool_call(&mut self, run_id: &str, tool: &str) -> Result<(), AdapterError> {
        let run = self.runs.get_mut(run_id).ok_or(AdapterError::UnknownRun)?;
        if run.stopped || run.result.is_some() {
            return Err(AdapterError::NotRunning);
        }
        run.push(EventKind::ToolRequested { name: tool.into() });
        run.push(EventKind::ToolReturned { name: tool.into() });
        Ok(())
    }

    pub fn complete(&mut self, run_id: &str, result: TaskResult) -> Result<(), AdapterError> {
        let run = self.runs.get_mut(run_id).ok_or(AdapterError::UnknownRun)?;
        if run.stopped || run.result.is_some() {
            return Err(AdapterError::NotRunning);
        }
        run.result = Some(result);
        run.push(EventKind::Completed);
        Ok(())
    }
}

impl MemoryRun {
    fn push(&mut self, kind: EventKind) {
        self.events.push(ExecutionEvent {
            sequence: self.events.len() as u64 + 1,
            kind,
        });
    }
}

impl ExecutionAdapter for MemoryExecutor {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            resume_session: false,
            mcp_tools: false,
            dynamic_model_binding: false,
        }
    }

    fn submit(&mut self, task: TaskInput) -> Result<(), AdapterError> {
        if self.runs.contains_key(&task.run_id) {
            return Err(AdapterError::DuplicateRun);
        }
        let mut run = MemoryRun {
            events: Vec::new(),
            result: None,
            stopped: false,
        };
        run.push(EventKind::Started);
        self.runs.insert(task.run_id, run);
        Ok(())
    }

    fn events_since(
        &self,
        run_id: &str,
        sequence: u64,
    ) -> Result<Vec<ExecutionEvent>, AdapterError> {
        let run = self.runs.get(run_id).ok_or(AdapterError::UnknownRun)?;
        Ok(run
            .events
            .iter()
            .filter(|event| event.sequence > sequence)
            .cloned()
            .collect())
    }

    fn result(&self, run_id: &str) -> Result<Option<TaskResult>, AdapterError> {
        Ok(self
            .runs
            .get(run_id)
            .ok_or(AdapterError::UnknownRun)?
            .result
            .clone())
    }

    fn stop(&mut self, run_id: &str) -> Result<(), AdapterError> {
        let run = self.runs.get_mut(run_id).ok_or(AdapterError::UnknownRun)?;
        if run.stopped {
            return Err(AdapterError::AlreadyStopped);
        }
        if run.result.is_some() {
            return Err(AdapterError::NotRunning);
        }
        run.stopped = true;
        run.push(EventKind::Stopped);
        Ok(())
    }

    fn resume(&mut self, run_id: &str) -> Result<(), AdapterError> {
        self.runs.get(run_id).ok_or(AdapterError::UnknownRun)?;
        Err(AdapterError::ResumeUnsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_events_and_result_are_readable_by_cursor() {
        let mut executor = MemoryExecutor::default();
        executor
            .submit(TaskInput {
                task_id: "task-1".into(),
                run_id: "run-1".into(),
                goal: "produce a design".into(),
                artifact_refs: vec![],
            })
            .unwrap();
        executor.mock_tool_call("run-1", "figma.create").unwrap();
        executor
            .complete(
                "run-1",
                TaskResult {
                    summary: "design ready".into(),
                    artifact_refs: vec!["design:1".into()],
                },
            )
            .unwrap();
        assert_eq!(executor.events_since("run-1", 1).unwrap().len(), 3);
        assert_eq!(
            executor.result("run-1").unwrap().unwrap().artifact_refs,
            vec!["design:1"]
        );
        assert_eq!(executor.stop("run-1"), Err(AdapterError::NotRunning));
    }

    #[test]
    fn stop_blocks_late_completion_and_resume_is_not_claimed() {
        let mut executor = MemoryExecutor::default();
        executor
            .submit(TaskInput {
                task_id: "task-2".into(),
                run_id: "run-2".into(),
                goal: "test".into(),
                artifact_refs: vec![],
            })
            .unwrap();
        executor.stop("run-2").unwrap();
        assert_eq!(
            executor.complete(
                "run-2",
                TaskResult {
                    summary: "late".into(),
                    artifact_refs: vec![],
                }
            ),
            Err(AdapterError::NotRunning)
        );
        assert_eq!(
            executor.resume("run-2"),
            Err(AdapterError::ResumeUnsupported)
        );
        assert!(!executor.capabilities().resume_session);
        assert!(!executor.capabilities().mcp_tools);
    }
}
