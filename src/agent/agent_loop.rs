use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context as _, Result};
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;

use crate::agent::context::Context;
use crate::agent::execution::ToolExecutor;
use crate::agent::limit::{Limit, Stopped};
use crate::agent::prompt::Prompt;
use crate::llms::{Llm, Response, ResponseEvent, Retryable, TextPhase, Usage};
use crate::responses::message::Message;
use crate::responses::tool_call::{ToolCall, ToolCallOutput};
use crate::session::{Outcome, Record, Session};

pub(crate) struct TurnControl {
    pub cancellation: CancellationToken,
    pub steering: UnboundedReceiver<String>,
    pub on_status: fn(&str),
    pub events: tokio::sync::mpsc::UnboundedSender<AgentEvent>,
}

#[derive(Debug)]
pub(crate) enum AgentEvent {
    ModelRequestStarted,
    Response(ResponseEvent),
    Status(String),
    ToolStarted {
        call_id: String,
        name: String,
        arguments: String,
    },
    ToolFinished {
        call_id: String,
        name: String,
        failure: Option<String>,
    },
    ContextUsage(u64),
}

pub(crate) enum TurnOutcome {
    Completed,
    Cancelled,
}

pub(crate) struct AgentLoop<'tools, 'llm, L: Llm> {
    prompt: Prompt,
    llm: &'llm L,
    executor: ToolExecutor<'tools>,
    limit: Limit,
    context: Context,
}

impl<'tools, 'llm, L: Llm> AgentLoop<'tools, 'llm, L> {
    pub(crate) fn new(
        prompt: Prompt,
        llm: &'llm L,
        executor: ToolExecutor<'tools>,
        limit: Limit,
        context: Context,
    ) -> Self {
        Self {
            prompt,
            llm,
            executor,
            limit,
            context,
        }
    }

