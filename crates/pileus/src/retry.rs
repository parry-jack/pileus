//! Retries, rate limits, and the delays after wrong passwords.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Duration;

use tokio::time::Instant;

use crate::error::{Error, ErrorKind, Result};

/// The longest wait accepted from Apple, so that a mistake there does not stop a program for good.
const MAX_QUIET: Duration = Duration::from_secs(24 * 60 * 60);

/// The number of wrong tries in a row without a delay.
const FREE_TRIES: u32 = 2;
/// The delay after one more wrong try. It doubles with each further one.
const FIRST_WAIT: Duration = Duration::from_secs(5);
const LONGEST_WAIT: Duration = Duration::from_secs(60 * 60);
/// A locked account counts as this many wrong tries.
const LOCKED: u32 = 6;

/// How often to try a request when Apple is busy, and how long to wait in between.
///
/// The default is six attempts. The delay before the second one is about 2 seconds and then doubles, up to 60 seconds.
/// Each delay is shortened at random by up to half, so that parallel calls do not retry at the same moment.
///
/// If Apple answers with `Retry-After`, all calls of this process for the same account wait that long. If it is longer
/// than [`max_delay`](Self::max_delay), they return [`ErrorKind::Busy`] at once and send nothing until the time is
/// over. [`Error::retry_after`] has the time that remains.
///
/// Only calls that are safe to retry are retried: see [`photos::Library`](crate::photos::Library).
///
/// ```
/// use std::time::Duration;
/// use pileus::{ICloud, RetryPolicy};
///
/// let patient = RetryPolicy::default().max_attempts(10).max_delay(Duration::from_secs(300));
/// let builder = ICloud::builder().retry_policy(patient);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetryPolicy {
    max_attempts: u32,
    initial_delay: Duration,
    max_delay: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self { max_attempts: 6, initial_delay: Duration::from_secs(2), max_delay: Duration::from_secs(60) }
    }
}

impl RetryPolicy {
    /// Sends every request once and never waits. After a `Retry-After`, calls return [`ErrorKind::Busy`] until the time
    /// is over.
    pub const fn none() -> Self {
        Self { max_attempts: 1, initial_delay: Duration::ZERO, max_delay: Duration::ZERO }
    }

    /// The maximum number of attempts, including the first one. Zero counts as one.
    pub const fn max_attempts(mut self, n: u32) -> Self {
        self.max_attempts = n;
        self
    }

    /// The delay before the second attempt. It doubles with each further one.
    pub const fn initial_delay(mut self, d: Duration) -> Self {
        self.initial_delay = d;
        self
    }

    /// The longest delay between two attempts. If Apple asks for a longer one, the call fails at once.
    pub const fn max_delay(mut self, d: Duration) -> Self {
        self.max_delay = d;
        self
    }

    /// Counts the tries of one call.
    pub(crate) fn attempts(self) -> Attempts {
        Attempts { policy: self, failed: 0 }
    }

    /// The delay after `failed` tries. `random` is between 0 and 1. `None` if Apple asks for more than `max_delay`.
    fn delay(&self, failed: u32, retry_after: Option<Duration>, random: f64) -> Option<Duration> {
        let quiet = match retry_after {
            Some(wait) if wait > self.max_delay => return None,
            Some(wait) => wait + self.spread(random),
            None => Duration::ZERO,
        };
        let factor = 2u32.checked_pow(failed.saturating_sub(1)).unwrap_or(u32::MAX);
        let backoff = self.initial_delay.saturating_mul(factor).min(self.max_delay);
        let shortened = backoff.as_secs_f64() * (1.0 - random.clamp(0.0, 1.0) / 2.0);
        let backoff = Duration::try_from_secs_f64(shortened).unwrap_or(backoff);
        Some(backoff.max(quiet))
    }

    /// Added to a `Retry-After`, so that parallel calls do not retry at the same moment.
    fn spread(&self, random: f64) -> Duration {
        self.initial_delay.min(self.max_delay).min(Duration::from_secs(5)).mul_f64(random.clamp(0.0, 1.0))
    }
}

