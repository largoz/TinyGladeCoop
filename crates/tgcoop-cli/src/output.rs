//! One output path for every command: a JSON envelope for scripts and agents
//! (`--json`), readable text for people.
//!
//! Envelope: `{"ok": true, "data": {...}, "meta": {...}}` or
//! `{"ok": false, "error": {"code": "...", "message": "..."}, "meta": {...}}`.

use serde::Serialize;
use serde_json::{Value, json};

/// Result of a command: data for the envelope and the text a person reads.
pub struct Report {
    pub schema: &'static str,
    pub data: Value,
    pub text: String,
    /// The command ran but its verdict is negative (for example: the build cannot be
    /// hooked). The process exits with code 2.
    pub failed_check: bool,
}

impl Report {
    pub fn new(schema: &'static str, data: impl Serialize, text: String) -> Self {
        Self {
            schema,
            data: serde_json::to_value(data).unwrap_or(Value::Null),
            text,
            failed_check: false,
        }
    }
}

/// A command error with a stable code for scripts.
#[derive(Debug)]
pub struct CliError {
    pub code: &'static str,
    pub message: String,
}

impl CliError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl From<anyhow::Error> for CliError {
    fn from(e: anyhow::Error) -> Self {
        Self::new("error", format!("{e:#}"))
    }
}

fn meta(schema: &str) -> Value {
    json!({ "schema": schema, "tool": "tgcoop", "version": tgcoop_core::VERSION })
}

/// Prints the outcome and returns the process exit code.
pub fn emit(json_mode: bool, schema_on_error: &'static str, outcome: Result<Report, CliError>) -> i32 {
    match outcome {
        Ok(report) => {
            if json_mode {
                let env = json!({ "ok": true, "data": report.data, "meta": meta(report.schema) });
                println!("{env}");
            } else {
                print!("{}", report.text);
                if !report.text.ends_with('\n') {
                    println!();
                }
            }
            if report.failed_check { 2 } else { 0 }
        }
        Err(err) => {
            if json_mode {
                let env = json!({
                    "ok": false,
                    "error": { "code": err.code, "message": err.message },
                    "meta": meta(schema_on_error),
                });
                println!("{env}");
            } else {
                eprintln!("error: {}", err.message);
            }
            1
        }
    }
}

/// `0x` address formatting used in text output.
pub fn hex(addr: u64) -> String {
    format!("{addr:#x}")
}
