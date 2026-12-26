mod diff;
mod ui;

use std::collections::VecDeque;
use std::future::pending;
use std::io::{self, BufRead, ErrorKind, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::thread;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use tokio::signal::unix::{Signal, SignalKind, signal};
use tokio::sync::mpsc::{self, Receiver};
use tokio_util::sync::CancellationToken;

use crate::agent::agent_loop::{AgentEvent, AgentLoop, TurnControl, TurnOutcome};
use crate::llms::{Llm, ResponseEvent, TextPhase, Usage};
use crate::session_store::SessionStore;

#[derive(Parser)]
#[command(version, about)]
pub(crate) struct Args {
    /// Run one task, or omit for interactive mode
    pub task: Option<String>,
    /// Disable OpenAI's hosted Web Search tool
    #[arg(long)]
    pub(crate) no_web_search: bool,
    /// Resume a saved session from its original working directory
    #[arg(long)]
    pub(crate) resume: Option<String>,
    #[command(subcommand)]
    pub(crate) command: Option<CliCommand>,
}

enum Command {
    Prompt(String),
    Steer(String),
    FollowUp(String),
    Diff(Option<PathBuf>),
    Cancel,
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
                for session in SessionStore::list(out_dir)? {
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
            SessionAction::Delete { id } => SessionStore::delete(out_dir, &id),
        }
    }
}

pub(crate) async fn run<'tools, 'llm, L: Llm>(
    args: Args,
    store: SessionStore,
    mut agent_loop: AgentLoop<'tools, 'llm, L>,
    ui_config: UiConfig<'_>,
) -> Result<ExitCode> {
    let workspace = ui_config.workspace;
    let mut session = if let Some(id) = args.resume.as_deref() {
        store.resume(id)?
    } else {
        store.create()?
    };
    let mut next_prompt = args.task;
    let one_shot = next_prompt.is_some();
    let interactive = io::stdin().is_terminal();
    let use_tui = !one_shot && interactive && io::stdout().is_terminal();
    let mut terminal_ui = use_tui
        .then(|| ui::TerminalUi::new(&ui_config))
        .transpose()?;
    let mut input = (!use_tui && (!one_shot || interactive))
        .then(read_lines)
        .transpose()?;
    let mut interrupt = signal(SignalKind::interrupt()).context("could not listen for Ctrl+C")?;
    if !use_tui {
        eprintln!("Session {}", session.id());
    }
    let mut follow_ups = VecDeque::new();
    if !one_shot && !use_tui {
        eprintln!(
            "Enter a task. During a task, another line steers it and /follow-up <task> queues a task."
        );
        eprintln!("Use /cancel or Ctrl+C to stop the current task, and /exit to quit.");
    }
    let (events, mut ui_events) = mpsc::unbounded_channel();

    loop {
        let prompt = match next_prompt.take() {
            Some(prompt) => prompt,
            None => {
                let result = if let Some(ui) = terminal_ui.as_mut() {
                    wait_for_tui_prompt(ui, &mut interrupt, workspace).await?
                } else {
                    wait_for_prompt(&mut input, &mut interrupt, workspace).await?
                };
                match result {
                    Some(prompt) => prompt,
                    None => return Ok(ExitCode::SUCCESS),
                }
            }
        };
        if let Some(ui) = terminal_ui.as_mut() {
            ui.add_user_prompt(&prompt);
        }
        let cancellation = CancellationToken::new();
        let (steer, steering) = mpsc::unbounded_channel();
        let control = TurnControl {
            cancellation: cancellation.clone(),
            steering,
            on_status: if use_tui { ui::no_status } else { print_status },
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
                    action = next_ui_action(&mut terminal_ui) => {
                        if let Some(ui) = terminal_ui.as_mut() {
                            match action? {
                                ui::Action::Submit(line) => {
                                    match parse_command(&line) {
                                        Ok(Some(Command::Prompt(prompt) | Command::Steer(prompt))) => {
                                            if cancellation.is_cancelled() {
                                                ui.add_notice("Task is stopping. Enter a new task after it stops.");
                                            } else if steer.send(prompt.clone()).is_ok() {
                                                ui.add_user_prompt(&prompt);
                                            }
                                        }
                                        Ok(Some(Command::FollowUp(prompt))) if !one_shot => {
                                            follow_ups.push_back(prompt);
                                            ui.add_notice("Follow-up queued.");
                                        }
                                        Ok(Some(Command::FollowUp(_))) => {
                                            ui.add_notice("Follow-up requires conversation mode.");
                                        }
                                        Ok(Some(Command::Diff(path))) => ui.request_diff(workspace, path),
                                        Ok(Some(Command::Cancel)) => cancellation.cancel(),
                                        Ok(Some(Command::Exit)) => {
                                            exiting = true;
                                            cancellation.cancel();
                                        }
                                        Ok(None) => {}
                                        Err(message) => ui.add_notice(message),
                                    }
                                }
                                ui::Action::Cancel => cancellation.cancel(),
                                ui::Action::Exit => {
                                    exiting = true;
                                    cancellation.cancel();
                                }
                                ui::Action::Redraw => {}
                            }
                            ui.draw()?;
                        }
                    }
                    result = &mut run => break result,
                    event = ui_events.recv() => {
                        if let Some(event) = event {
                            handle_agent_event(terminal_ui.as_mut(), event)?;
                        }
                    }
                    command = async {
                        match &mut input {
                            Some(lines) => read_command(lines).await,
                            None => pending().await,
                        }
                    }, if !exiting => {
                        match command? {
                            Some(Command::Prompt(prompt) | Command::Steer(prompt)) => {
                                if cancellation.is_cancelled() {
                                    eprintln!("Task is stopping. Enter a new task at the next prompt.");
                                } else if steer.send(prompt).is_ok() {
                                    eprintln!("Steering queued.");
                                }
                            }
                            Some(Command::FollowUp(prompt)) if !one_shot => {
                                follow_ups.push_back(prompt);
                                eprintln!("Follow-up queued.");
                            }
                            Some(Command::FollowUp(_)) => eprintln!("Follow-up requires conversation mode."),
                            Some(Command::Diff(path)) => print_diff(workspace, path.as_deref()).await?,
                            Some(Command::Cancel) => cancellation.cancel(),
                            Some(Command::Exit) => {
                                exiting = true;
                                cancellation.cancel();
                            }
                            None => input = None,
                        }
                    }
                }
            }
        };

        while let Ok(event) = ui_events.try_recv() {
            handle_agent_event(terminal_ui.as_mut(), event)?;
        }
        if let Some(ui) = terminal_ui.as_mut() {
            ui.finish_turn(&usage);
        } else {
            print_usage(&usage);
        }
        if one_shot {
            return match result? {
                TurnOutcome::Completed => Ok(ExitCode::SUCCESS),
                TurnOutcome::Cancelled => {
                    eprintln!("Task cancelled.");
                    Ok(ExitCode::from(130))
                }
            };
        }
        if exiting {
            return Ok(ExitCode::SUCCESS);
        }
        match result {
            Ok(TurnOutcome::Completed) => next_prompt = follow_ups.pop_front(),
            Ok(TurnOutcome::Cancelled) => {
                if let Some(ui) = terminal_ui.as_mut() {
                    ui.add_notice("Task cancelled. Changes made before interruption may remain.");
                } else {
                    eprintln!("Task cancelled.");
                }
            }
            Err(error) => {
                if let Some(ui) = terminal_ui.as_mut() {
                    ui.add_notice(format!("daiku: {error:#}"));
                } else {
                    eprintln!("daiku: {error:#}");
                }
            }
        }
    }
}