/// The end of the current `Retry-After`, which all requests respect.
#[derive(Debug, Default)]
pub(crate) struct Quiet {
    until: Mutex<Option<Instant>>,
}

impl Quiet {
    /// Records a `Retry-After` that starts now. A shorter one does not replace a longer one.
    pub(crate) fn note(&self, wait: Duration) {
        let end = Instant::now() + wait.min(MAX_QUIET);
        let mut until = self.until.lock().unwrap_or_else(PoisonError::into_inner);
        *until = (*until).max(Some(end));
    }

    fn rest(&self) -> Option<Duration> {
        let until = *self.until.lock().unwrap_or_else(PoisonError::into_inner);
        until?.checked_duration_since(Instant::now()).filter(|rest| !rest.is_zero())
    }

    /// Waits until a request may be sent.
    ///
    /// # Errors
    ///
    /// `Busy`, at once, if the wait is longer than the policy allows.
    pub(crate) async fn wait(&self, operation: &'static str, policy: RetryPolicy) -> Result<()> {
        self.over(policy).await.map_err(|rest| {
            let words = format!("retry in {} s", rest.as_secs() + 1);
            Error::new(ErrorKind::Busy, operation).with_retry_after(Some(rest)).with_detail(words)
        })
    }

    /// Waits until the time is over, or returns what remains if that is longer than the policy allows.
    async fn over(&self, policy: RetryPolicy) -> Result<(), Duration> {
        while let Some(rest) = self.rest() {
            if rest > policy.max_delay {
                return Err(rest);
            }
            tokio::time::sleep(rest + policy.spread(random())).await;
        }
        Ok(())
    }
}

/// Counts wrong passwords or codes, and delays further tries, so that a program in a loop does not get the account
/// locked.
#[derive(Debug, Default)]
pub(crate) struct Tries {
    wrong: Mutex<u32>,
    quiet: Quiet,
    /// Held during a try, so that they run one after another.
    turn: tokio::sync::Mutex<()>,
}

impl Tries {
    /// Waits until the next try is allowed. It ends when the guard is dropped.
    ///
    /// # Errors
    ///
    /// `TooManyTries`, at once, if the wait is longer than the policy allows.
    pub(crate) async fn next(
        &self,
        operation: &'static str,
        policy: RetryPolicy,
    ) -> Result<tokio::sync::MutexGuard<'_, ()>> {
        let turn = self.turn.lock().await;
        self.quiet.over(policy).await.map_err(|rest| {
            let words = format!("the next one is possible in {} s", rest.as_secs() + 1);
            Error::new(ErrorKind::TooManyTries, operation).with_retry_after(Some(rest)).with_detail(words)
        })?;
        Ok(turn)
    }

    /// Records the result of a try.
    pub(crate) fn note<T>(&self, result: &Result<T>) {
        let mut wrong = self.wrong.lock().unwrap_or_else(PoisonError::into_inner);
        *wrong = match result.as_ref().map_err(Error::kind) {
            Ok(_) => 0,
            Err(ErrorKind::WrongPassword | ErrorKind::WrongCode) => wrong.saturating_add(1),
            Err(ErrorKind::AccountLocked) => wrong.saturating_add(1).max(LOCKED),
            // The answer said nothing about the password.
            Err(_) => return,
        };
        self.quiet.note(Self::wait(*wrong));
    }

    /// The delay after this many wrong tries in a row.
    fn wait(wrong: u32) -> Duration {
        let Some(doubled) = wrong.checked_sub(FREE_TRIES + 1) else { return Duration::ZERO };
        FIRST_WAIT.saturating_mul(2u32.checked_pow(doubled).unwrap_or(u32::MAX)).min(LONGEST_WAIT)
    }
}

/// The limits of one account, shared by every [`ICloud`](crate::ICloud) in the process.
#[derive(Debug, Default)]
pub(crate) struct Restraint {
    pub quiet: Quiet,
    pub passwords: Tries,
}

