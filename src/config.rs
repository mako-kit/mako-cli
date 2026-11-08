use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use std::{env, io};

use mako_core::{Engine, EngineConfig, EngineError, ModelClient, OpenAiClient, ToolError};
use mako_system_tools::{default_registry, SystemToolsConfig};
use serde::Deserialize;
use thiserror::Error;

pub const DEFAULT_BASE_URL: &str = "https://api.openai.com/v1";
pub const DEFAULT_MODEL: &str = "gpt-4o-mini";
pub const DEFAULT_SYSTEM_PROMPT: &str = "You are Mako, a terminal coding agent. Prefer concrete actions over explanation. Use the provided tools to inspect and modify the workspace. Keep replies concise, and finish with a concise final answer when the task is complete.";

#[derive(Clone)]
pub struct Config {
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub taskdir: PathBuf,
    pub workspace: PathBuf,
    pub system_prompt: String,
}

pub enum ParseOutcome {
    Run(Config),
    Help,
}

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("missing API key; set MAKO_API_KEY or use ${{ENV_VAR}} in config api_key")]
    MissingApiKey,

    #[error("`{0}` requires a value")]
    MissingValue(&'static str),

    #[error("unsupported argument `{0}`")]
    UnsupportedArgument(String),

    #[error("`--api-key` is not supported; set MAKO_API_KEY instead")]
    ApiKeyFlag,

    #[error("failed to read config {path}: {source}")]
    ConfigRead {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("invalid config {path}: {source}")]
    ConfigParse {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },

    #[error("config field api_key must be a ${{ENV_VAR}} placeholder or blank")]
    PlaintextApiKey,

    #[error("config field api_key references unset environment variable {0}")]
    MissingConfigEnv(String),
}

#[derive(Debug, Error)]
pub enum BuildError {
    #[error(transparent)]
    Engine(#[from] EngineError),

    #[error(transparent)]
    Tool(#[from] ToolError),
}

#[derive(Debug, Default, Deserialize)]
struct FileConfig {
    base_url: Option<String>,
    model: Option<String>,
    api_key: Option<String>,
    taskdir: Option<String>,
    workspace: Option<String>,
}

#[derive(Debug, Default)]
struct CliOverrides {
    base_url: Option<String>,
    model: Option<String>,
    system_prompt: Option<String>,
    taskdir: Option<String>,
    workspace: Option<String>,
    help: bool,
}

pub fn parse_from_env() -> Result<ParseOutcome, ConfigError> {
    let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    parse_args(env::args().skip(1), cwd, |name| env::var(name).ok())
}

pub fn parse_args<I, F>(args: I, cwd: PathBuf, get_env: F) -> Result<ParseOutcome, ConfigError>
where
    I: IntoIterator<Item = String>,
    F: Fn(&str) -> Option<String>,
{
    let cli = parse_cli(args)?;
    if cli.help {
        return Ok(ParseOutcome::Help);
    }

    let env_value = |name: &str| get_env(name).filter(|value| !value.trim().is_empty());
    let home = env_value("HOME")
        .or_else(|| env_value("USERPROFILE"))
        .map(PathBuf::from);
    let file = match home.as_deref() {
        Some(home) => load_config_file(&default_config_path(home))?,
        None => FileConfig::default(),
    };

    let file_base_url = expanded_field(file.base_url.as_deref(), &env_value);
    let file_model = expanded_field(file.model.as_deref(), &env_value);
    let file_taskdir = expanded_field(file.taskdir.as_deref(), &env_value);
    let file_workspace = expanded_field(file.workspace.as_deref(), &env_value);

    let base_url = cli
        .base_url
        .or(file_base_url)
        .or_else(|| env_value("MAKO_BASE_URL"))
        .unwrap_or_else(|| DEFAULT_BASE_URL.into());
    let model = cli
        .model
        .or(file_model)
        .or_else(|| env_value("MAKO_MODEL"))
        .unwrap_or_else(|| DEFAULT_MODEL.into());
    let system_prompt = cli
        .system_prompt
        .or_else(|| env_value("MAKO_SYSTEM_PROMPT"))
        .unwrap_or_else(|| DEFAULT_SYSTEM_PROMPT.into());

    let taskdir = match cli
        .taskdir
        .or(file_taskdir)
        .or_else(|| env_value("MAKO_TASKDIR"))
    {
        Some(value) => resolve_path(&cwd, home.as_deref(), &value),
        None => resolve_path(&cwd, home.as_deref(), ".mako-task"),
    };
    let workspace = match cli
        .workspace
        .or(file_workspace)
        .or_else(|| env_value("MAKO_WORKSPACE"))
    {
        Some(value) => resolve_path(&cwd, home.as_deref(), &value),
        None => cwd.clone(),
    };

    let api_key = resolve_api_key(&file, &env_value)?;
    Ok(ParseOutcome::Run(Config {
        base_url,
        api_key,
        model,
        taskdir,
        workspace,
        system_prompt,
    }))
}

fn parse_cli<I>(args: I) -> Result<CliOverrides, ConfigError>
where
    I: IntoIterator<Item = String>,
{
    let mut cli = CliOverrides::default();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--base-url" => cli.base_url = Some(next_value(&mut args, "--base-url")?),
            "--model" => cli.model = Some(next_value(&mut args, "--model")?),
            "--system-prompt" => {
                cli.system_prompt = Some(next_value(&mut args, "--system-prompt")?)
            }
            "--taskdir" => cli.taskdir = Some(next_value(&mut args, "--taskdir")?),
            "--workspace" => cli.workspace = Some(next_value(&mut args, "--workspace")?),
            "--api-key" => return Err(ConfigError::ApiKeyFlag),
            "--help" | "-h" => {
                cli.help = true;
                return Ok(cli);
            }
            value => return Err(ConfigError::UnsupportedArgument(value.into())),
        }
    }
    Ok(cli)
}

