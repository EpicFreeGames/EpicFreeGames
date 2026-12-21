#[cfg(test)]
use std::{
    collections::HashMap,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll, Waker},
};
use std::{future::Future, time::Duration};

use chrono::{DateTime, Utc};
use thiserror::Error;
use tokio::time::Instant;

#[derive(Clone)]
pub enum Clock {
    System,
    #[cfg(test)]
    Fake(Arc<FakeClock>),
}

#[derive(Debug, Error)]
#[error("timed out")]
pub struct Elapsed;

pub struct Interval {
    clock: Clock,
    period: Duration,
    next: Instant,
}

impl Clock {
    pub fn now(&self) -> Instant {
        match self {
            Self::System => Instant::now(),
            #[cfg(test)]
            Self::Fake(fake) => fake.now(),
        }
    }

    pub fn utc(&self) -> DateTime<Utc> {
        match self {
            Self::System => Utc::now(),
            #[cfg(test)]
            Self::Fake(fake) => fake.utc(),
        }
    }

    pub fn instant_at(&self, at: DateTime<Utc>) -> Instant {
        self.now() + (at - self.utc()).to_std().unwrap_or_default()
    }

    pub async fn sleep_until(&self, deadline: Instant) {
        match self {
            Self::System => tokio::time::sleep_until(deadline).await,
            #[cfg(test)]
            Self::Fake(fake) => {
                FakeSleep {
                    clock: Arc::clone(fake),
                    deadline,
                    id: None,
                }
                .await
            }
        }
    }

    pub async fn sleep(&self, duration: Duration) {
        self.sleep_until(self.now() + duration).await;
    }

    pub async fn timeout_at<F: Future>(
        &self,
        deadline: Instant,
        future: F,
    ) -> Result<F::Output, Elapsed> {
        tokio::select! {
            biased;
            output = future => Ok(output),
            () = self.sleep_until(deadline) => Err(Elapsed),
        }
    }

    pub async fn timeout<F: Future>(
        &self,
        duration: Duration,
        future: F,
    ) -> Result<F::Output, Elapsed> {
        self.timeout_at(self.now() + duration, future).await
    }

    pub fn interval(&self, period: Duration) -> Interval {
        Interval {
            clock: self.clone(),
            period,
            next: self.now(),
        }
    }
}

impl Interval {
    pub async fn tick(&mut self) {
        self.clock.sleep_until(self.next).await;
        self.next = self.clock.now() + self.period;
    }

    pub fn reset_immediately(&mut self) {
        self.next = self.clock.now();
    }
}

#[cfg(test)]
pub struct FakeClock {
    state: Mutex<FakeState>,
    sleepers_changed: tokio::sync::Notify,
}

#[cfg(test)]
struct FakeState {
    started_at: Instant,
    started_utc: DateTime<Utc>,
    elapsed: Duration,
    next_sleeper: u64,
    sleepers: HashMap<u64, (Instant, Waker)>,
}

#[cfg(test)]
impl Clock {
    pub fn fake() -> Self {
        Self::Fake(Arc::new(FakeClock {
            state: Mutex::new(FakeState {
                started_at: Instant::now(),
                started_utc: DateTime::from_timestamp(1_900_000_000, 0).unwrap(),
                elapsed: Duration::ZERO,
                next_sleeper: 0,
                sleepers: HashMap::new(),
            }),
            sleepers_changed: tokio::sync::Notify::new(),
        }))
    }

    pub fn advance(&self, duration: Duration) {
        let Self::Fake(fake) = self else {
            panic!("only a fake clock can be advanced");
        };
        let wakers = {
            let mut state = fake.state.lock().unwrap();
            state.elapsed += duration;
            let now = state.started_at + state.elapsed;
            state
                .sleepers
                .values()
                .filter(|(deadline, _)| *deadline <= now)
                .map(|(_, waker)| waker.clone())
                .collect::<Vec<_>>()
        };
        for waker in wakers {
            waker.wake();
        }
    }

    pub async fn sleeping_until(&self, deadline: Instant) {
        let Self::Fake(fake) = self else {
            panic!("only a fake clock tracks sleepers");
        };
        loop {
            let changed = fake.sleepers_changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            let is_sleeping = fake
                .state
                .lock()
                .unwrap()
                .sleepers
                .values()
                .any(|(sleeper, _)| *sleeper == deadline);
            if is_sleeping {
                return;
            }
            changed.await;
        }
    }
}

#[cfg(test)]
impl FakeClock {
    fn now(&self) -> Instant {
        let state = self.state.lock().unwrap();
        state.started_at + state.elapsed
    }

    fn utc(&self) -> DateTime<Utc> {
        let state = self.state.lock().unwrap();
        state.started_utc + chrono::Duration::from_std(state.elapsed).unwrap()
    }
}

#[cfg(test)]
struct FakeSleep {
    clock: Arc<FakeClock>,
    deadline: Instant,
    id: Option<u64>,
}

#[cfg(test)]
impl Future for FakeSleep {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let this = &mut *self;
        let mut state = this.clock.state.lock().unwrap();
        if state.started_at + state.elapsed >= this.deadline {
            if let Some(id) = this.id.take() {
                state.sleepers.remove(&id);
            }
            return Poll::Ready(());
        }
        let id = *this.id.get_or_insert_with(|| {
            state.next_sleeper += 1;
            state.next_sleeper
        });
        let is_new = state
            .sleepers
            .insert(id, (this.deadline, cx.waker().clone()))
            .is_none();
        drop(state);
        if is_new {
            this.clock.sleepers_changed.notify_waiters();
        }
        Poll::Pending
    }
}

#[cfg(test)]
impl Drop for FakeSleep {
    fn drop(&mut self) {
        if let Some(id) = self.id.take() {
            self.clock.state.lock().unwrap().sleepers.remove(&id);
        }
    }
}
