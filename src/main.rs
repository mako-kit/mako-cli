use std::io;

use mako_cli::config::{build_engine, install_ctrl_c, parse_from_env, ParseOutcome};
use mako_cli::input::LineInput;
use mako_cli::session::Session;

#[tokio::main]
async fn main() {
    if let Err(err) = run().await {
        eprintln!("mako: {err}");
        std::process::exit(1);
    }
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let config = match parse_from_env()? {
        ParseOutcome::Run(config) => config,
        ParseOutcome::Help => {
            print_help();
            return Ok(());
        }
    };

    let engine = build_engine(&config)?;
    for warning in engine.warnings() {
        eprintln!("warning: taskline {warning:?}");
    }
    let input = LineInput::spawn_stdin();
    let cancel = install_ctrl_c()?;
    let mut session = Session::new(engine, input, cancel, Box::new(io::stdout()));
    session.run().await?;
    Ok(())
}

fn print_help() {
    println!(
        "mako-cli 0.1\n\n\
Usage: mako-cli [OPTIONS]\n\n\
Options:\n\
  --base-url <URL>          OpenAI-compatible API base URL\n\
  --model <MODEL>           Model name\n\
  --taskdir <PATH>          TaskMemo directory (default: .mako-task)\n\
  --workspace <PATH>        Tool workspace (default: current directory)\n\
  --system-prompt <TEXT>    Override the default system prompt\n\
  -h, --help                Show this help\n\n\
Config:\n\
  ~/.mako/mako.config.json  Optional shared JSON config\n\
  fields                    base_url, model, api_key, taskdir, workspace\n\
  placeholders              ${{ENV_VAR}} in any field; ~ expands to HOME\n\n\
Environment:\n\
  MAKO_API_KEY              API key fallback (never accepted as an argument)\n\
  MAKO_BASE_URL             Base URL default\n\
  MAKO_MODEL                Model default\n\
  MAKO_TASKDIR              TaskMemo directory default\n\
  MAKO_WORKSPACE            Tool workspace default\n\
  MAKO_SYSTEM_PROMPT        System prompt default\n\n\
Commands:\n\
  /resume                   Resume an unfinished run\n\
  /exit                     Exit the REPL"
    );
}
