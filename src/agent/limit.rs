use std::fmt;
use std::future::Future;
use std::time::Duration;

use anyhow::Result;
use tokio::time::{Instant, sleep_until};
use tokio_util::sync::CancellationToken;

pub(crate) const MICROS_PER_DOLLAR: f64 = 1_000_000.0;

pub(crate) struct Limit {
    timeout: Duration,
    tool_timeout: Duration,
    max_steps: usize,
    max_cost_micros: u64,
    pub deadline: Instant,
    cancellation: CancellationToken,
    steps: usize,
    cost_micros: Option<u64>,
}

#[derive(Debug)]
pub(crate) enum Stopped {
    Cancelled,
    Deadline,
    StepLimit(usize),
    CostLimit { cost: u64, limit: u64 },
    UsageUnavailable,
}

impl fmt::Display for Stopped {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => write!(f, "task cancelled"),
            Self::Deadline => write!(f, "task reached its time limit"),
            Self::StepLimit(steps) => write!(f, "task reached the limit of {steps} steps"),
            Self::CostLimit { cost, limit } => write!(
                f,
                "task reached its estimated API cost limit (${:.2} spent, ${:.2} limit)",
                *cost as f64 / MICROS_PER_DOLLAR,
                *limit as f64 / MICROS_PER_DOLLAR,
            ),
            Self::UsageUnavailable => {
                write!(f, "cannot enforce TASK_MAX_USD without response usage")
            }
        }
    }
}

impl std::error::Error for Stopped {}

impl Limit {
    pub(crate) const MAX_RETRIES: u32 = 5;
    pub(crate) const MAX_TOOL_OUTPUT_BYTES: usize = 10 * 1024;

    pub fn new(
        timeout: Duration,
        tool_timeout: Duration,
        max_steps: usize,
        max_cost_micros: u64,
    ) -> Self {
        Self {
            timeout,
            tool_timeout,
            max_steps,
            max_cost_micros,
            deadline: Instant::now() + timeout,
            cancellation: CancellationToken::new(),
            steps: 0,
            cost_micros: Some(0),
        }
    }

    pub fn tool_timeout(&self) -> Duration {
        self.tool_timeout
    }

    pub fn start(&mut self, cancellation: CancellationToken) {
        self.deadline = Instant::now() + self.timeout;
        self.cancellation = cancellation;
        self.steps = 0;
        self.cost_micros = Some(0);
    }

    pub fn check_active(&self) -> Result<(), Stopped> {
        if self.cancellation.is_cancelled() {
            return Err(Stopped::Cancelled);
        }
        if Instant::now() >= self.deadline {
            return Err(Stopped::Deadline);
        }
        Ok(())
    }

    pub async fn wait<T>(&self, work: impl Future<Output = T>) -> Result<T, Stopped> {
        self.check_active()?;
        tokio::select! {
            biased;
            _ = self.cancellation.cancelled() => Err(Stopped::Cancelled),
            _ = sleep_until(self.deadline) => Err(Stopped::Deadline),
            result = work => Ok(result),
        }
    }

    pub fn record_cost(&mut self, cost_micros: Option<u64>) {
        self.cost_micros = self
            .cost_micros
            .zip(cost_micros)
            .map(|(total, cost)| total.saturating_add(cost));
    }

    pub fn check_cost(&self) -> Result<(), Stopped> {
        let limit = self.max_cost_micros;
        if limit == 0 {
            return Ok(());
        }
        let cost = self.cost_micros.ok_or(Stopped::UsageUnavailable)?;
        if cost >= limit {
            return Err(Stopped::CostLimit { cost, limit });
        }
        Ok(())
    }

    pub fn check_next_step(&self) -> Result<(), Stopped> {
        self.check_active()?;
        self.check_cost()?;
        if self.steps >= self.max_steps {
            return Err(Stopped::StepLimit(self.max_steps));
        }
        Ok(())
    }

    pub fn start_step(&mut self) -> Result<(), Stopped> {
        self.check_next_step()?;
        self.steps += 1;
        Ok(())
    }
}
