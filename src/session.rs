//! Node-local, single-writer Codex checkpoints. Never open guest paths as host root.
use crate::problem::Problem;
use ring::{
    aead,
    rand::{SecureRandom, SystemRandom},
};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs,
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, OnceLock},
};

const LIMIT: usize = 16 * 1024 * 1024;
type Result<T> = std::result::Result<T, &'static str>;
#[derive(Serialize, Deserialize)]
struct Snapshot {
    thread: String,
    relative: String,
    history: String,
    turn: String,
}

pub(crate) struct Continuity {
    id: String,
    version: i64,
    key: aead::LessSafeKey,
    prior: Option<Snapshot>,
    next: OnceLock<Vec<u8>>,
    machine: String,
    home: PathBuf,
}

impl std::fmt::Debug for Continuity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Continuity")
            .field("version", &self.version)
            .finish_non_exhaustive()
    }
}

// Called under the SQLite writer lock. Never replace a missing key on resume.
fn node_key(root: &Path, create: bool) -> Result<aead::LessSafeKey> {
    let path = root.join(".codex-session-key");
    let bytes = match fs::read(&path) {
        Ok(key) => key,
        Err(e) if create && e.kind() == std::io::ErrorKind::NotFound => {
            let mut key = vec![0; 32];
            SystemRandom::new()
                .fill(&mut key)
                .map_err(|_| "session key generation failed")?;
            let mut file = fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(path)
                .map_err(|_| "session key creation failed")?;
            file.write_all(&key)
                .and_then(|_| file.sync_all())
                .and_then(|_| fs::File::open(root)?.sync_all())
                .map_err(|_| "session key save failed")?;
            key
        }
        _ => return Err("session key unavailable"),
    };
    aead::UnboundKey::new(&aead::AES_256_GCM, &bytes)
        .map(aead::LessSafeKey::new)
        .map_err(|_| "invalid session key")
}

fn aad(id: &str, version: i64) -> aead::Aad<String> {
    aead::Aad::from(format!("codex-v1/{id}/{version}"))
}

impl Continuity {
    pub fn load(
        db: &Connection,
        run: &str,
        machine: &str,
        root: Option<&Path>,
    ) -> std::result::Result<Option<Arc<Self>>, Problem> {
        let Some(id) = db
            .query_row(
                "SELECT session_id FROM executions WHERE run_id=?1",
                [run],
                |r| r.get::<_, Option<String>>(0),
            )
            .map_err(|_| Problem::internal())?
        else {
            return Ok(None);
        };
        let (version, blob) = db
            .query_row(
                "SELECT s.version,s.checkpoint FROM codex_sessions s
             JOIN executions e ON e.session_id=s.session_id AND e.session_version=s.version
             WHERE e.run_id=?1",
                [run],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|_| Problem::internal())?;
        let key = node_key(root.ok_or_else(Problem::internal)?, version == 0)
            .map_err(Problem::unavailable)?;
        Self::open(
            id,
            version,
            blob,
            key,
            machine.into(),
            format!("/run/ac-{run}").into(),
        )
        .map(|c| Some(Arc::new(c)))
        .map_err(Problem::unavailable)
    }
    fn open(
        id: String,
        version: i64,
        blob: Option<Vec<u8>>,
        key: aead::LessSafeKey,
        machine: String,
        home: PathBuf,
    ) -> Result<Self> {
        let prior = match blob {
            None if version == 0 => None,
            Some(mut bytes) if version > 0 && bytes.len() > 12 => {
                let (nonce, data) = bytes.split_at_mut(12);
                let plain = key
                    .open_in_place(
                        aead::Nonce::try_assume_unique_for_key(nonce)
                            .map_err(|_| "invalid session nonce")?,
                        aad(&id, version),
                        data,
                    )
                    .map_err(|_| "session authentication failed")?;
                Some(serde_json::from_slice(plain).map_err(|_| "invalid session checkpoint")?)
            }
            _ => return Err("missing session checkpoint"),
        };
        Ok(Self {
            id,
            version,
            key,
            prior,
            next: OnceLock::new(),
            machine,
            home,
        })
    }

