//! Talking to a running agent over its control channel (see the agent's `control` module):
//! the port and token are in `<testbed>/control.json`.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};

use crate::output::CliError;
use crate::testbed;

/// Sends one command and returns the agent's `data`.
pub fn request(dir: &Path, mut body: Value) -> Result<Value, CliError> {
    testbed::load(dir)?;
    let pid = testbed::read_pid(dir).filter(|p| testbed::process_alive(*p));
    if pid.is_none() {
        return Err(CliError::new("not-running", "the testbed's game is not running"));
    }
    let info: Value = std::fs::read_to_string(dir.join("control.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .ok_or_else(|| CliError::new("no-control", "control.json missing: the agent has not started its channel"))?;
    if info.get("pid").and_then(Value::as_u64) != pid.map(u64::from) {
        return Err(CliError::new("stale-control", "control.json belongs to an earlier run"));
    }
    let port = info.get("port").and_then(Value::as_u64).unwrap_or(0);
    body["token"] = info.get("token").cloned().unwrap_or(Value::Null);
    let stream = TcpStream::connect(("127.0.0.1", port as u16)).map_err(|e| CliError::new("connect", e.to_string()))?;
    stream.set_read_timeout(Some(Duration::from_secs(15))).ok();
    (&stream)
        .write_all(format!("{body}\n").as_bytes())
        .map_err(|e| CliError::new("io", e.to_string()))?;
    let mut line = String::new();
    BufReader::new(&stream)
        .read_line(&mut line)
        .map_err(|e| CliError::new("io", e.to_string()))?;
    let reply: Value = serde_json::from_str(&line).map_err(|e| CliError::new("bad-reply", e.to_string()))?;
    if reply.get("ok") == Some(&Value::Bool(true)) {
        Ok(reply.get("data").cloned().unwrap_or(Value::Null))
    } else {
        let msg = reply.get("error").and_then(Value::as_str).unwrap_or("agent refused").to_owned();
        Err(CliError::new("agent", msg))
    }
}

pub fn command(dir: &Path, cmd: &str, step: Option<Value>, as_local: bool) -> Result<Value, CliError> {
    let mut body = json!({ "cmd": cmd, "as_local": as_local });
    if let Some(s) = step {
        body["step"] = s;
    }
    request(dir, body)
}