impl Restraint {
    /// Returns the limits of an account on a server. They are kept while they have an effect.
    pub(crate) fn of(server: &str, account: &str) -> Arc<Self> {
        static ALL: LazyLock<Mutex<HashMap<String, Arc<Restraint>>>> = LazyLock::new(Mutex::default);
        let mut all = ALL.lock().unwrap_or_else(PoisonError::into_inner);
        all.retain(|_, restraint| Arc::strong_count(restraint) > 1 || restraint.matters());
        all.entry(format!("{server} {}", account.trim().to_lowercase())).or_default().clone()
    }

    fn matters(&self) -> bool {
        let wrong = *self.passwords.wrong.lock().unwrap_or_else(PoisonError::into_inner);
        wrong > 0 || self.quiet.rest().is_some()
    }
}

/// Counts the tries of one request.
#[derive(Debug)]
pub(crate) struct Attempts {
    policy: RetryPolicy,
    failed: u32,
}

impl Attempts {
    /// Waits until the next try. Returns the error at once after the last one, or if Apple asks for a longer wait than
    /// the policy allows.
    pub(crate) async fn pause(&mut self, error: Error) -> Result<()> {
        self.failed = self.failed.saturating_add(1);
        if self.failed >= self.policy.max_attempts {
            return Err(error);
        }
        let Some(delay) = self.policy.delay(self.failed, error.retry_after(), random()) else { return Err(error) };
        tokio::time::sleep(delay).await;
        Ok(())
    }
}

