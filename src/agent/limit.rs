use std::fmt;
use std::future::Future;
use std::time::Duration;

use anyhow::Result;
use tokio::time::{Instant, sleep_until};
use tokio_util::sync::CancellationToken;

pub(crate) struct Limit {
    timeout: Duration,
    tool_timeout: Duration,
    max_steps: usize,
    pub deadline: Instant,
    cancellation: CancellationToken,
    steps: usize,
}

#[derive(Debug)]
pub(crate) enum Stopped {
    Cancelled,
    Deadline,
    StepLimit(usize),
}

impl fmt::Display for Stopped {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => write!(f, "task cancelled"),
            Self::Deadline => write!(f, "task reached its time limit"),
            Self::StepLimit(steps) => write!(f, "task reached the limit of {steps} steps"),
        }
    }
}

impl std::error::Error for Stopped {}

impl Limit {
    pub(crate) const MAX_RETRIES: u32 = 5;
    pub(crate) const MAX_TOOL_OUTPUT_BYTES: usize = 10 * 1024;

    pub fn new(timeout: Duration, tool_timeout: Duration, max_steps: usize) -> Self {
        Self {
            timeout,
            tool_timeout,
            max_steps,
            deadline: Instant::now() + timeout,
            cancellation: CancellationToken::new(),
            steps: 0,
        }
    }

    pub fn tool_timeout(&self) -> Duration {
        self.tool_timeout
    }

    pub fn start(&mut self, cancellation: CancellationToken) {
        self.deadline = Instant::now() + self.timeout;
        self.cancellation = cancellation;
        self.steps = 0;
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

    pub fn check_next_step(&self) -> Result<(), Stopped> {
        self.check_active()?;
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