fn next_value<I>(args: &mut I, flag: &'static str) -> Result<String, ConfigError>
where
    I: Iterator<Item = String>,
{
    args.next().ok_or(ConfigError::MissingValue(flag))
}

pub fn default_config_path(home: &Path) -> PathBuf {
    home.join(".mako").join("mako.config.json")
}

fn load_config_file(path: &Path) -> Result<FileConfig, ConfigError> {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(FileConfig::default()),
        Err(source) => {
            return Err(ConfigError::ConfigRead {
                path: path.to_owned(),
                source,
            })
        }
    };
    serde_json::from_str(&raw).map_err(|source| ConfigError::ConfigParse {
        path: path.to_owned(),
        source,
    })
}

fn expanded_field<F>(value: Option<&str>, get_env: &F) -> Option<String>
where
    F: Fn(&str) -> Option<String>,
{
    value
        .map(|value| expand_env(value, get_env))
        .filter(|value| !value.trim().is_empty())
}

fn expand_env<F>(value: &str, get_env: &F) -> String
where
    F: Fn(&str) -> Option<String>,
{
    let mut expanded = String::with_capacity(value.len());
    let mut index = 0;
    while index < value.len() {
        let rest = &value[index..];
        if let Some(after_open) = rest.strip_prefix("${") {
            if let Some(close) = after_open.find('}') {
                let name = &after_open[..close];
                if valid_env_name(name) {
                    expanded.push_str(get_env(name).as_deref().unwrap_or(""));
                    index += 2 + close + 1;
                    continue;
                }
            }
        }
        let ch = rest.chars().next().expect("index is within the string");
        expanded.push(ch);
        index += ch.len_utf8();
    }
    expanded
}

fn valid_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first == '_' || first.is_ascii_alphabetic())
        && chars.all(|ch| ch == '_' || ch.is_ascii_alphanumeric())
}

fn env_placeholder_name(value: &str) -> Option<&str> {
    let inner = value.strip_prefix("${")?.strip_suffix('}')?;
    valid_env_name(inner).then_some(inner)
}

fn resolve_api_key<F>(file: &FileConfig, get_env: &F) -> Result<String, ConfigError>
where
    F: Fn(&str) -> Option<String>,
{
    let raw = file.api_key.as_deref().unwrap_or("");
    if raw.trim().is_empty() {
        return get_env("MAKO_API_KEY").ok_or(ConfigError::MissingApiKey);
    }
    let name = env_placeholder_name(raw).ok_or(ConfigError::PlaintextApiKey)?;
    get_env(name).ok_or_else(|| ConfigError::MissingConfigEnv(name.into()))
}

fn resolve_path(cwd: &Path, home: Option<&Path>, value: &str) -> PathBuf {
    let path = expand_home(value, home);
    if path.is_absolute() {
        path
    } else {
        cwd.join(path)
    }
}

fn expand_home(value: &str, home: Option<&Path>) -> PathBuf {
    let Some(home) = home else {
        return PathBuf::from(value);
    };
    if value == "~" {
        return home.to_owned();
    }
    if let Some(rest) = value
        .strip_prefix("~/")
        .or_else(|| value.strip_prefix("~\\"))
    {
        return home.join(rest);
    }
    PathBuf::from(value)
}

pub fn build_engine(config: &Config) -> Result<Engine, BuildError> {
    let client = OpenAiClient::new(
        config.base_url.clone(),
        config.api_key.clone(),
        config.model.clone(),
    )
    .with_timeout(Duration::from_secs(120));
    build_engine_with_model(config, Arc::new(client))
}

pub fn build_engine_with_model(
    config: &Config,
    model: Arc<dyn ModelClient>,
) -> Result<Engine, BuildError> {
    let mut engine_config = EngineConfig::new(config.taskdir.clone());
    engine_config.system_prompt = config.system_prompt.clone();
    let mut system_tools = SystemToolsConfig::new(config.workspace.clone());
    system_tools.timeout = engine_config.tool_timeout;
    system_tools.max_output_bytes = engine_config.max_output_bytes;
    let tools = default_registry(&system_tools)?;
    Engine::new(engine_config, model, tools).map_err(BuildError::from)
}

pub fn install_ctrl_c() -> io::Result<tokio::sync::watch::Receiver<u64>> {
    let (tx, rx) = tokio::sync::watch::channel(0u64);
    tokio::spawn(async move {
        loop {
            if tokio::signal::ctrl_c().await.is_err() {
                break;
            }
            tx.send_modify(|generation| *generation = generation.wrapping_add(1));
        }
    });
    Ok(rx)
}
