//! `validate`: checks a configuration file for this board without storing or applying it.

use std::fs::File;
use std::path::{Path, PathBuf};

use fanctl_core::board::BoardDescription;
use fanctl_core::configurations::{MAX_CONFIG_BYTES, parse_config, read_bounded};
use serde_json::json;

use crate::report::{Answer, Out};

/// Parse `validate <file.toml>`.
pub fn parse_validate_args(args: &[String]) -> Result<PathBuf, String> {
    match args {
        [file] if !file.is_empty() && !file.starts_with("--") => Ok(PathBuf::from(file)),
        _ => Err("usage: fanctl-poc validate <file.toml> [--json]".into()),
    }
}

/// The problems in a parser's or the validation's error text. Validation gives one line per
/// problem. A TOML syntax or type error is one problem over several lines that quote the file.
pub fn problems(text: &str) -> Vec<String> {
    if text.starts_with("TOML parse error") {
        return vec![text.trim_end().to_string()];
    }
    text.lines().filter(|line| !line.trim().is_empty()).map(str::to_string).collect()
}

/// `validate`: every problem found. The file is only read.
pub fn run_validate(board: &BoardDescription, path: &Path, out: Out) -> Result<Answer, String> {
    let bytes = File::open(path)
        .and_then(|file| read_bounded(file, MAX_CONFIG_BYTES))
        .map_err(|error| format!("{} could not be read: {error}", path.display()))?;
    let errors = match parse_config(&bytes, Some(board)) {
        Ok(_) => Vec::new(),
        Err(error) => problems(&error.to_string()),
    };
    let data = json!({ "board": board.name, "errors": errors });
    if errors.is_empty() {
        out.line(format!("The configuration is valid for {}.", board.name));
        return Ok(Answer::ok(data));
    }
    for error in &errors {
        out.line(error);
    }
    let error = format!("the configuration is not valid for {}.", board.name);
    out.error(&error);
    Ok(Answer::failed(error, data))
}