    pub(crate) async fn run(
        &mut self,
        session: &mut Session,
        user_prompt: String,
        usage: &mut Usage,
        mut control: TurnControl,
    ) -> Result<TurnOutcome> {
        let result: Result<()> = async {
            self.limit.start(control.cancellation.clone());
            self.context.restore(session.history());

            session.append_record(Record::Input {
                item: serde_json::to_value(Message::user(self.prompt.guidance.to_string()))?,
            })?;
            session.append_record(Record::Input {
                item: serde_json::to_value(Message::user(user_prompt))?,
            })?;

            loop {
                self.limit.check_active()?;
                while let Ok(prompt) = control.steering.try_recv() {
                    session.append_record(Record::Input {
                        item: serde_json::to_value(Message::user(prompt))?,
                    })?;
                }
                let mut last_answer = None;
                let _ = control.events.send(AgentEvent::ModelRequestStarted);
                let response = self
                    .reason(
                        session.history(),
                        control.on_status,
                        &control.events,
                        |event| {
                            if let ResponseEvent::TextDelta {
                                item_id,
                                phase: TextPhase::Answer,
                                text,
                            } = &event
                                && let Some(character) = text.chars().next_back()
                            {
                                last_answer = Some((item_id.clone(), character));
                            }
                            control
                                .events
                                .send(AgentEvent::Response(event))
                                .map_err(|_| anyhow::anyhow!("terminal UI event receiver closed"))
                        },
                    )
                    .await;
                if let Some((item_id, last_char)) = &last_answer
                    && *last_char != '\n'
                {
                    control
                        .events
                        .send(AgentEvent::Response(ResponseEvent::TextDelta {
                            item_id: item_id.clone(),
                            phase: TextPhase::Answer,
                            text: "\n".to_owned(),
                        }))
                        .map_err(|_| anyhow::anyhow!("terminal UI event receiver closed"))?;
                }
                let response = response.context("OpenAI inference failed")?;
                self.limit.record_cost(response.estimated_cost_micros);
                if let Some(response_usage) = &response.usage {
                    usage.input_tokens += response_usage.input_tokens;
                    usage.input_tokens_details.cached_tokens +=
                        response_usage.input_tokens_details.cached_tokens;
                    usage.input_tokens_details.cache_write_tokens +=
                        response_usage.input_tokens_details.cache_write_tokens;
                    usage.output_tokens += response_usage.output_tokens;
                    let _ = control
                        .events
                        .send(AgentEvent::ContextUsage(response_usage.input_tokens));
                }
                if response.status != "completed" {
                    let reason = response
                        .error
                        .map(|error| error.message)
                        .or_else(|| response.incomplete_details.map(|details| details.reason));
                    anyhow::bail!(
                        "OpenAI response stopped: {}",
                        reason.unwrap_or(response.status)
                    );
                }

                let calls = Self::parse_tool_calls(&response.output)?;
                let text = response.reply_text();
                if last_answer.is_none() && !text.is_empty() {
                    let item_id = response
                        .output
                        .iter()
                        .find(|item| item["type"] == "message" && item["phase"] != "commentary")
                        .and_then(|item| item["id"].as_str())
                        .unwrap_or_default()
                        .to_owned();
                    control
                        .events
                        .send(AgentEvent::Response(ResponseEvent::TextDelta {
                            item_id: item_id.clone(),
                            phase: TextPhase::Answer,
                            text: format!("{text}{}", if text.ends_with('\n') { "" } else { "\n" }),
                        }))
                        .map_err(|_| anyhow::anyhow!("terminal UI event receiver closed"))?;
                    last_answer = Some((item_id, '\n'));
                }
                let mut sources: Vec<String> = Vec::new();
                for url in response.source_urls() {
                    if !text.contains(url) && !sources.iter().any(|source| source == url) {
                        sources.push(url.to_owned());
                    }
                }
                if !sources.is_empty() {
                    let item_id = last_answer
                        .as_ref()
                        .map(|(item_id, _)| item_id.clone())
                        .unwrap_or_default();
                    control
                        .events
                        .send(AgentEvent::Response(ResponseEvent::TextDelta {
                            item_id,
                            phase: TextPhase::Answer,
                            text: format!("\nSources\n{}\n", sources.join("\n")),
                        }))
                        .map_err(|_| anyhow::anyhow!("terminal UI event receiver closed"))?;
                }
                let has_commentary = response
                    .output
                    .iter()
                    .any(|item| item["type"] == "message" && item["phase"] == "commentary");
                if calls.is_empty() && text.is_empty() && !has_commentary {
                    anyhow::bail!("OpenAI returned no final reply");
                }
                let response_start = session.history().len();
                let status = self.context.observe_response(
                    response_start,
                    &response.output,
                    response.usage.as_ref(),
                );
                session.append_record(Record::Response {
                    items: response.output,
                })?;
                if let Some(status) = status {
                    (control.on_status)(&status);
                    let _ = control.events.send(AgentEvent::Status(status));
                }

                if calls.is_empty() {
                    self.limit.check_cost()?;
                    let mut steered = text.is_empty();
                    while let Ok(prompt) = control.steering.try_recv() {
                        session.append_record(Record::Input {
                            item: serde_json::to_value(Message::user(prompt))?,
                        })?;
                        steered = true;
                    }
                    if steered {
                        continue;
                    }
                    return Ok(());
                }
                if let Err(error) = self.limit.check_next_step() {
                    for call in calls {
                        Self::append_tool_result(
                            session,
                            call.output(format!("Tool skipped: {error}")),
                        )?;
                    }
                    return Err(error.into());
                }
                if self.limit.check_active().is_ok() {
                    for call in &calls {
                        (control.on_status)(&format!("Tool: {}", call.name.escape_default()));
                        let _ = control.events.send(AgentEvent::ToolStarted {
                            call_id: call.call_id.clone(),
                            name: call.name.clone(),
                            arguments: call.arguments.clone(),
                        });
                    }
                }
                let tool_timeout = self.limit.tool_timeout();
                let events = control.events.clone();
                let finished_calls = Arc::new(Mutex::new(HashSet::new()));
                let finished_in_executor = Arc::clone(&finished_calls);
                let execution = self
                    .limit
                    .wait(
                        self.executor
                            .execute(&calls, tool_timeout, move |call, output| {
                                if let Ok(mut finished) = finished_in_executor.lock() {
                                    finished.insert(call.call_id.clone());
                                }
                                let _ = events.send(AgentEvent::ToolFinished {
                                    call_id: call.call_id.clone(),
                                    name: call.name.clone(),
                                    failure: tool_failure(output),
                                });
                            }),
                    )
                    .await;
                let outputs = match execution {
                    Ok(outputs) => outputs,
                    Err(stopped) => calls
                        .iter()
                        .map(|call| {
                            let already_finished = finished_calls
                                .lock()
                                .is_ok_and(|finished| finished.contains(&call.call_id));
                            if !already_finished {
                                let _ = control.events.send(AgentEvent::ToolFinished {
                                    call_id: call.call_id.clone(),
                                    name: call.name.clone(),
                                    failure: Some(stopped.to_string()),
                                });
                            }
                            format!("{stopped}. Changes made before interruption may remain.")
                        })
                        .collect(),
                };
                for (call, output) in calls.into_iter().zip(outputs) {
                    Self::append_tool_result(session, call.output(output))?;
                }
                self.limit.check_active()?;
            }
        }
        .await;

        let outcome = match &result {
            Ok(()) => Outcome::Completed,
            Err(error) if matches!(error.downcast_ref::<Stopped>(), Some(Stopped::Cancelled)) => {
                Outcome::Cancelled
            }
            Err(_) => Outcome::Error,
        };
        session.append_record(Record::TurnFinished {
            outcome,
            usage: *usage,
        })?;
        if matches!(outcome, Outcome::Cancelled) {
            return Ok(TurnOutcome::Cancelled);
        }
        result.map(|()| TurnOutcome::Completed)
    }

