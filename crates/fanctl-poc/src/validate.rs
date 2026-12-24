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

#[cfg(test)]
mod tests {
    use super::*;
    use fanctl_core::board::MSI_MPG_Z790_CARBON_WIFI as BOARD;
    use fanctl_core::config::Config;

    #[test]
    fn every_problem_is_listed_and_a_syntax_error_is_one() {
        let of = |text: &str| parse_config(text.as_bytes(), Some(BOARD)).err().map(|error| problems(&error.to_string()));
        assert_eq!(of(&Config::example().to_toml()), None);
        let mut config = Config::example();
        config.poll_interval_ms = 91_000;
        config.channels[0].start_duty = 101;
        let found = of(&config.to_toml()).unwrap();
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(found.iter().any(|line| line.contains("poll_interval_ms")) && found.iter().any(|line| line.contains("start_duty")), "{found:?}");
        let syntax = of("poll_interval_ms = \n").unwrap();
        assert!(syntax.len() == 1 && syntax[0].starts_with("TOML parse error"), "{syntax:?}");
    }

    #[test]
    fn validate_takes_one_file() {
        let parse = |args: &[&str]| parse_validate_args(&args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>());
        assert_eq!(parse(&["a b.toml"]), Ok(PathBuf::from("a b.toml")));
        for bad in [&[][..], &[""], &["--save"], &["a.toml", "b.toml"]] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
    }
}
