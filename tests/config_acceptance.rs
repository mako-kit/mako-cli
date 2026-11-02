use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use mako_cli::config::{
    default_config_path, parse_args, Config, ConfigError, ParseOutcome, DEFAULT_BASE_URL,
    DEFAULT_MODEL,
};
use serde_json::json;
use tempfile::TempDir;

struct TestHome {
    _root: TempDir,
    home: PathBuf,
}

impl TestHome {
    fn new() -> Self {
        let root = TempDir::new().unwrap();
        let home = root.path().join("home");
        fs::create_dir_all(home.join(".mako")).unwrap();
        Self { _root: root, home }
    }

    fn write_config(&self, value: serde_json::Value) {
        fs::write(default_config_path(&self.home), value.to_string()).unwrap();
    }

    fn env(&self, values: &[(&str, &str)]) -> HashMap<String, String> {
        let mut env = HashMap::from([("HOME".into(), self.home.to_string_lossy().into_owned())]);
        for (name, value) in values {
            env.insert((*name).into(), (*value).into());
        }
        env
    }
}

fn parse(
    args: &[&str],
    cwd: &Path,
    env: &HashMap<String, String>,
) -> Result<ParseOutcome, ConfigError> {
    parse_args(
        args.iter().map(|value| (*value).to_owned()),
        cwd.to_owned(),
        |name| env.get(name).cloned(),
    )
}

fn config(args: &[&str], cwd: &Path, env: &HashMap<String, String>) -> Config {
    match parse(args, cwd, env).unwrap() {
        ParseOutcome::Run(config) => config,
        ParseOutcome::Help => panic!("unexpected help"),
    }
}

#[test]
fn no_config_file_uses_defaults_and_environment_without_regression() {
    let home = TestHome::new();
    let cwd = home.home.join("project");
    fs::create_dir_all(&cwd).unwrap();
    let env = home.env(&[("MAKO_API_KEY", "env-key")]);

    let config = config(&[], &cwd, &env);
    assert_eq!(config.base_url, DEFAULT_BASE_URL);
    assert_eq!(config.model, DEFAULT_MODEL);
    assert_eq!(config.api_key, "env-key");
    assert_eq!(config.taskdir, cwd.join(".mako-task"));
    assert_eq!(config.workspace, cwd);
}

#[test]
fn environment_values_are_used_when_the_config_file_is_absent() {
    let home = TestHome::new();
    let cwd = home.home.join("project");
    fs::create_dir_all(&cwd).unwrap();
    let env = home.env(&[
        ("MAKO_API_KEY", "env-key"),
        ("MAKO_BASE_URL", "https://env.example/v1"),
        ("MAKO_MODEL", "env-model"),
        ("MAKO_TASKDIR", "/tmp/env-task"),
        ("MAKO_WORKSPACE", "/tmp/env-workspace"),
    ]);

    let config = config(&[], &cwd, &env);
    assert_eq!(config.base_url, "https://env.example/v1");
    assert_eq!(config.model, "env-model");
    assert_eq!(config.taskdir, PathBuf::from("/tmp/env-task"));
    assert_eq!(config.workspace, PathBuf::from("/tmp/env-workspace"));
}

#[test]
fn config_file_is_expanded_and_wins_over_environment() {
    let home = TestHome::new();
    let cwd = home.home.join("project");
    fs::create_dir_all(&cwd).unwrap();
    home.write_config(json!({
        "base_url": "https://config.example/v1",
        "model": "config-model",
        "api_key": "${CONFIG_KEY}",
        "taskdir": "~/.mako/task",
        "workspace": "${WORKSPACE_PATH}"
    }));
    let env = home.env(&[
        ("MAKO_API_KEY", "fallback-key"),
        ("CONFIG_KEY", "config-key"),
        ("WORKSPACE_PATH", "/tmp/config-workspace"),
        ("MAKO_BASE_URL", "https://env.example/v1"),
        ("MAKO_MODEL", "env-model"),
        ("MAKO_TASKDIR", "/tmp/env-task"),
        ("MAKO_WORKSPACE", "/tmp/env-workspace"),
    ]);

    let config = config(&[], &cwd, &env);
    assert_eq!(config.base_url, "https://config.example/v1");
    assert_eq!(config.model, "config-model");
    assert_eq!(config.api_key, "config-key");
    assert_eq!(config.taskdir, home.home.join(".mako/task"));
    assert_eq!(config.workspace, PathBuf::from("/tmp/config-workspace"));
}

#[test]
fn placeholders_expand_inside_strings_and_paths() {
    let home = TestHome::new();
    let cwd = home.home.join("project");
    fs::create_dir_all(&cwd).unwrap();
    home.write_config(json!({
        "base_url": "https://${API_HOST}/v1",
        "api_key": "${MAKO_API_KEY}",
        "taskdir": "~/work/${PROJECT}"
    }));
    let env = home.env(&[
        ("MAKO_API_KEY", "env-key"),
        ("API_HOST", "models.example"),
        ("PROJECT", "demo"),
    ]);

    let config = config(&[], &cwd, &env);
    assert_eq!(config.base_url, "https://models.example/v1");
    assert_eq!(config.taskdir, home.home.join("work/demo"));
}

