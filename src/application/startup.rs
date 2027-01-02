//! 结构化启动阶段耗时记录。仅允许传入标识符和静态阶段名，严禁记录原始参数或 stderr。

use std::time::Instant;

pub struct StartupLog {
    context: String,
    stage: &'static str,
    started: Instant,
    since: Instant,
    finished: bool,
}

impl StartupLog {
    pub fn new(context: String, stage: &'static str) -> Self {
        let started = Instant::now();
        let log = Self {
            context,
            stage,
            started,
            since: started,
            finished: false,
        };
        log.emit("start");
        log
    }

    fn emit(&self, event: &str) {
        let now = Instant::now();
        eprintln!(
            "instance_startup {} stage={} event={} elapsed_ms={} total_ms={}",
            self.context,
            self.stage,
            event,
            now.duration_since(self.since).as_millis(),
            now.duration_since(self.started).as_millis()
        );
    }

    pub fn next(&mut self, stage: &'static str) {
        self.emit("ok");
        self.since = Instant::now();
        self.stage = stage;
        self.emit("start");
    }

    pub fn finish(mut self, success: bool) {
        self.emit(if success { "ok" } else { "failed" });
        self.finished = true;
    }
}

impl Drop for StartupLog {
    fn drop(&mut self) {
        if !self.finished {
            if self.stage == "provision" && !std::thread::panicking() {
                self.emit("provision_wait_dropped");
            } else {
                self.emit("failed_or_aborted");
            }
        }
    }
}
