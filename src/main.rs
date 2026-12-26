mod agent;
mod cli;
mod llms;
mod repositories;
mod responses;
mod session;
mod session_store;
mod tools;

use std::collections::HashMap;
use std::env;
use std::fs::OpenOptions;
use std::io::ErrorKind;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, ensure};
use clap::Parser;

use agent::agent_loop::AgentLoop;
use agent::context::{Context as AgentContext, DEFAULT_COMPACT_THRESHOLD};
use agent::limit::Limit;
use agent::prompt::Prompt;
use agent::{MICROS_PER_DOLLAR, ToolExecutor};
use repositories::session_store::SessionStoreRepository;
use session_store::SessionStore;

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    match run(cli::Args::parse()).await {
        Ok(code) => code,
        Err(error) => {
            eprintln!("daiku: {error:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run(mut args: cli::Args) -> Result<ExitCode> {
    ensure!(
        !args
            .task
            .as_ref()
            .is_some_and(|task| task.trim().is_empty()),
        "provide a task"
    );
    let workspace = env::current_dir()
        .and_then(|path| path.canonicalize())
        .context("could not open the working directory")?;
    let out_dir = session_out_dir()?;
    if let Some(command) = args.command.take() {
        command.run(&out_dir)?;
        return Ok(ExitCode::SUCCESS);
    }
    let env_file: HashMap<String, String> = match OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(workspace.join(".env"))
    {
        Ok(file) => {
            let metadata = file.metadata().context("could not inspect .env")?;
            ensure!(
                metadata.is_file() && metadata.nlink() == 1,
                ".env must be a regular file without hard links"
            );
            dotenvy::from_read_iter(file)
                .collect::<Result<_, _>>()
                .map_err(|_| anyhow!("could not parse .env"))?
        }
        Err(error) if error.kind() == ErrorKind::NotFound => HashMap::new(),
        Err(error) => return Err(error).context("could not open .env"),
    };
    let setting = |name: &str| env::var(name).ok().or_else(|| env_file.get(name).cloned());
    let key = setting("OPENAI_API_KEY").unwrap_or_default();
    ensure!(
        !key.trim().is_empty(),
        "set OPENAI_API_KEY in the environment or the workspace's .env"
    );
    let model = setting("OPENAI_MODEL")
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "gpt-6-luna".to_owned());
    let reasoning_effort = setting("OPENAI_REASONING_EFFORT")
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "high".to_owned());

    let timeout = Duration::from_secs(
        setting("TASK_MAX_SECS")
            .as_deref()
            .unwrap_or("1800")
            .parse()
            .context("TASK_MAX_SECS must be a positive integer")?,
    );
    ensure!(
        !timeout.is_zero() && Instant::now().checked_add(timeout).is_some(),
        "TASK_MAX_SECS is out of range"
    );
    let tool_timeout = Duration::from_secs(
        setting("TOOL_MAX_SECS")
            .as_deref()
            .unwrap_or("600")
            .parse()
            .context("TOOL_MAX_SECS must be a positive integer")?,
    );
    ensure!(
        !tool_timeout.is_zero() && Instant::now().checked_add(tool_timeout).is_some(),
        "TOOL_MAX_SECS is out of range"
    );
    let max_steps = setting("TASK_MAX_STEPS")
        .as_deref()
        .unwrap_or("32")
        .parse::<usize>()
        .context("TASK_MAX_STEPS must be a positive integer")?;
    ensure!(max_steps > 0, "TASK_MAX_STEPS must be a positive integer");
    let max_usd = setting("TASK_MAX_USD")
        .as_deref()
        .unwrap_or("5")
        .parse::<f64>()
        .context("TASK_MAX_USD must be a nonnegative dollar amount")?;
    let max_cost_micros = (max_usd * MICROS_PER_DOLLAR).round();
    ensure!(
        max_usd >= 0.0
            && (0.0..u64::MAX as f64).contains(&max_cost_micros)
            && (max_usd == 0.0 || max_cost_micros >= 1.0),
        "TASK_MAX_USD is out of range"
    );

    let compact_threshold = setting("CONTEXT_COMPACT_TOKENS")
        .map(|value| {
            value
                .parse::<u64>()
                .context("CONTEXT_COMPACT_TOKENS must be an integer")
        })
        .transpose()?
        .unwrap_or(DEFAULT_COMPACT_THRESHOLD);
    ensure!(
        compact_threshold == 0 || compact_threshold >= 1000,
        "CONTEXT_COMPACT_TOKENS must be at least 1000, or 0 to disable compaction"
    );
    let prompt = Prompt::new(&workspace).context("could not build the task prompt")?;
    let client = llms::OpenAi::new(
        &key,
        model.clone(),
        reasoning_effort.clone(),
        max_cost_micros > 0.0,
        !args.no_web_search,
    )?;
    let registered_tools: [&dyn tools::Tool; 4] = [
        &tools::ReadTool,
        &tools::EditTool,
        &tools::WriteTool,
        &tools::ShellTool,
    ];
    let executor = ToolExecutor::new(&workspace, &registered_tools);
    let compact_threshold = (compact_threshold != 0).then_some(compact_threshold);
    let context = AgentContext::new(compact_threshold);
    let session_repository = SessionStoreRepository::new(&out_dir.join("session.jsonl"));
    let store = SessionStore::new(&out_dir, &workspace, session_repository);
    let limit = Limit::new(timeout, tool_timeout, max_steps, max_cost_micros as u64);
    let agent_loop = AgentLoop::new(prompt, &client, executor, limit, context);
    cli::run(
        args,
        store,
        agent_loop,
        cli::UiConfig {
            workspace: &workspace,
            model: &model,
            reasoning_effort: &reasoning_effort,
            compact_threshold,
        },
    )
    .await
}

fn session_out_dir() -> Result<PathBuf> {
    let state = env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/state")))
        .filter(|path| path.is_absolute())
        .context("set XDG_STATE_HOME or HOME to an absolute directory")?;
    Ok(state.join("daiku/sessions"))
}
