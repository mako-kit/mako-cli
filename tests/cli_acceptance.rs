use std::collections::VecDeque;
use std::future;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use mako_cli::config::{build_engine_with_model, parse_args, Config, ConfigError};
use mako_cli::input::LineInput;
use mako_cli::session::Session;
use mako_core::model::{Message, ModelClient, ModelError, ModelReply};
use mako_core::{
    DetailKind, Engine, EngineConfig, FsTaskLine, RunStatus, TaskEvent, TaskLine, Tool, ToolCall,
    ToolEffect, ToolOutput, ToolRegistry, ToolSpec,
};
use serde_json::{json, Value};
use tempfile::tempdir;
use tokio::sync::{mpsc, watch};

enum FakeReply {
    Text(String),
    Calls(Vec<ToolCall>),
    Hang,
}

struct RecordingModel {
    replies: Mutex<VecDeque<FakeReply>>,
    seen: Mutex<Vec<Vec<Message>>>,
}

impl RecordingModel {
    fn new(replies: Vec<FakeReply>) -> Self {
        Self {
            replies: Mutex::new(replies.into()),
            seen: Mutex::new(Vec::new()),
        }
    }

    fn seen(&self) -> Vec<Vec<Message>> {
        self.seen.lock().unwrap().clone()
    }
}

#[async_trait]
impl ModelClient for RecordingModel {
    async fn chat(
        &self,
        messages: &[Message],
        _tools: &[ToolSpec],
    ) -> Result<ModelReply, ModelError> {
        self.seen.lock().unwrap().push(messages.to_vec());
        let reply = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .expect("fake model ran out of replies");
        match reply {
            FakeReply::Text(text) => Ok(ModelReply::text(text)),
            FakeReply::Calls(calls) => Ok(ModelReply::calls(calls)),
            FakeReply::Hang => future::pending().await,
        }
    }
}

struct DangerTool {
    spec: ToolSpec,
    calls: Arc<AtomicUsize>,
}

impl DangerTool {
    fn new(calls: Arc<AtomicUsize>) -> Self {
        Self {
            spec: ToolSpec {
                name: "danger".into(),
                description: "requires confirmation".into(),
                parameters: json!({"type": "object"}),
                idempotent: true,
            },
            calls,
        }
    }
}

#[async_trait]
impl Tool for DangerTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn effect(&self) -> ToolEffect {
        ToolEffect::SideEffect
    }

    async fn execute(&self, _args: Value) -> Result<ToolOutput, mako_core::ToolError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(ToolOutput::success(
            DetailKind::Generic,
            b"danger executed".to_vec(),
            "danger executed",
        ))
    }
}

#[derive(Clone, Default)]
struct SharedOutput(Arc<Mutex<Vec<u8>>>);

