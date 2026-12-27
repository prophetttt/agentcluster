//! Only pass identifiers and static stage names. Command arguments, stderr and
//! request bodies can contain credentials or tenant data.
use std::time::Instant;

pub(crate) struct StartupLog {
    context: String,
    stage: &'static str,
    started: Instant,
    since: Instant,
    finished: bool,
}

impl StartupLog {
    pub(crate) fn new(context: String, stage: &'static str) -> Self {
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

    pub(crate) fn next(&mut self, stage: &'static str) {
        self.emit("ok");
        self.since = Instant::now();
        self.stage = stage;
        self.emit("start");
    }

    pub(crate) fn finish(mut self, success: bool) {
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
