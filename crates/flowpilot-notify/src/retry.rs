//! Retry configuration for notification delivery.
//!
//! Provides configurable retry logic with exponential backoff for transient
//! failures when sending notifications to external services.

use std::time::Duration;

/// Configuration for retry behavior on notification delivery.
#[derive(Debug, Clone)]
pub struct RetryConfig {
    /// Maximum number of retry attempts (0 = no retries).
    pub max_retries: u32,
    /// Initial delay between retries.
    pub initial_delay: Duration,
    /// Maximum delay between retries (caps exponential backoff).
    pub max_delay: Duration,
    /// Multiplier for exponential backoff (delay *= multiplier each retry).
    pub backoff_multiplier: f64,
}

impl Default for RetryConfig {
    fn default() -> Self {
        Self {
            max_retries: 3,
            initial_delay: Duration::from_millis(500),
            max_delay: Duration::from_secs(10),
            backoff_multiplier: 2.0,
        }
    }
}

impl RetryConfig {
    /// Create a new retry config with custom settings.
    pub fn new(max_retries: u32, initial_delay: Duration) -> Self {
        Self {
            max_retries,
            initial_delay,
            ..Default::default()
        }
    }

    /// Create a config that disables retries.
    pub fn no_retries() -> Self {
        Self {
            max_retries: 0,
            ..Default::default()
        }
    }

    /// Calculate delay for a given attempt number (0-indexed).
    pub fn delay_for_attempt(&self, attempt: u32) -> Duration {
        if attempt == 0 {
            return Duration::ZERO;
        }

        let multiplier = self.backoff_multiplier.powi(attempt as i32 - 1);
        let delay_ms = self.initial_delay.as_millis() as f64 * multiplier;
        let delay = Duration::from_millis(delay_ms as u64);

        delay.min(self.max_delay)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_config() {
        let config = RetryConfig::default();
        assert_eq!(config.max_retries, 3);
        assert_eq!(config.initial_delay, Duration::from_millis(500));
        assert_eq!(config.max_delay, Duration::from_secs(10));
    }

    #[test]
    fn test_no_retries() {
        let config = RetryConfig::no_retries();
        assert_eq!(config.max_retries, 0);
    }

    #[test]
    fn test_delay_for_attempt() {
        let config = RetryConfig {
            max_retries: 5,
            initial_delay: Duration::from_millis(100),
            max_delay: Duration::from_secs(10),
            backoff_multiplier: 2.0,
        };

        // Attempt 0: no delay
        assert_eq!(config.delay_for_attempt(0), Duration::ZERO);
        // Attempt 1: initial delay
        assert_eq!(config.delay_for_attempt(1), Duration::from_millis(100));
        // Attempt 2: 100 * 2 = 200ms
        assert_eq!(config.delay_for_attempt(2), Duration::from_millis(200));
        // Attempt 3: 100 * 4 = 400ms
        assert_eq!(config.delay_for_attempt(3), Duration::from_millis(400));
    }

    #[test]
    fn test_delay_capped_at_max() {
        let config = RetryConfig {
            max_retries: 10,
            initial_delay: Duration::from_secs(1),
            max_delay: Duration::from_secs(5),
            backoff_multiplier: 10.0,
        };

        // Attempt 3 would be 1 * 100 = 100s, but capped at 5s
        assert_eq!(config.delay_for_attempt(3), Duration::from_secs(5));
    }
}