impl SharedOutput {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

impl Write for SharedOutput {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn test_config(root: &Path) -> Config {
    Config {
        base_url: "http://unused.invalid/v1".into(),
        api_key: "SECRET-KEY-NOT-ON-DISK".into(),
        model: "fake-model".into(),
        taskdir: root.join("task"),
        workspace: root.join("workspace"),
        system_prompt: "TEST SYSTEM PROMPT".into(),
    }
}

fn line_channel() -> (mpsc::UnboundedSender<String>, LineInput) {
    let (tx, rx) = mpsc::unbounded_channel();
    (tx, LineInput::from_receiver(rx))
}

fn send_lines(tx: &mpsc::UnboundedSender<String>, lines: &[&str]) {
    for line in lines {
        tx.send((*line).into()).unwrap();
    }
}

fn engine_for(model: Arc<RecordingModel>, taskdir: &Path, tools: ToolRegistry) -> Engine {
    let mut config = EngineConfig::new(taskdir);
    config.max_turns = 4;
    config.decision_timeout = Duration::from_secs(3);
    config.system_prompt = "TEST SYSTEM PROMPT".into();
    Engine::new(config, model, tools).unwrap()
}

async fn wait_for_status(engine: &Engine, expected: RunStatus) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if engine.task_view().unwrap().status == expected {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {expected:?}"));
}

async fn wait_for_output(output: &SharedOutput, needle: &str) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if output.text().contains(needle) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for output containing `{needle}`"));
}

#[tokio::test]
async fn two_turn_session_reuses_core_context_and_system_prompt() {
    let dir = tempdir().unwrap();
    let config = test_config(dir.path());
    let model = Arc::new(RecordingModel::new(vec![
        FakeReply::Text("first answer".into()),
        FakeReply::Text("second answer".into()),
    ]));
    let engine = build_engine_with_model(&config, model.clone()).unwrap();
    let (input_tx, input) = line_channel();
    send_lines(&input_tx, &["first goal", "second goal", "/exit"]);
    let (_cancel_tx, cancel) = watch::channel(0u64);
    let output = SharedOutput::default();
    let mut session = Session::new(engine.clone(), input, cancel, Box::new(output.clone()));

    session.run().await.unwrap();

    let text = output.text();
    assert!(text.contains("first answer"));
    assert!(text.contains("second answer"));
    assert_eq!(engine.task_view().unwrap().status, RunStatus::Done);
    let calls = model.seen();
    assert_eq!(calls.len(), 2);
    assert_eq!(
        calls[0][0].text_content().as_deref(),
        Some("TEST SYSTEM PROMPT")
    );
    assert!(calls[1]
        .iter()
        .any(|message| message.text_content().as_deref() == Some("first answer")));
    assert!(calls[1]
        .iter()
        .any(|message| message.text_content().as_deref() == Some("second goal")));
}

async fn run_confirmation(answer: &str, expect_executed: bool) {
    let dir = tempdir().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let mut tools = ToolRegistry::new();
    tools.register(DangerTool::new(calls.clone())).unwrap();
    let model = Arc::new(RecordingModel::new(vec![
        FakeReply::Calls(vec![ToolCall::new("call-1", "danger", json!({}))]),
        FakeReply::Text("finished".into()),
    ]));
    let engine = engine_for(model, dir.path(), tools);
    let (input_tx, input) = line_channel();
    send_lines(&input_tx, &["use danger", answer, "/exit"]);
    let (_cancel_tx, cancel) = watch::channel(0u64);
    let output = SharedOutput::default();
    let mut session = Session::new(engine.clone(), input, cancel, Box::new(output.clone()));

    session.run().await.unwrap();

    assert!(output.text().contains("confirm danger"));
    assert_eq!(calls.load(Ordering::SeqCst), usize::from(expect_executed));
    assert_eq!(engine.task_view().unwrap().status, RunStatus::Done);
}

#[tokio::test]
async fn confirmation_approve_executes_the_tool() {
    run_confirmation("y", true).await;
}

#[tokio::test]
async fn confirmation_reject_skips_the_tool() {
    run_confirmation("n", false).await;
}

#[tokio::test]
async fn cancellation_while_waiting_for_confirmation_drains_and_allows_a_new_run() {
    let dir = tempdir().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let mut tools = ToolRegistry::new();
    tools.register(DangerTool::new(calls.clone())).unwrap();
    let model = Arc::new(RecordingModel::new(vec![
        FakeReply::Calls(vec![ToolCall::new("call-1", "danger", json!({}))]),
        FakeReply::Text("after cancellation".into()),
    ]));
    let engine = engine_for(model, dir.path(), tools);
    let (input_tx, input) = line_channel();
    let (cancel_tx, cancel) = watch::channel(0u64);
    let output = SharedOutput::default();
    let mut session = Session::new(engine.clone(), input, cancel, Box::new(output.clone()));
    let run = tokio::spawn(async move { session.run().await.unwrap() });

    input_tx.send("first goal".into()).unwrap();
    wait_for_output(&output, "confirm danger").await;
    cancel_tx.send_modify(|generation| *generation += 1);
    wait_for_status(&engine, RunStatus::Cancelled).await;

    input_tx.send("second goal".into()).unwrap();
    wait_for_status(&engine, RunStatus::Done).await;
    input_tx.send("/exit".into()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), run)
        .await
        .unwrap()
        .unwrap();

    assert!(output.text().contains("after cancellation"));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(engine.task_view().unwrap().status, RunStatus::Done);
}

#[tokio::test]
async fn cancellation_drains_to_terminal_and_does_not_leak_to_the_next_run() {
    let dir = tempdir().unwrap();
    let model = Arc::new(RecordingModel::new(vec![
        FakeReply::Hang,
        FakeReply::Text("second answer".into()),
    ]));
    let engine = engine_for(model, dir.path(), ToolRegistry::new());
    let (input_tx, input) = line_channel();
    let (cancel_tx, cancel) = watch::channel(0u64);
    let output = SharedOutput::default();
    let mut session = Session::new(engine.clone(), input, cancel, Box::new(output.clone()));
    let run = tokio::spawn(async move { session.run().await.unwrap() });

    input_tx.send("first goal".into()).unwrap();
    wait_for_status(&engine, RunStatus::Running).await;
    cancel_tx.send_modify(|generation| *generation += 1);
    wait_for_status(&engine, RunStatus::Cancelled).await;

    cancel_tx.send_modify(|generation| *generation += 1);
    input_tx.send("second goal".into()).unwrap();
    wait_for_status(&engine, RunStatus::Done).await;
    input_tx.send("/exit".into()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), run)
        .await
        .unwrap()
        .unwrap();

    let text = output.text();
    assert!(text.contains("cancelling current run"));
    assert!(text.contains("second answer"));
    assert_eq!(engine.task_view().unwrap().status, RunStatus::Done);
}

