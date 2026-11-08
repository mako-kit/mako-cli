use std::io::{self, Write};

use mako_core::{Decision, Engine, Event, EventStream, RunHandle, RunStatus};
use tokio::sync::watch;

use crate::input::LineInput;

pub struct Session {
    engine: Engine,
    input: LineInput,
    cancel: watch::Receiver<u64>,
    output: Box<dyn Write + Send>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TurnOutcome {
    Continue,
    Exit,
}

impl Session {
    pub fn new(
        engine: Engine,
        input: LineInput,
        cancel: watch::Receiver<u64>,
        output: Box<dyn Write + Send>,
    ) -> Self {
        Self {
            engine,
            input,
            cancel,
            output,
        }
    }

    pub async fn run(&mut self) -> io::Result<()> {
        loop {
            self.prompt("> ")?;
            let Some(line) = self.input.next_line().await else {
                break;
            };
            let line = line.trim();
            if line.is_empty() {
                continue;
            }

            let outcome = match line {
                "/exit" => break,
                "/resume" => self.resume().await?,
                command if command.starts_with('/') => {
                    self.line("unknown command; use /resume or /exit")?;
                    TurnOutcome::Continue
                }
                goal => self.run_goal(goal).await?,
            };
            if outcome == TurnOutcome::Exit {
                break;
            }
        }
        Ok(())
    }

    async fn run_goal(&mut self, goal: &str) -> io::Result<TurnOutcome> {
        let status = match self.engine.task_view() {
            Ok(view) => view.status,
            Err(err) => {
                self.error(&format!("failed to read task status: {err}"))?;
                return Ok(TurnOutcome::Continue);
            }
        };

        let started = match status {
            RunStatus::Idle => self.engine.submit(goal.to_owned()).await,
            RunStatus::Running => {
                self.line("a run is already active; use /resume")?;
                return Ok(TurnOutcome::Continue);
            }
            status if status.is_terminal() => self.engine.continue_task(goal.to_owned()).await,
            status => {
                self.error(&format!("cannot start a run from status {status:?}"))?;
                return Ok(TurnOutcome::Continue);
            }
        };

        match started {
            Ok((handle, events)) => self.drive(handle, events).await,
            Err(err) => {
                self.error(&format!("failed to start run: {err}"))?;
                Ok(TurnOutcome::Continue)
            }
        }
    }

    async fn resume(&mut self) -> io::Result<TurnOutcome> {
        let status = match self.engine.task_view() {
            Ok(view) => view.status,
            Err(err) => {
                self.error(&format!("failed to read task status: {err}"))?;
                return Ok(TurnOutcome::Continue);
            }
        };
        if status != RunStatus::Running {
            self.error(&format!("cannot resume from status {status:?}"))?;
            return Ok(TurnOutcome::Continue);
        }

        match self.engine.resume().await {
            Ok((handle, events)) => self.drive(handle, events).await,
            Err(err) => {
                self.error(&format!("failed to resume run: {err}"))?;
                Ok(TurnOutcome::Continue)
            }
        }
    }

    async fn drive(
        &mut self,
        handle: RunHandle,
        mut events: EventStream,
    ) -> io::Result<TurnOutcome> {
        let baseline = *self.cancel.borrow();
        let mut cancelling = false;
        let mut exit_after_drain = false;
        let mut pending_confirm = None;

        loop {
            tokio::select! {
                _ = wait_for_cancel(self.cancel.clone(), baseline), if !cancelling => {
                    self.line("cancelling current run...")?;
                    if let Err(err) = handle.cancel().await {
                        self.error(&format!("failed to request cancellation: {err}"))?;
                    }
                    cancelling = true;
                    pending_confirm = None;
                }
                event = events.recv() => {
                    let Some(event) = event else {
                        self.error("event stream closed before a terminal event")?;
                        break;
                    };
                    match self.render_event(event.event)? {
                        EventStep::Continue => {}
                        EventStep::Confirm(call_id) => pending_confirm = Some(call_id),
                        EventStep::Terminal => break,
                    }
                }
                answer = self.input.next_line(), if pending_confirm.is_some() && !cancelling => {
                    let call_id = pending_confirm.take().expect("guarded by pending_confirm");
                    match answer {
                        Some(answer) => {
                            let approved = matches!(
                                answer.trim().to_ascii_lowercase().as_str(),
                                "y" | "yes"
                            );
                            let decision = if approved {
                                Decision::Approve
                            } else {
                                Decision::Reject
                            };
                            if let Err(err) = handle.decide(&call_id, decision).await {
                                self.error(&format!("failed to submit confirmation: {err}"))?;
                            }
                        }
                        None => {
                            exit_after_drain = true;
                            if let Err(err) = handle.cancel().await {
                                self.error(&format!("failed to request cancellation: {err}"))?;
                            }
                            cancelling = true;
                        }
                    }
                }
            }
        }

        Ok(if exit_after_drain {
            TurnOutcome::Exit
        } else {
            TurnOutcome::Continue
        })
    }

    fn render_event(&mut self, event: Event) -> io::Result<EventStep> {
        match event {
            Event::Text { text } => self.line(&format!("assistant: {text}"))?,
            Event::TextDelta { .. } => {}
            Event::StreamReset => {}
            Event::ActionRequest { tool, args, .. } => {
                self.line(&format!("action: {tool} {args}"))?;
            }
            Event::NeedConfirm {
                call_id,
                tool,
                args,
            } => {
                self.prompt(&format!("confirm {tool} {args}? [y/N] "))?;
                return Ok(EventStep::Confirm(call_id));
            }
            Event::ActionResult {
                summary, is_error, ..
            } => {
                let marker = if is_error { " (error)" } else { "" };
                self.line(&format!("result{marker}: {summary}"))?;
            }
            Event::Done { answer, turns } => {
                self.line(&format!("done after {turns} turn(s): {answer}"))?;
                return Ok(EventStep::Terminal);
            }
            Event::Error { message, .. } => {
                self.error(&message)?;
                return Ok(EventStep::Terminal);
            }
        }
        Ok(EventStep::Continue)
    }

    fn line(&mut self, text: &str) -> io::Result<()> {
        writeln!(self.output, "{text}")
    }

    fn error(&mut self, text: &str) -> io::Result<()> {
        self.line(&format!("error: {text}"))
    }

    fn prompt(&mut self, text: &str) -> io::Result<()> {
        write!(self.output, "{text}")?;
        self.output.flush()
    }
}

enum EventStep {
    Continue,
    Confirm(String),
    Terminal,
}

async fn wait_for_cancel(mut cancel: watch::Receiver<u64>, baseline: u64) {
    loop {
        if *cancel.borrow() != baseline {
            return;
        }
        if cancel.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}