    async fn reason(
        &mut self,
        history: &[Value],
        on_status: fn(&str),
        events: &tokio::sync::mpsc::UnboundedSender<AgentEvent>,
        mut on_event: impl FnMut(ResponseEvent) -> Result<()>,
    ) -> Result<Response> {
        let tools = self.executor.definitions();
        let request = self
            .context
            .request(history, &self.prompt.instructions, &tools);
        let mut retries = 0;
        loop {
            self.limit.start_step()?;
            let mut streamed = false;
            let attempt = self
                .limit
                .wait(self.llm.respond(request, |event| {
                    if matches!(event, ResponseEvent::TextDelta { .. }) {
                        streamed = true;
                    }
                    on_event(event)
                }))
                .await?;
            match attempt {
                Ok(response) => return Ok(response),
                Err(error) => {
                    let Some(transient) = error.downcast_ref::<Retryable>() else {
                        return Err(error);
                    };
                    if streamed || retries >= Limit::MAX_RETRIES {
                        return Err(error);
                    }
                    self.limit.check_next_step()?;
                    let delay =
                        Duration::from_secs(1 << retries).max(transient.after.unwrap_or_default());
                    retries += 1;
                    on_status("Temporary OpenAI error. Retrying.");
                    let _ = events.send(AgentEvent::Status(
                        "Temporary OpenAI error. Retrying.".to_owned(),
                    ));
                    self.limit.wait(sleep(delay)).await?;
                }
            }
        }
    }

    fn parse_tool_calls(items: &[Value]) -> Result<Vec<ToolCall>> {
        let calls = items
            .iter()
            .filter(|item| item["type"] == ToolCall::TYPE)
            .map(ToolCall::deserialize)
            .collect::<Result<Vec<_>, _>>()
            .context("invalid function call in the OpenAI response")?;
        let mut call_ids = HashSet::new();
        for call in &calls {
            if call.call_id.is_empty() || !call_ids.insert(call.call_id.as_str()) {
                anyhow::bail!("invalid function call ID in the OpenAI response");
            }
        }
        Ok(calls)
    }

    fn append_tool_result(session: &mut Session, mut output: ToolCallOutput) -> Result<()> {
        const NOTE: &str = "\n[Output truncated.]";
        if output.output.len() > Limit::MAX_TOOL_OUTPUT_BYTES {
            let end = output
                .output
                .floor_char_boundary(Limit::MAX_TOOL_OUTPUT_BYTES - NOTE.len());
            output.output.truncate(end);
            output.output.push_str(NOTE);
        }
        session.append_record(Record::ToolResult {
            item: serde_json::to_value(output)?,
        })?;
        Ok(())
    }
}

fn tool_failure(output: &str) -> Option<String> {
    let error = output
        .strip_prefix("Tool error: ")
        .or_else(|| output.starts_with("Tool timed out.").then_some(output))?;
    let detail = error
        .rsplit_once("\nstderr:\n")
        .and_then(|(_, stderr)| stderr.lines().find(|line| !line.trim().is_empty()))
        .or_else(|| error.lines().next())
        .unwrap_or(error);
    Some(detail.trim().chars().take(256).collect())
}