    pub fn commit(&self, db: &Connection) -> rusqlite::Result<()> {
        let blob = self
            .next
            .get()
            .ok_or(rusqlite::Error::QueryReturnedNoRows)?;
        if db.execute(
            "UPDATE codex_sessions SET version=version+1, checkpoint=?3
             WHERE session_id=?1 AND version=?2",
            params![self.id, self.version, blob],
        )? != 1
        {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }
        Ok(())
    }

    pub fn verify_resume(&self, thread: &Value) -> Result<()> {
        if let Some(saved) = &self.prior {
            let last = thread["turns"].as_array().and_then(|turns| turns.last());
            if thread["id"] != saved.thread
                || last.is_none_or(|t| t["id"] != saved.turn || t["status"] != "completed")
            {
                return Err("Codex resumed history does not match the checkpoint");
            }
        }
        Ok(())
    }

    pub fn thread(&self) -> Option<&str> {
        self.prior.as_ref().map(|s| s.thread.as_str())
    }

    fn path(&self, relative: &str, thread: &str) -> Result<PathBuf> {
        let parts: Vec<_> = relative.split('/').collect();
        if parts.len() != 4
            || !parts[..3]
                .iter()
                .zip([4, 2, 2])
                .all(|(s, n)| s.len() == n && s.bytes().all(|b| b.is_ascii_digit()))
            || thread.len() != 36
            || !thread.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
            || !parts[3].starts_with("rollout-")
            || !parts[3].ends_with(&format!("-{thread}.jsonl"))
            || !parts[3]
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b))
        {
            return Err("invalid Codex rollout path");
        }
        Ok(self.home.join("sessions").join(relative))
    }

    // Use the same UID and mount namespace as Codex, including privateUsers mappings.
    fn transfer(&self, path: &Path, input: Option<&str>) -> Result<Vec<u8>> {
        let mut command = Command::new("systemd-run");
        command.arg(format!("--machine={}", self.machine)).args([
            "--quiet",
            "--wait",
            "--collect",
            "--pipe",
            "--uid=agent",
            "--property=RuntimeMaxSec=15s",
            "--expand-environment=no",
            "--setenv=PATH=/run/current-system/sw/bin",
            "--",
            "/run/current-system/sw/bin/bash",
        ]);
        #[cfg(test)]
        if self.machine.is_empty() {
            command = Command::new("bash");
        }
        let script = if input.is_some() {
            r#"set -euC; umask 077; mkdir -p -- "${1%/*}"; test "$(realpath -- "${1%/*}")" = "${1%/*}"; cat > "$1""#
        } else {
            r#"set -eu; test -f "$1"; test "$(realpath -- "$1")" = "$1"; test "$(find "$1" -type f -links 1 -print)" = "$1"; head -c "$2" -- "$1""#
        };
        let mut child = command
            .args(["-c", script, "--"])
            .arg(path)
            .arg((LIMIT + 1).to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| "session transfer start failed")?;
        let mut stdin = child.stdin.take().ok_or("missing session pipe")?;
        let written = stdin.write_all(input.unwrap_or_default().as_bytes());
        drop(stdin);
        let out = child
            .wait_with_output()
            .map_err(|_| "session transfer failed")?;
        if !out.status.success() || written.is_err() {
            return Err("session transfer failed");
        }
        if out.stdout.len() > LIMIT {
            return Err("Codex rollout exceeds 16 MiB");
        }
        Ok(out.stdout)
    }
    pub fn restore(&self) -> Result<()> {
        if let Some(s) = &self.prior {
            self.transfer(&self.path(&s.relative, &s.thread)?, Some(&s.history))?;
        }
        Ok(())
    }

    pub fn capture(&self, path: &str, thread: &str, turn: &str) -> Result<()> {
        let relative = Path::new(path)
            .strip_prefix(self.home.join("sessions"))
            .ok()
            .and_then(Path::to_str)
            .ok_or("unexpected Codex home")?;
        let file = self.path(relative, thread)?;
        // The app-server notification may race the final rollout flush.
        let mut retries = 3;
        let history = loop {
            let data = self.transfer(&file, None)?;
            if let Some(prior) = &self.prior
                && (!data.starts_with(prior.history.as_bytes()) || prior.turn == turn)
            {
                return Err("Codex checkpoint history mismatch");
            }
            match filter(&data, thread, turn) {
                Ok(history) => break history,
                Err("Codex rollout incomplete" | "invalid rollout record") if retries > 0 => {
                    retries -= 1;
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                Err(e) => return Err(e),
            }
        };
        let snapshot = Snapshot {
            thread: thread.into(),
            relative: relative.into(),
            history,
            turn: turn.into(),
        };
        let mut data = serde_json::to_vec(&snapshot).map_err(|_| "session encoding failed")?;
        let mut nonce = [0; 12];
        SystemRandom::new()
            .fill(&mut nonce)
            .map_err(|_| "session nonce generation failed")?;
        self.key
            .seal_in_place_append_tag(
                aead::Nonce::assume_unique_for_key(nonce),
                aad(&self.id, self.version + 1),
                &mut data,
            )
            .map_err(|_| "session encryption failed")?;
        let mut blob = nonce.to_vec();
        blob.extend(data);
        self.next
            .set(blob)
            .map_err(|_| "duplicate session checkpoint")
    }
    #[cfg(test)]
    pub fn local_guest(&mut self, home: &Path) {
        self.machine.clear();
        self.home = home.to_owned();
    }
    #[cfg(test)]
    pub fn local(root: &Path, home: &Path, previous: Option<&Self>) -> Self {
        Self::open(
            "test".into(),
            previous.map_or(0, |s| s.version + 1),
            previous.map(|s| s.next.get().unwrap().clone()),
            node_key(root, previous.is_none()).unwrap(),
            String::new(),
            home.into(),
        )
        .unwrap()
    }
}