#[test]
fn config_fields_fall_back_individually_to_environment_values() {
    let home = TestHome::new();
    let cwd = home.home.join("project");
    fs::create_dir_all(&cwd).unwrap();
    home.write_config(json!({ "base_url": "https://config.example/v1" }));
    let env = home.env(&[
        ("MAKO_API_KEY", "env-key"),
        ("MAKO_MODEL", "env-model"),
        ("MAKO_TASKDIR", "/tmp/env-task"),
        ("MAKO_WORKSPACE", "/tmp/env-workspace"),
    ]);

    let config = config(&[], &cwd, &env);
    assert_eq!(config.base_url, "https://config.example/v1");
    assert_eq!(config.model, "env-model");
    assert_eq!(config.taskdir, PathBuf::from("/tmp/env-task"));
    assert_eq!(config.workspace, PathBuf::from("/tmp/env-workspace"));
}

#[test]
fn command_line_values_override_the_config_file() {
    let home = TestHome::new();
    let cwd = home.home.join("project");
    fs::create_dir_all(&cwd).unwrap();
    home.write_config(json!({
        "base_url": "https://config.example/v1",
        "model": "config-model",
        "api_key": "${MAKO_API_KEY}",
        "taskdir": "~/.mako/task",
        "workspace": "/tmp/config-workspace"
    }));
    let env = home.env(&[("MAKO_API_KEY", "env-key")]);

    let config = config(
        &[
            "--base-url",
            "https://cli.example/v1",
            "--model",
            "cli-model",
            "--taskdir",
            "cli-task",
            "--workspace",
            "/tmp/cli-workspace",
            "--system-prompt",
            "CLI PROMPT",
        ],
        &cwd,
        &env,
    );
    assert_eq!(config.base_url, "https://cli.example/v1");
    assert_eq!(config.model, "cli-model");
    assert_eq!(config.taskdir, cwd.join("cli-task"));
    assert_eq!(config.workspace, PathBuf::from("/tmp/cli-workspace"));
    assert_eq!(config.system_prompt, "CLI PROMPT");
}

#[test]
fn missing_api_key_placeholder_is_an_error_instead_of_env_fallback() {
    let home = TestHome::new();
    let cwd = home.home.join("project");
    fs::create_dir_all(&cwd).unwrap();
    home.write_config(json!({ "api_key": "${MISSING_KEY}" }));
    let env = home.env(&[("MAKO_API_KEY", "fallback-key")]);

    let error = match parse(&[], &cwd, &env) {
        Err(error) => error,
        Ok(_) => panic!("missing placeholder must fail"),
    };
    assert!(matches!(
        &error,
        ConfigError::MissingConfigEnv(name) if name == "MISSING_KEY"
    ));
    assert!(!error.to_string().contains("fallback-key"));
}

#[test]
fn plaintext_api_key_is_rejected_without_echoing_the_secret() {
    let home = TestHome::new();
    let cwd = home.home.join("project");
    fs::create_dir_all(&cwd).unwrap();
    let secret = "sk-plaintext-must-not-leak";
    home.write_config(json!({ "api_key": secret }));

    let error = match parse(&[], &cwd, &home.env(&[])) {
        Err(error) => error,
        Ok(_) => panic!("plaintext api key must fail"),
    };
    assert!(matches!(error, ConfigError::PlaintextApiKey));
    assert!(!error.to_string().contains(secret));
}

#[test]
fn missing_api_key_is_still_reported_when_no_config_exists() {
    let home = TestHome::new();
    let cwd = home.home.join("project");
    fs::create_dir_all(&cwd).unwrap();

    let error = match parse(&[], &cwd, &home.env(&[])) {
        Err(error) => error,
        Ok(_) => panic!("missing api key must fail"),
    };
    assert!(matches!(error, ConfigError::MissingApiKey));
}

#[test]
fn blank_api_key_in_config_falls_back_to_the_environment() {
    let home = TestHome::new();
    let cwd = home.home.join("project");
    fs::create_dir_all(&cwd).unwrap();
    home.write_config(json!({ "api_key": "  " }));
    let env = home.env(&[("MAKO_API_KEY", "env-key")]);

    assert_eq!(config(&[], &cwd, &env).api_key, "env-key");
}

#[test]
fn invalid_config_json_reports_the_file_path() {
    let home = TestHome::new();
    let cwd = home.home.join("project");
    fs::create_dir_all(&cwd).unwrap();
    fs::write(default_config_path(&home.home), "{not json").unwrap();

    let error = match parse(&[], &cwd, &home.env(&[])) {
        Err(error) => error,
        Ok(_) => panic!("invalid config must fail"),
    };
    assert!(matches!(error, ConfigError::ConfigParse { .. }));
    assert!(error.to_string().contains("mako.config.json"));
}

#[test]
fn workspace_root_is_not_read_from_environment_or_config() {
    let home = TestHome::new();
    let cwd = home.home.join("project");
    fs::create_dir_all(&cwd).unwrap();
    home.write_config(json!({ "workspace_root": "/tmp/ignored-config-workspace" }));
    let env = home.env(&[
        ("MAKO_API_KEY", "env-key"),
        ("MAKO_WORKSPACE_ROOT", "/tmp/ignored-env-workspace"),
    ]);

    let config = config(&[], &cwd, &env);
    assert_eq!(config.workspace, cwd);
}

#[test]
fn help_does_not_require_a_config_file_or_api_key() {
    let home = TestHome::new();
    let cwd = home.home.join("project");
    fs::create_dir_all(&cwd).unwrap();

    assert!(matches!(
        parse(&["--help"], &cwd, &home.env(&[])).unwrap(),
        ParseOutcome::Help
    ));
}