#[tokio::test]
async fn resume_continues_an_unfinished_run() {
    let dir = tempdir().unwrap();
    let taskdir = dir.path().join("task");
    std::fs::create_dir_all(&taskdir).unwrap();
    let mut line = FsTaskLine::new(&taskdir).unwrap();
    line.append(TaskEvent::RunStarted {
        run_id: "run-1".into(),
        goal: "unfinished goal".into(),
        images: Vec::new(),
        run_number: 1,
    })
    .unwrap();
    drop(line);

    let model = Arc::new(RecordingModel::new(vec![FakeReply::Text(
        "resumed answer".into(),
    )]));
    let engine = engine_for(model, &taskdir, ToolRegistry::new());
    let (input_tx, input) = line_channel();
    send_lines(&input_tx, &["/resume", "/exit"]);
    let (_cancel_tx, cancel) = watch::channel(0u64);
    let output = SharedOutput::default();
    let mut session = Session::new(engine.clone(), input, cancel, Box::new(output.clone()));

    session.run().await.unwrap();

    assert!(output.text().contains("resumed answer"));
    assert_eq!(engine.task_view().unwrap().status, RunStatus::Done);
}

#[tokio::test]
async fn resume_on_a_non_running_task_reports_an_error_and_keeps_the_repl_alive() {
    let dir = tempdir().unwrap();
    let model = Arc::new(RecordingModel::new(vec![FakeReply::Text(
        "new answer".into(),
    )]));
    let engine = engine_for(model, dir.path(), ToolRegistry::new());
    let (input_tx, input) = line_channel();
    send_lines(&input_tx, &["/resume", "new goal", "/exit"]);
    let (_cancel_tx, cancel) = watch::channel(0u64);
    let output = SharedOutput::default();
    let mut session = Session::new(engine.clone(), input, cancel, Box::new(output.clone()));

    session.run().await.unwrap();

    let text = output.text();
    assert!(text.contains("cannot resume from status Idle"));
    assert!(text.contains("new answer"));
    assert_eq!(engine.task_view().unwrap().status, RunStatus::Done);
}

#[test]
fn api_key_is_required_from_the_environment_and_never_accepted_as_an_argument() {
    let cwd = PathBuf::from("/tmp/mako-cli-test");
    let missing = match parse_args(Vec::<String>::new(), cwd.clone(), |_| None) {
        Err(err) => err,
        Ok(_) => panic!("missing api key should fail"),
    };
    assert!(matches!(missing, ConfigError::MissingApiKey));

    let flag = match parse_args(vec!["--api-key".into(), "secret".into()], cwd, |name| {
        (name == "MAKO_API_KEY").then(|| "from-env".into())
    }) {
        Err(err) => err,
        Ok(_) => panic!("--api-key should be rejected"),
    };
    assert!(matches!(flag, ConfigError::ApiKeyFlag));
}

#[tokio::test]
async fn api_key_never_reaches_files_written_by_the_session() {
    let dir = tempdir().unwrap();
    let config = test_config(dir.path());
    let model = Arc::new(RecordingModel::new(vec![FakeReply::Text("ok".into())]));
    let engine = build_engine_with_model(&config, model).unwrap();
    let (input_tx, input) = line_channel();
    send_lines(&input_tx, &["hello", "/exit"]);
    let (_cancel_tx, cancel) = watch::channel(0u64);
    let output = SharedOutput::default();
    let mut session = Session::new(engine, input, cancel, Box::new(output));

    session.run().await.unwrap();

    let mut files = Vec::new();
    collect_files(&config.taskdir, &mut files);
    for path in files {
        let content = std::fs::read(&path).unwrap();
        assert!(
            !content
                .windows(config.api_key.len())
                .any(|window| window == config.api_key.as_bytes()),
            "api key leaked into {}",
            path.display()
        );
    }
}

fn collect_files(root: &Path, files: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files(&path, files);
        } else {
            files.push(path);
        }
    }
}