// Only conversation messages and turn boundaries survive. Omit reasoning, tool I/O,
// runtime configuration, credentials and the rest of CODEX_HOME.
fn filter(data: &[u8], thread: &str, turn: &str) -> Result<String> {
    let mut history = String::new();
    let mut complete = false;
    let mut user = false;
    let mut assistant = false;
    for (i, line) in std::str::from_utf8(data)
        .map_err(|_| "invalid rollout encoding")?
        .lines()
        .enumerate()
    {
        let mut row: Value = serde_json::from_str(line).map_err(|_| "invalid rollout record")?;
        let p = &row["payload"];
        let kind = row["type"].as_str();
        if i == 0 && (kind != Some("session_meta") || p["id"] != thread) {
            return Err("Codex thread mismatch");
        }
        match kind {
            Some("session_meta") if i == 0 => {
                if let Some(meta) = row["payload"].as_object_mut() {
                    meta.retain(|k, _| {
                        matches!(
                            k.as_str(),
                            "id" | "timestamp"
                                | "cwd"
                                | "originator"
                                | "cli_version"
                                | "source"
                                | "model_provider"
                                | "base_instructions"
                        )
                    });
                }
            }
            Some("event_msg") if p["type"] == "task_started" => {
                user = false;
                assistant = false;
                complete = false;
            }
            Some("event_msg") if p["type"] == "task_complete" => {
                complete = p["turn_id"] == turn;
            }
            Some("response_item") if p["type"] == "message" && p["role"] == "user" => user = true,
            Some("response_item") if p["type"] == "message" && p["role"] == "assistant" => {
                assistant = true
            }
            _ => continue,
        }
        history.push_str(&row.to_string());
        history.push('\n');
    }
    if !(complete && user && assistant) {
        return Err("Codex rollout incomplete");
    }
    Ok(history)
}
