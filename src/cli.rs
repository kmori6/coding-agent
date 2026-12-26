mod diff;
mod ui;

use std::collections::VecDeque;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use tokio::signal::unix::{Signal, SignalKind, signal};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::agent::agent_loop::{AgentEvent, AgentLoop, TurnControl, TurnOutcome};
use crate::llms::{Llm, ResponseEvent, TextPhase, Usage};
use crate::session::Session;

#[derive(Parser)]
#[command(version, about)]
pub(crate) struct Args {
    /// Run one task, or omit to open the terminal UI
    pub task: Option<String>,
    /// Resume a saved session from its original working directory
    #[arg(long)]
    pub(crate) resume: Option<String>,
    #[command(subcommand)]
    pub(crate) command: Option<CliCommand>,
}

enum Command {
    Prompt(String),
    FollowUp(String),
    Diff(Option<PathBuf>),
    Exit,
}

pub(crate) struct UiConfig<'a> {
    pub workspace: &'a Path,
    pub model: &'a str,
    pub reasoning_effort: &'a str,
    pub compact_threshold: Option<u64>,
}

#[derive(Subcommand)]
pub(crate) enum CliCommand {
    /// Manage locally saved sessions
    Session {
        #[command(subcommand)]
        action: SessionAction,
    },
}

#[derive(Subcommand)]
pub(crate) enum SessionAction {
    /// List sessions, optionally matching an ID or working directory
    List { search: Option<String> },
    /// Delete a saved session
    Delete { id: String },
}

impl CliCommand {
    pub fn run(self, out_dir: &Path) -> Result<()> {
        let Self::Session { action } = self;
        match action {
            SessionAction::List { search } => {
                let search = search.map(|query| query.to_lowercase());
                for session in Session::list(out_dir)? {
                    let id = session.id;
                    let workspace = session.workspace.to_string_lossy();
                    if search.as_ref().is_none_or(|query| {
                        id.to_lowercase().contains(query)
                            || workspace.to_lowercase().contains(query)
                    }) {
                        println!("{id}\t{workspace:?}");
                    }
                }
                Ok(())
            }
            SessionAction::Delete { id } => Session::delete(out_dir, &id),
        }
    }
}

pub(crate) async fn run<L: Llm>(
    args: Args,
    out_dir: &Path,
    mut agent_loop: AgentLoop<'_, '_, L>,
    ui_config: UiConfig<'_>,
) -> Result<ExitCode> {
    let mut interrupt = signal(SignalKind::interrupt()).context("could not listen for Ctrl+C")?;
    let mut session = if let Some(id) = args.resume.as_deref() {
        Session::resume(out_dir, ui_config.workspace, id)?
    } else {
        Session::create(out_dir, ui_config.workspace)?
    };
    if let Some(prompt) = args.task {
        return run_single_task(&mut agent_loop, &mut session, prompt, &mut interrupt).await;
    }

    let mut ui = ui::TerminalUi::new(&ui_config)?;
    let workspace = ui_config.workspace;
    let mut follow_ups = VecDeque::new();
    let mut next_prompt = None;
    let (events, mut ui_events) = mpsc::unbounded_channel();

    loop {
        let prompt = match next_prompt.take() {
            Some(prompt) => prompt,
            None => {
                let Some(prompt) = wait_for_tui_prompt(&mut ui, &mut interrupt, workspace).await?
                else {
                    return Ok(ExitCode::SUCCESS);
                };
                prompt
            }
        };
        ui.add_user_prompt(&prompt);

        let cancellation = CancellationToken::new();
        let (steer, steering) = mpsc::unbounded_channel();
        let control = TurnControl {
            cancellation: cancellation.clone(),
            steering,
            on_status: ui::no_status,
            events: events.clone(),
        };
        let mut usage = Usage::default();
        let mut exiting = false;
        let result = {
            let run = agent_loop.run(&mut session, prompt, &mut usage, control);
            tokio::pin!(run);

            loop {
                tokio::select! {
                    biased;
                    _ = interrupt.recv() => cancellation.cancel(),
                    action = ui.next_action(), if !exiting => {
                        match action? {
                            ui::Action::Submit(line) => match parse_command(&line) {
                                Ok(Some(Command::Prompt(prompt))) => {
                                    if cancellation.is_cancelled() {
                                        ui.add_notice("Task is stopping. Enter a new task after it stops.");
                                    } else if steer.send(prompt.clone()).is_ok() {
                                        ui.add_user_prompt(&prompt);
                                    }
                                }
                                Ok(Some(Command::FollowUp(prompt))) => {
                                    follow_ups.push_back(prompt);
                                    ui.add_notice("Follow-up queued.");
                                }
                                Ok(Some(Command::Diff(path))) => ui.request_diff(workspace, path),
                                Ok(Some(Command::Exit)) => {
                                    exiting = true;
                                    cancellation.cancel();
                                }
                                Ok(None) => {}
                                Err(message) => ui.add_notice(message),
                            },
                            ui::Action::Cancel => cancellation.cancel(),
                            ui::Action::Exit => {
                                exiting = true;
                                cancellation.cancel();
                            }
                            ui::Action::Redraw => {}
                        }
                        ui.draw()?;
                    }
                    result = &mut run => break result,
                    Some(event) = ui_events.recv() => ui.handle_agent_event(event),
                }
            }
        };

        while let Ok(event) = ui_events.try_recv() {
            ui.handle_agent_event(event);
        }
        ui.finish_turn(&usage);
        if exiting {
            return Ok(ExitCode::SUCCESS);
        }
        match result {
            Ok(TurnOutcome::Completed) => next_prompt = follow_ups.pop_front(),
            Ok(TurnOutcome::Cancelled) => {
                ui.add_notice("Task cancelled. Changes made before interruption may remain.");
            }
            Err(error) => ui.add_notice(format!("daiku: {error:#}")),
        }
    }
}

