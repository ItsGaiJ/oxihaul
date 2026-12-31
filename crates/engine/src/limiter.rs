//! Speed limits.

use std::sync::Mutex;
use std::time::Duration;

use tokio::time::{Instant, sleep};

/// Longest wait before looking at the limit again, so changes apply quickly.
const LONGEST_WAIT: Duration = Duration::from_millis(200);

/// Shares a number of bytes per second between everything that calls [`take`].
///
/// [`take`]: Limiter::take
#[derive(Debug)]
pub struct Limiter(Mutex<Bucket>);

#[derive(Debug)]
struct Bucket {
    /// Bytes per second.
    rate: Option<u64>,
    /// Bytes that may be used now. Below zero means waiting.
    ready: f64,
    filled: Instant,
}

impl Limiter {
    pub fn new(rate: Option<u64>) -> Self {
        Self(Mutex::new(Bucket {
            rate: rate.filter(|&rate| rate > 0),
            ready: 0.0,
            filled: Instant::now(),
        }))
    }

    /// Changes the limit, also for downloads that are waiting. `None` or 0
    /// removes it.
    pub fn set(&self, rate: Option<u64>) {
        let mut bucket = self.0.lock().unwrap();
        bucket.rate = rate.filter(|&rate| rate > 0);
        bucket.ready = 0.0;
        bucket.filled = Instant::now();
    }

    /// Bytes per second.
    pub fn rate(&self) -> Option<u64> {
        self.0.lock().unwrap().rate
    }

    /// Waits until `amount` bytes fit within the limit.
    pub async fn take(&self, amount: usize) {
        let mut left = amount as f64;
        while let Some(wait) = self.take_some(&mut left) {
            sleep(wait.min(LONGEST_WAIT)).await;
        }
    }

    fn take_some(&self, left: &mut f64) -> Option<Duration> {
        let mut bucket = self.0.lock().unwrap();
        let rate = bucket.rate? as f64;
        let now = Instant::now();
        let earned = now.duration_since(bucket.filled).as_secs_f64() * rate;
        // Save up a tenth of a second at most, so pauses don't cause bursts.
        bucket.ready = (bucket.ready + earned).min((rate / 10.0).max(1.0));
        bucket.filled = now;
        let used = left.min(bucket.ready).max(0.0);
        bucket.ready -= used;
        *left -= used;
        if *left < 1.0 {
            return None;
        }
        // Ask again once a small part is ready, so several callers share fairly.
        let next = left.min(rate / 20.0).max(1.0);
        Some(Duration::from_secs_f64(next / rate))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[tokio::test(start_paused = true)]
    async fn holds_the_rate() {
        let limiter = Limiter::new(Some(100_000));
        let start = Instant::now();
        for _ in 0..50 {
            limiter.take(10_000).await;
        }
        let seconds = start.elapsed().as_secs_f64();
        assert!((4.8..5.3).contains(&seconds), "{seconds}");
    }

    #[tokio::test(start_paused = true)]
    async fn is_shared_between_callers() {
        let limiter = Arc::new(Limiter::new(Some(100_000)));
        let start = Instant::now();
        let tasks: Vec<_> = (0..5)
            .map(|_| {
                let limiter = limiter.clone();
                tokio::spawn(async move { limiter.take(100_000).await })
            })
            .collect();
        for task in tasks {
            task.await.unwrap();
        }
        let seconds = start.elapsed().as_secs_f64();
        assert!((4.8..5.5).contains(&seconds), "{seconds}");
    }

    #[tokio::test(start_paused = true)]
    async fn removing_the_limit_frees_waiting_callers() {
        let limiter = Arc::new(Limiter::new(Some(1)));
        let waiting = tokio::spawn({
            let limiter = limiter.clone();
            async move { limiter.take(1_000_000).await }
        });
        sleep(Duration::from_secs(1)).await;
        limiter.set(None);
        let start = Instant::now();
        waiting.await.unwrap();
        assert!(start.elapsed() < Duration::from_millis(500));
    }

    #[tokio::test(start_paused = true)]
    async fn no_limit_means_no_waiting() {
        let start = Instant::now();
        Limiter::new(None).take(usize::MAX / 2).await;
        Limiter::new(Some(0)).take(usize::MAX / 2).await;
        assert_eq!(start.elapsed(), Duration::ZERO);
    }
}