/// A number between 0 and 1. Without a random source there is no jitter.
fn random() -> f64 {
    getrandom::u32().map_or(0.0, |n| f64::from(n) / f64::from(u32::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ErrorKind;

    const SECOND: Duration = Duration::from_secs(1);

    #[test]
    fn pauses_double_up_to_a_limit() {
        let policy = RetryPolicy::default();
        let delays = [1, 2, 3, 4, 5, 6, 400].map(|failed| policy.delay(failed, None, 0.0).unwrap().as_secs());
        assert_eq!(delays, [2, 4, 8, 16, 32, 60, 60]);
        assert_eq!(policy.delay(1, None, 1.0), Some(SECOND), "jitter takes up to a half");
    }

    #[test]
    fn nobody_comes_back_before_apple_wants_it() {
        let policy = RetryPolicy::default();
        assert_eq!(policy.delay(1, Some(30 * SECOND), 0.0), Some(30 * SECOND));
        assert_eq!(policy.delay(1, Some(30 * SECOND), 0.5), Some(31 * SECOND), "with jitter");
        assert_eq!(policy.delay(1, Some(60 * SECOND), 0.0), Some(60 * SECOND));
        assert_eq!(policy.delay(1, Some(61 * SECOND), 0.0), None, "more than max_delay");
        assert_eq!(policy.delay(4, Some(SECOND), 0.0), Some(16 * SECOND));
    }

    #[tokio::test(start_paused = true)]
    async fn a_pause_is_one_for_all() {
        let (quiet, policy) = (Quiet::default(), RetryPolicy::default());
        let start = Instant::now();
        quiet.wait("test", policy).await.unwrap();
        assert_eq!(start.elapsed(), Duration::ZERO);

        quiet.note(30 * SECOND);
        quiet.note(5 * SECOND);
        quiet.wait("test", policy).await.unwrap();
        assert!((30 * SECOND..=33 * SECOND).contains(&start.elapsed()), "{:?}", start.elapsed());

        // Longer than `max_delay`: nothing is sent, and the error has the time that remains.
        quiet.note(3600 * SECOND);
        let error = quiet.wait("test", policy).await.unwrap_err();
        assert_eq!((error.kind(), error.retry_after()), (ErrorKind::Busy, Some(3600 * SECOND)));
        tokio::time::advance(3000 * SECOND).await;
        let error = quiet.wait("test", policy).await.unwrap_err();
        assert_eq!(error.retry_after(), Some(600 * SECOND));
        assert_eq!(policy.attempts().pause(error).await.unwrap_err().retry_after(), Some(600 * SECOND));
        tokio::time::advance(600 * SECOND).await;
        quiet.wait("test", policy).await.unwrap();

        // More than a day is taken for a mistake.
        quiet.note(Duration::MAX);
        tokio::time::advance((24 * 3600 - 100) * SECOND).await;
        assert_eq!(quiet.wait("test", policy).await.unwrap_err().retry_after(), Some(100 * SECOND));
        tokio::time::advance(100 * SECOND).await;
        quiet.wait("test", policy).await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn whoever_guesses_gets_nowhere() {
        let (tries, policy) = (Tries::default(), RetryPolicy::default());
        let says = |kind| Err::<(), _>(Error::new(kind, "test"));
        let start = Instant::now();
        let mut waited = Vec::new();
        for _ in 0..6 {
            drop(tries.next("test", policy).await.unwrap());
            waited.push(start.elapsed().as_secs());
            tries.note(&says(ErrorKind::WrongPassword));
        }
        // 0, 0, 5, 10, 20 seconds, each with up to 2 more.
        assert_eq!(waited[..3], [0, 0, 0]);
        assert!((5..=7).contains(&waited[3]) && (35..=41).contains(&waited[5]), "{waited:?}");
        tokio::time::advance(40 * SECOND).await;
        drop(tries.next("test", policy).await.unwrap());
        // Longer than `max_delay`. An answer that says nothing about the password changes nothing.
        tries.note(&says(ErrorKind::WrongPassword));
        tries.note(&says(ErrorKind::Network));
        let error = tries.next("test", policy).await.unwrap_err();
        assert_eq!((error.kind(), error.retry_after()), (ErrorKind::TooManyTries, Some(80 * SECOND)));
        assert!(!error.is_transient());
        tokio::time::advance(80 * SECOND).await;
        drop(tries.next("test", policy).await.unwrap());
        tries.note(&Ok(()));
        tries.note(&says(ErrorKind::WrongPassword));
        assert_eq!(tries.quiet.rest(), None);
        tries.note(&says(ErrorKind::AccountLocked));
        assert_eq!(tries.quiet.rest(), Some(40 * SECOND));
        assert_eq!(Tries::wait(u32::MAX), LONGEST_WAIT);
    }

    #[test]
    fn an_account_is_known_again() {
        let one = Restraint::of("https://a", "Someone@example.com ");
        assert!(Arc::ptr_eq(&one, &Restraint::of("https://a", "someone@example.com")));
        assert!(!Arc::ptr_eq(&one, &Restraint::of("https://b", "someone@example.com")));
        assert!(!Arc::ptr_eq(&one, &Restraint::of("https://a", "somebody.else@example.com")));
        // The limits are kept without a handle, but only while they have an effect.
        let address = Arc::as_ptr(&one);
        one.passwords.note(&Err::<(), _>(Error::new(ErrorKind::WrongPassword, "test")));
        drop(one);
        let one = Restraint::of("https://a", "someone@example.com");
        assert_eq!(Arc::as_ptr(&one), address);
        one.passwords.note(&Ok(()));
        assert!(!one.matters());
    }

    #[test]
    fn strange_policies_do_no_harm() {
        let endless = RetryPolicy::default().initial_delay(Duration::MAX).max_delay(Duration::MAX);
        assert_eq!(endless.delay(u32::MAX, None, 0.0), Some(Duration::MAX));
        assert!(endless.delay(1, Some(SECOND), 1.0).is_some(), "no overflow");
        assert_eq!(RetryPolicy::none().delay(3, Some(SECOND), 0.3), None);
        assert_eq!(RetryPolicy::none().delay(3, None, 0.3), Some(Duration::ZERO));
    }

    #[tokio::test(start_paused = true)]
    async fn no_pause_after_the_last_try() {
        let busy = || Error::new(ErrorKind::Busy, "test");
        let start = Instant::now();
        let mut attempts = RetryPolicy::default().attempts();
        for _ in 0..5 {
            attempts.pause(busy()).await.unwrap();
        }
        let waited = start.elapsed();
        assert!((31 * SECOND..=62 * SECOND).contains(&waited), "{waited:?}");
        assert_eq!(attempts.pause(busy()).await.unwrap_err().kind(), ErrorKind::Busy);
        assert_eq!(start.elapsed(), waited);

        assert!(RetryPolicy::none().attempts().pause(busy()).await.is_err());
        assert!(RetryPolicy::default().max_attempts(0).attempts().pause(busy()).await.is_err());
    }
}