fn handle_agent_event(terminal_ui: Option<&mut ui::TerminalUi>, event: AgentEvent) -> Result<()> {
    if let Some(ui) = terminal_ui {
        ui.handle_agent_event(event);
        return Ok(());
    }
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

async fn next_ui_action(ui: &mut Option<ui::TerminalUi>) -> Result<ui::Action> {
    match ui {
        Some(ui) => ui.next_action().await,
        None => pending().await,
    }
}

async fn print_diff(workspace: &Path, path: Option<&Path>) -> Result<()> {
    let patch = diff::collect(workspace, path).await?;
    if patch.is_empty() {
        println!("No changed files.");
        return Ok(());
    }
    write_text(&patch)
}

fn print_status(text: &str) {
    eprintln!("{text}");
}

async fn wait_for_prompt(
    input: &mut Option<Receiver<io::Result<String>>>,
    interrupt: &mut Signal,
    workspace: &Path,
) -> Result<Option<String>> {
    let Some(lines) = input else {
        return Ok(None);
    };
    eprint!("daiku> ");
    loop {
        let command = tokio::select! {
            biased;
            _ = interrupt.recv() => return Ok(None),
            command = read_command(lines) => command?,
        };
        match command {
            Some(Command::Prompt(prompt)) => return Ok(Some(prompt)),
            None | Some(Command::Exit) => return Ok(None),
            Some(Command::Diff(path)) => print_diff(workspace, path.as_deref()).await?,
            Some(_) => eprintln!("No task is running."),
        }
    }
}

async fn read_command(lines: &mut Receiver<io::Result<String>>) -> Result<Option<Command>> {
    while let Some(line) = lines.recv().await {
        let line = line.context("could not read terminal input")?;
        match parse_command(&line) {
            Ok(Some(command)) => return Ok(Some(command)),
            Ok(None) => {}
            Err(message) => eprintln!("{message}"),
        }
    }
    Ok(None)
}

fn parse_command(line: &str) -> Result<Option<Command>, &'static str> {
    let line = line.trim();
    let (command, argument) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
    let argument = argument.trim();
    let command = match command {
        "" => return Ok(None),
        "/steer" if argument.is_empty() => return Err("Use /steer <instruction>."),
        "/follow-up" if argument.is_empty() => return Err("Use /follow-up <task>."),
        "/steer" => Command::Steer(argument.to_owned()),
        "/follow-up" => Command::FollowUp(argument.to_owned()),
        "/diff" => Command::Diff((!argument.is_empty()).then(|| PathBuf::from(argument))),
        "/cancel" if argument.is_empty() => Command::Cancel,
        "/exit" if argument.is_empty() => Command::Exit,
        _ => Command::Prompt(line.to_owned()),
    };
    Ok(Some(command))
}

fn read_lines() -> Result<Receiver<io::Result<String>>> {
    let (sender, receiver) = mpsc::channel(32);
    thread::Builder::new()
        .name("daiku-stdin".into())
        .spawn(move || {
            for line in io::stdin().lock().lines() {
                if line
                    .as_ref()
                    .is_err_and(|error| error.kind() == ErrorKind::Interrupted)
                {
                    continue;
                }
                let failed = line.is_err();
                if sender.blocking_send(line).is_err() || failed {
                    break;
                }
            }
        })
        .context("could not start terminal input reader")?;
    Ok(receiver)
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

fn print_usage(usage: &Usage) {
    if let Some(summary) = usage.summary() {
        eprintln!("{summary}");
    }
}
