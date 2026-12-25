//! What a command says: text for a person or, with `--json`, one document for a program.
//!
//! With `--json` stdout carries exactly one JSON document, printed at the end, and everything
//! else goes to stderr. Every document has `schema`, `command` and `ok`, and `error` when `ok`
//! is false. The other fields are the command's own.

use std::fmt::Display;
use std::io::{self, Write};
use std::process::ExitCode;
use std::sync::atomic::Ordering;

use serde::Serialize;
use serde_json::{Map, Value};

use crate::CTRL_C_PRESSED;

/// The version of the JSON documents. Raise it when a field changes its meaning or goes away.
pub const SCHEMA: u32 = 1;

/// Where a command's lines go.
#[derive(Debug, Clone, Copy)]
pub struct Out {
    pub json: bool,
}

impl Out {
    /// A line of the readable output, which is progress when the answer is JSON. When nobody
    /// reads it any more, the command ends as on Ctrl+C instead of holding fans for no one.
    pub fn line(self, text: impl Display) {
        let written = if self.json { writeln!(io::stderr(), "{text}") } else { writeln!(io::stdout(), "{text}") };
        if written.is_err() {
            CTRL_C_PRESSED.store(true, Ordering::Relaxed);
        }
    }

    pub fn error(self, text: impl Display) {
        let _ = writeln!(io::stderr(), "error: {text}");
    }
}

/// A command's result: what it found and, when it failed all the same, why. The command has
/// already said both as text. A command that found nothing fails with a plain error instead.
#[derive(Debug, Clone, PartialEq)]
pub struct Answer {
    error: Option<String>,
    data: Value,
}

impl Answer {
    /// `data` is a JSON object.
    pub fn ok(data: Value) -> Self {
        Self { error: None, data }
    }

    pub fn failed(error: impl Into<String>, data: Value) -> Self {
        Self { error: Some(error.into()), data }
    }
}

#[derive(Serialize)]
struct Document<'a> {
    schema: u32,
    command: &'a str,
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'a str>,
    #[serde(flatten)]
    data: Option<&'a Map<String, Value>>,
}

/// The JSON document for `result`, on one line.
pub fn document(command: &str, result: &Result<Answer, String>) -> String {
    let (error, data) = match result {
        Ok(answer) => (answer.error.as_deref(), answer.data.as_object()),
        Err(error) => (Some(error.as_str()), None),
    };
    let document = Document { schema: SCHEMA, command, ok: error.is_none(), error, data };
    serde_json::to_string(&document).expect("string keys and finite numbers serialise")
}

/// Ends a command: the JSON document or the error text, and the exit code.
pub fn finish(command: &str, out: Out, result: Result<Answer, String>) -> ExitCode {
    if let Err(message) = &result {
        out.error(message);
    }
    if out.json && writeln!(io::stdout(), "{}", document(command, &result)).is_err() {
        return ExitCode::FAILURE;
    }
    match result {
        Ok(Answer { error: None, .. }) => ExitCode::SUCCESS,
        _ => ExitCode::FAILURE,
    }
}

/// A reading as JSON carries it: one decimal, and null when there is none.
pub fn tenth(value: f32) -> Option<f64> {
    value.is_finite().then(|| (f64::from(value) * 10.0).round() / 10.0)
}

/// A temperature as text.
pub fn degrees(value: f32) -> String {
    if value.is_finite() { format!("{value:.0}°C") } else { "-".into() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn every_outcome_is_one_document_that_says_whether_it_worked() {
        assert_eq!(document("maps", &Ok(Answer::ok(json!({ "b": 1, "a": null })))), r#"{"schema":1,"command":"maps","ok":true,"a":null,"b":1}"#);
        assert_eq!(document("map", &Ok(Answer::failed("stopped", json!({ "partial": true })))),
            r#"{"schema":1,"command":"map","ok":false,"error":"stopped","partial":true}"#);
        let plain = document("hold", &Err("say \"why\"\nhere".into()));
        assert_eq!(plain, r#"{"schema":1,"command":"hold","ok":false,"error":"say \"why\"\nhere"}"#);
        assert_eq!(plain.lines().count(), 1);
    }

    #[test]
    fn missing_readings_are_null_and_dashes() {
        assert_eq!((tenth(51.649), tenth(f32::NAN), tenth(f32::INFINITY)), (Some(51.6), None, None));
        assert_eq!((degrees(51.6), degrees(f32::NAN)), ("52°C".into(), "-".into()));
    }
}