async fn run_single_task<L: Llm>(
    agent_loop: &mut AgentLoop<'_, '_, L>,
    session: &mut Session,
    prompt: String,
    interrupt: &mut Signal,
) -> Result<ExitCode> {
    eprintln!("Session {}", session.id());
    let (events, mut responses) = mpsc::unbounded_channel();
    let cancellation = CancellationToken::new();
    let control = TurnControl {
        cancellation: cancellation.clone(),
        steering: mpsc::unbounded_channel().1,
        on_status: |text| eprintln!("{text}"),
        events,
    };
    let mut usage = Usage::default();
    let result = {
        let run = agent_loop.run(session, prompt, &mut usage, control);
        tokio::pin!(run);

        loop {
            tokio::select! {
                biased;
                _ = interrupt.recv() => cancellation.cancel(),
                result = &mut run => break result,
                Some(event) = responses.recv() => write_answer(event)?,
            }
        }
    };

    while let Ok(event) = responses.try_recv() {
        write_answer(event)?;
    }
    if let Some(summary) = usage.summary() {
        eprintln!("{summary}");
    }
    match result? {
        TurnOutcome::Completed => Ok(ExitCode::SUCCESS),
        TurnOutcome::Cancelled => {
            eprintln!("Task cancelled.");
            Ok(ExitCode::from(130))
        }
    }
}

fn write_answer(event: AgentEvent) -> Result<()> {
    if let AgentEvent::Response(ResponseEvent::TextDelta {
        phase: TextPhase::Answer,
        text,
        ..
    }) = event
    {
        write_text(&text)?;
    }
    Ok(())
}

async fn wait_for_tui_prompt(
    ui: &mut ui::TerminalUi,
    interrupt: &mut Signal,
    workspace: &Path,
) -> Result<Option<String>> {
    ui.draw()?;
    loop {
        tokio::select! {
            _ = interrupt.recv() => return Ok(None),
            action = ui.next_action() => {
                match action? {
                    ui::Action::Submit(line) => match parse_command(&line) {
                        Ok(Some(Command::Prompt(prompt))) => return Ok(Some(prompt)),
                        Ok(Some(Command::Diff(path))) => ui.request_diff(workspace, path),
                        Ok(Some(Command::Exit)) => return Ok(None),
                        Ok(Some(_)) => ui.add_notice("No task is running."),
                        Ok(None) => {}
                        Err(message) => ui.add_notice(message),
                    },
                    ui::Action::Exit | ui::Action::Cancel => return Ok(None),
                    ui::Action::Redraw => {}
                }
                ui.draw()?;
            }
        }
    }
}

fn parse_command(line: &str) -> Result<Option<Command>, &'static str> {
    let line = line.trim();
    let (command, argument) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
    let argument = argument.trim();
    let command = match command {
        "" => return Ok(None),
        "/follow-up" if argument.is_empty() => return Err("Use /follow-up <task>."),
        "/follow-up" => Command::FollowUp(argument.to_owned()),
        "/diff" => Command::Diff((!argument.is_empty()).then(|| PathBuf::from(argument))),
        "/exit" if argument.is_empty() => Command::Exit,
        _ => Command::Prompt(line.to_owned()),
    };
    Ok(Some(command))
}

fn write_text(text: &str) -> Result<()> {
    let control = |character: char| character.is_control() && !matches!(character, '\n' | '\t');
    let mut stdout = io::stdout().lock();
    if text.contains(control) {
        stdout.write_all(text.replace(control, "�").as_bytes())?;
    } else {
        stdout.write_all(text.as_bytes())?;
    }
    stdout.flush()?;
    Ok(())
}
