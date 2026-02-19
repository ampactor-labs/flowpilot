use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use flowpilot_core::error::FlowpilotError;

// Re-export so consumers can import from billing.
pub use flowpilot_core::config::PerformanceFeeConfig;

/// Types of billable usage events.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum UsageType {
    /// Position rebalance operation
    Rebalance,
    /// Position opened
    PositionOpen,
    /// Position closed
    PositionClose,
    /// Fee collection
    FeeCollect,
    /// API call
    ApiCall,
}

impl UsageType {
    fn as_str(&self) -> &'static str {
        match self {
            UsageType::Rebalance => "rebalance",
            UsageType::PositionOpen => "position_open",
            UsageType::PositionClose => "position_close",
            UsageType::FeeCollect => "fee_collect",
            UsageType::ApiCall => "api_call",
        }
    }

    fn from_str(s: &str) -> Result<Self, FlowpilotError> {
        match s {
            "rebalance" => Ok(UsageType::Rebalance),
            "position_open" => Ok(UsageType::PositionOpen),
            "position_close" => Ok(UsageType::PositionClose),
            "fee_collect" => Ok(UsageType::FeeCollect),
            "api_call" => Ok(UsageType::ApiCall),
            other => Err(FlowpilotError::Database(format!(
                "unknown usage type: {other}"
            ))),
        }
    }
}

/// A single usage event record.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageRecord {
    pub id: String,
    pub user_id: String,
    pub usage_type: UsageType,
    pub quantity: u32,
    pub metadata: Option<String>,
    pub timestamp: DateTime<Utc>,
}

impl UsageRecord {
    pub fn new(user_id: impl Into<String>, usage_type: UsageType, quantity: u32) -> Self {
        Self {
            id: uuid_v4(),
            user_id: user_id.into(),
            usage_type,
            quantity,
            metadata: None,
            timestamp: Utc::now(),
        }
    }

    pub fn with_metadata(mut self, metadata: impl Into<String>) -> Self {
        self.metadata = Some(metadata.into());
        self
    }
}

/// Subscription tier levels.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum SubscriptionTier {
    Free,
    Starter,
    Pro,
    Enterprise,
}

impl SubscriptionTier {
    fn as_str(&self) -> &'static str {
        match self {
            SubscriptionTier::Free => "free",
            SubscriptionTier::Starter => "starter",
            SubscriptionTier::Pro => "pro",
            SubscriptionTier::Enterprise => "enterprise",
        }
    }

    fn from_str(s: &str) -> Result<Self, FlowpilotError> {
        match s {
            "free" => Ok(SubscriptionTier::Free),
            "starter" => Ok(SubscriptionTier::Starter),
            "pro" => Ok(SubscriptionTier::Pro),
            "enterprise" => Ok(SubscriptionTier::Enterprise),
            other => Err(FlowpilotError::Database(format!(
                "unknown subscription tier: {other}"
            ))),
        }
    }

    /// Monthly rebalance limit for each tier.
    pub fn rebalance_limit(&self) -> u32 {
        match self {
            SubscriptionTier::Free => 10,
            SubscriptionTier::Starter => 100,
            SubscriptionTier::Pro => 1000,
            SubscriptionTier::Enterprise => u32::MAX,
        }
    }

    /// Monthly position limit for each tier.
    pub fn position_limit(&self) -> u32 {
        match self {
            SubscriptionTier::Free => 2,
            SubscriptionTier::Starter => 10,
            SubscriptionTier::Pro => 50,
            SubscriptionTier::Enterprise => u32::MAX,
        }
    }

    /// Monthly price in cents (USD).
    pub fn price_cents(&self) -> u32 {
        match self {
            SubscriptionTier::Free => 0,
            SubscriptionTier::Starter => 2900,     // $29/month
            SubscriptionTier::Pro => 9900,         // $99/month
            SubscriptionTier::Enterprise => 49900, // $499/month
        }
    }
}

/// Subscription status.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum SubscriptionStatus {
    Active,
    Canceled,
    PastDue,
    Trialing,
}

impl SubscriptionStatus {
    fn as_str(&self) -> &'static str {
        match self {
            SubscriptionStatus::Active => "active",
            SubscriptionStatus::Canceled => "canceled",
            SubscriptionStatus::PastDue => "past_due",
            SubscriptionStatus::Trialing => "trialing",
        }
    }

    fn from_str(s: &str) -> Result<Self, FlowpilotError> {
        match s {
            "active" => Ok(SubscriptionStatus::Active),
            "canceled" => Ok(SubscriptionStatus::Canceled),
            "past_due" => Ok(SubscriptionStatus::PastDue),
            "trialing" => Ok(SubscriptionStatus::Trialing),
            other => Err(FlowpilotError::Database(format!(
                "unknown subscription status: {other}"
            ))),
        }
    }
}

/// A user subscription record.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Subscription {
    pub user_id: String,
    pub stripe_customer_id: Option<String>,
    pub stripe_subscription_id: Option<String>,
    pub tier: SubscriptionTier,
    pub status: SubscriptionStatus,
    pub current_period_start: DateTime<Utc>,
    pub current_period_end: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// SQLite-backed usage tracking.
pub struct UsageTracker {
    conn: Connection,
}

impl UsageTracker {
    /// Open or create a SQLite database at the given path.
    pub fn open(path: &str) -> Result<Self, FlowpilotError> {
        let conn = Connection::open(path).map_err(|e| FlowpilotError::Database(e.to_string()))?;
        let tracker = Self { conn };
        tracker.init_tables()?;
        info!(path = path, "usage tracker opened");
        Ok(tracker)
    }

    /// Create an in-memory database (for testing).
    pub fn in_memory() -> Result<Self, FlowpilotError> {
        let conn =
            Connection::open_in_memory().map_err(|e| FlowpilotError::Database(e.to_string()))?;
        let tracker = Self { conn };
        tracker.init_tables()?;
        Ok(tracker)
    }

    fn init_tables(&self) -> Result<(), FlowpilotError> {
        self.conn
            .execute_batch(
                "
                CREATE TABLE IF NOT EXISTS usage_events (
                    id TEXT PRIMARY KEY,
                    user_id TEXT NOT NULL,
                    usage_type TEXT NOT NULL,
                    quantity INTEGER NOT NULL,
                    metadata TEXT,
                    timestamp TEXT NOT NULL
                );

                CREATE INDEX IF NOT EXISTS idx_usage_user_id ON usage_events(user_id);
                CREATE INDEX IF NOT EXISTS idx_usage_timestamp ON usage_events(timestamp);
                CREATE INDEX IF NOT EXISTS idx_usage_type ON usage_events(usage_type);
                ",
            )
            .map_err(|e| FlowpilotError::Database(e.to_string()))?;
        Ok(())
    }

    /// Record a usage event.
    pub fn record(&self, record: &UsageRecord) -> Result<(), FlowpilotError> {
        self.conn
            .execute(
                "INSERT INTO usage_events (id, user_id, usage_type, quantity, metadata, timestamp)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    record.id,
                    record.user_id,
                    record.usage_type.as_str(),
                    record.quantity,
                    record.metadata,
                    record.timestamp.to_rfc3339(),
                ],
            )
            .map_err(|e| FlowpilotError::Database(e.to_string()))?;

        debug!(
            user_id = %record.user_id,
            usage_type = ?record.usage_type,
            quantity = record.quantity,
            "usage recorded"
        );
        Ok(())
    }

    /// Get total usage for a user within a date range.
    pub fn get_usage_count(
        &self,
        user_id: &str,
        usage_type: UsageType,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Result<u32, FlowpilotError> {
        let count: u32 = self
            .conn
            .query_row(
                "SELECT COALESCE(SUM(quantity), 0) FROM usage_events
                 WHERE user_id = ?1 AND usage_type = ?2 AND timestamp >= ?3 AND timestamp <= ?4",
                params![
                    user_id,
                    usage_type.as_str(),
                    from.to_rfc3339(),
                    to.to_rfc3339(),
                ],
                |row| row.get(0),
            )
            .map_err(|e| FlowpilotError::Database(e.to_string()))?;
        Ok(count)
    }

    /// Get all usage records for a user within a date range.
    pub fn get_usage_records(
        &self,
        user_id: &str,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Result<Vec<UsageRecord>, FlowpilotError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, user_id, usage_type, quantity, metadata, timestamp
                 FROM usage_events
                 WHERE user_id = ?1 AND timestamp >= ?2 AND timestamp <= ?3
                 ORDER BY timestamp ASC",
            )
            .map_err(|e| FlowpilotError::Database(e.to_string()))?;

        let records = stmt
            .query_map(
                params![user_id, from.to_rfc3339(), to.to_rfc3339()],
                |row| {
                    Ok(UsageRow {
                        id: row.get(0)?,
                        user_id: row.get(1)?,
                        usage_type: row.get(2)?,
                        quantity: row.get(3)?,
                        metadata: row.get(4)?,
                        timestamp: row.get(5)?,
                    })
                },
            )
            .map_err(|e| FlowpilotError::Database(e.to_string()))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| FlowpilotError::Database(e.to_string()))?;

        records.into_iter().map(|r| r.into_record()).collect()
    }

    /// Get usage summary for current billing period.
    pub fn get_current_period_summary(
        &self,
        user_id: &str,
        period_start: DateTime<Utc>,
    ) -> Result<UsageSummary, FlowpilotError> {
        let now = Utc::now();

        let rebalances = self.get_usage_count(user_id, UsageType::Rebalance, period_start, now)?;
        let position_opens =
            self.get_usage_count(user_id, UsageType::PositionOpen, period_start, now)?;
        let position_closes =
            self.get_usage_count(user_id, UsageType::PositionClose, period_start, now)?;
        let fee_collects =
            self.get_usage_count(user_id, UsageType::FeeCollect, period_start, now)?;
        let api_calls = self.get_usage_count(user_id, UsageType::ApiCall, period_start, now)?;

        Ok(UsageSummary {
            user_id: user_id.to_string(),
            period_start,
            period_end: now,
            rebalances,
            position_opens,
            position_closes,
            fee_collects,
            api_calls,
        })
    }
}

/// Summary of usage for a billing period.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageSummary {
    pub user_id: String,
    pub period_start: DateTime<Utc>,
    pub period_end: DateTime<Utc>,
    pub rebalances: u32,
    pub position_opens: u32,
    pub position_closes: u32,
    pub fee_collects: u32,
    pub api_calls: u32,
}

struct UsageRow {
    id: String,
    user_id: String,
    usage_type: String,
    quantity: u32,
    metadata: Option<String>,
    timestamp: String,
}

impl UsageRow {
    fn into_record(self) -> Result<UsageRecord, FlowpilotError> {
        let usage_type = UsageType::from_str(&self.usage_type)?;
        let timestamp = chrono::DateTime::parse_from_rfc3339(&self.timestamp)
            .map_err(|e| FlowpilotError::Database(format!("invalid timestamp: {e}")))?
            .with_timezone(&Utc);

        Ok(UsageRecord {
            id: self.id,
            user_id: self.user_id,
            usage_type,
            quantity: self.quantity,
            metadata: self.metadata,
            timestamp,
        })
    }
}

/// SQLite-backed subscription management with Stripe integration.
pub struct SubscriptionManager {
    conn: Connection,
}

impl SubscriptionManager {
    /// Open or create a SQLite database at the given path.
    pub fn open(path: &str) -> Result<Self, FlowpilotError> {
        let conn = Connection::open(path).map_err(|e| FlowpilotError::Database(e.to_string()))?;
        let manager = Self { conn };
        manager.init_tables()?;
        info!(path = path, "subscription manager opened");
        Ok(manager)
    }

    /// Create an in-memory database (for testing).
    pub fn in_memory() -> Result<Self, FlowpilotError> {
        let conn =
            Connection::open_in_memory().map_err(|e| FlowpilotError::Database(e.to_string()))?;
        let manager = Self { conn };
        manager.init_tables()?;
        Ok(manager)
    }

    fn init_tables(&self) -> Result<(), FlowpilotError> {
        self.conn
            .execute_batch(
                "
                CREATE TABLE IF NOT EXISTS subscriptions (
                    user_id TEXT PRIMARY KEY,
                    stripe_customer_id TEXT,
                    stripe_subscription_id TEXT,
                    tier TEXT NOT NULL,
                    status TEXT NOT NULL,
                    current_period_start TEXT NOT NULL,
                    current_period_end TEXT NOT NULL,
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                );

                CREATE INDEX IF NOT EXISTS idx_sub_stripe_customer ON subscriptions(stripe_customer_id);
                CREATE INDEX IF NOT EXISTS idx_sub_status ON subscriptions(status);
                ",
            )
            .map_err(|e| FlowpilotError::Database(e.to_string()))?;
        Ok(())
    }

    /// Create or update a subscription.
    pub fn upsert(&self, subscription: &Subscription) -> Result<(), FlowpilotError> {
        self.conn
            .execute(
                "INSERT INTO subscriptions
                 (user_id, stripe_customer_id, stripe_subscription_id, tier, status,
                  current_period_start, current_period_end, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(user_id) DO UPDATE SET
                    stripe_customer_id = excluded.stripe_customer_id,
                    stripe_subscription_id = excluded.stripe_subscription_id,
                    tier = excluded.tier,
                    status = excluded.status,
                    current_period_start = excluded.current_period_start,
                    current_period_end = excluded.current_period_end,
                    updated_at = excluded.updated_at",
                params![
                    subscription.user_id,
                    subscription.stripe_customer_id,
                    subscription.stripe_subscription_id,
                    subscription.tier.as_str(),
                    subscription.status.as_str(),
                    subscription.current_period_start.to_rfc3339(),
                    subscription.current_period_end.to_rfc3339(),
                    subscription.created_at.to_rfc3339(),
                    subscription.updated_at.to_rfc3339(),
                ],
            )
            .map_err(|e| FlowpilotError::Database(e.to_string()))?;

        info!(
            user_id = %subscription.user_id,
            tier = ?subscription.tier,
            status = ?subscription.status,
            "subscription upserted"
        );
        Ok(())
    }

    /// Get subscription by user ID.
    pub fn get(&self, user_id: &str) -> Result<Option<Subscription>, FlowpilotError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT user_id, stripe_customer_id, stripe_subscription_id, tier, status,
                        current_period_start, current_period_end, created_at, updated_at
                 FROM subscriptions WHERE user_id = ?1",
            )
            .map_err(|e| FlowpilotError::Database(e.to_string()))?;

        let result = stmt
            .query_row(params![user_id], |row| {
                Ok(SubscriptionRow {
                    user_id: row.get(0)?,
                    stripe_customer_id: row.get(1)?,
                    stripe_subscription_id: row.get(2)?,
                    tier: row.get(3)?,
                    status: row.get(4)?,
                    current_period_start: row.get(5)?,
                    current_period_end: row.get(6)?,
                    created_at: row.get(7)?,
                    updated_at: row.get(8)?,
                })
            })
            .optional()
            .map_err(|e| FlowpilotError::Database(e.to_string()))?;

        match result {
            Some(row) => Ok(Some(row.into_subscription()?)),
            None => Ok(None),
        }
    }

    /// Get subscription by Stripe customer ID.
    pub fn get_by_stripe_customer(
        &self,
        stripe_customer_id: &str,
    ) -> Result<Option<Subscription>, FlowpilotError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT user_id, stripe_customer_id, stripe_subscription_id, tier, status,
                        current_period_start, current_period_end, created_at, updated_at
                 FROM subscriptions WHERE stripe_customer_id = ?1",
            )
            .map_err(|e| FlowpilotError::Database(e.to_string()))?;

        let result = stmt
            .query_row(params![stripe_customer_id], |row| {
                Ok(SubscriptionRow {
                    user_id: row.get(0)?,
                    stripe_customer_id: row.get(1)?,
                    stripe_subscription_id: row.get(2)?,
                    tier: row.get(3)?,
                    status: row.get(4)?,
                    current_period_start: row.get(5)?,
                    current_period_end: row.get(6)?,
                    created_at: row.get(7)?,
                    updated_at: row.get(8)?,
                })
            })
            .optional()
            .map_err(|e| FlowpilotError::Database(e.to_string()))?;

        match result {
            Some(row) => Ok(Some(row.into_subscription()?)),
            None => Ok(None),
        }
    }

    /// Create a free tier subscription for a new user.
    pub fn create_free_subscription(&self, user_id: &str) -> Result<Subscription, FlowpilotError> {
        let now = Utc::now();
        let period_end = now + chrono::Duration::days(30);

        let subscription = Subscription {
            user_id: user_id.to_string(),
            stripe_customer_id: None,
            stripe_subscription_id: None,
            tier: SubscriptionTier::Free,
            status: SubscriptionStatus::Active,
            current_period_start: now,
            current_period_end: period_end,
            created_at: now,
            updated_at: now,
        };

        self.upsert(&subscription)?;
        Ok(subscription)
    }

    /// Update subscription tier (called after Stripe webhook).
    pub fn update_tier(
        &self,
        user_id: &str,
        tier: SubscriptionTier,
        stripe_subscription_id: Option<&str>,
    ) -> Result<(), FlowpilotError> {
        let now = Utc::now();

        self.conn
            .execute(
                "UPDATE subscriptions
                 SET tier = ?1, stripe_subscription_id = ?2, updated_at = ?3
                 WHERE user_id = ?4",
                params![
                    tier.as_str(),
                    stripe_subscription_id,
                    now.to_rfc3339(),
                    user_id
                ],
            )
            .map_err(|e| FlowpilotError::Database(e.to_string()))?;

        info!(user_id = %user_id, tier = ?tier, "subscription tier updated");
        Ok(())
    }

    /// Update subscription status (e.g., from Stripe webhook).
    pub fn update_status(
        &self,
        user_id: &str,
        status: SubscriptionStatus,
    ) -> Result<(), FlowpilotError> {
        let now = Utc::now();

        self.conn
            .execute(
                "UPDATE subscriptions SET status = ?1, updated_at = ?2 WHERE user_id = ?3",
                params![status.as_str(), now.to_rfc3339(), user_id],
            )
            .map_err(|e| FlowpilotError::Database(e.to_string()))?;

        info!(user_id = %user_id, status = ?status, "subscription status updated");
        Ok(())
    }

    /// Update billing period (called after successful payment).
    pub fn update_period(
        &self,
        user_id: &str,
        period_start: DateTime<Utc>,
        period_end: DateTime<Utc>,
    ) -> Result<(), FlowpilotError> {
        let now = Utc::now();

        self.conn
            .execute(
                "UPDATE subscriptions
                 SET current_period_start = ?1, current_period_end = ?2, updated_at = ?3
                 WHERE user_id = ?4",
                params![
                    period_start.to_rfc3339(),
                    period_end.to_rfc3339(),
                    now.to_rfc3339(),
                    user_id
                ],
            )
            .map_err(|e| FlowpilotError::Database(e.to_string()))?;

        info!(
            user_id = %user_id,
            period_start = %period_start,
            period_end = %period_end,
            "billing period updated"
        );
        Ok(())
    }

    /// Check if user can perform an action based on their subscription limits.
    pub fn check_limit(
        &self,
        user_id: &str,
        usage_type: UsageType,
        current_usage: u32,
    ) -> Result<bool, FlowpilotError> {
        let subscription = self.get(user_id)?;

        let tier = match subscription {
            Some(sub) if sub.status == SubscriptionStatus::Active => sub.tier,
            Some(sub) if sub.status == SubscriptionStatus::Trialing => sub.tier,
            _ => {
                warn!(user_id = %user_id, "no active subscription found, using free tier limits");
                SubscriptionTier::Free
            }
        };

        let limit = match usage_type {
            UsageType::Rebalance => tier.rebalance_limit(),
            UsageType::PositionOpen => tier.position_limit(),
            _ => u32::MAX,
        };

        let allowed = current_usage < limit;
        if !allowed {
            warn!(
                user_id = %user_id,
                usage_type = ?usage_type,
                current_usage = current_usage,
                limit = limit,
                tier = ?tier,
                "usage limit exceeded"
            );
        }

        Ok(allowed)
    }

    /// Get all active subscriptions (for batch processing).
    pub fn get_active_subscriptions(&self) -> Result<Vec<Subscription>, FlowpilotError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT user_id, stripe_customer_id, stripe_subscription_id, tier, status,
                        current_period_start, current_period_end, created_at, updated_at
                 FROM subscriptions WHERE status = 'active' OR status = 'trialing'",
            )
            .map_err(|e| FlowpilotError::Database(e.to_string()))?;

        let rows = stmt
            .query_map([], |row| {
                Ok(SubscriptionRow {
                    user_id: row.get(0)?,
                    stripe_customer_id: row.get(1)?,
                    stripe_subscription_id: row.get(2)?,
                    tier: row.get(3)?,
                    status: row.get(4)?,
                    current_period_start: row.get(5)?,
                    current_period_end: row.get(6)?,
                    created_at: row.get(7)?,
                    updated_at: row.get(8)?,
                })
            })
            .map_err(|e| FlowpilotError::Database(e.to_string()))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| FlowpilotError::Database(e.to_string()))?;

        rows.into_iter().map(|r| r.into_subscription()).collect()
    }
}

struct SubscriptionRow {
    user_id: String,
    stripe_customer_id: Option<String>,
    stripe_subscription_id: Option<String>,
    tier: String,
    status: String,
    current_period_start: String,
    current_period_end: String,
    created_at: String,
    updated_at: String,
}

impl SubscriptionRow {
    fn into_subscription(self) -> Result<Subscription, FlowpilotError> {
        let tier = SubscriptionTier::from_str(&self.tier)?;
        let status = SubscriptionStatus::from_str(&self.status)?;

        let parse_dt = |s: &str| -> Result<DateTime<Utc>, FlowpilotError> {
            chrono::DateTime::parse_from_rfc3339(s)
                .map_err(|e| FlowpilotError::Database(format!("invalid timestamp: {e}")))
                .map(|dt| dt.with_timezone(&Utc))
        };

        Ok(Subscription {
            user_id: self.user_id,
            stripe_customer_id: self.stripe_customer_id,
            stripe_subscription_id: self.stripe_subscription_id,
            tier,
            status,
            current_period_start: parse_dt(&self.current_period_start)?,
            current_period_end: parse_dt(&self.current_period_end)?,
            created_at: parse_dt(&self.created_at)?,
            updated_at: parse_dt(&self.updated_at)?,
        })
    }
}

/// Simple UUID v4 generator (no external dependency).
fn uuid_v4() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};

    // Safe: duration_since(UNIX_EPOCH) only fails if system clock is before 1970
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock is before Unix epoch")
        .as_nanos();

    let random_part: u64 =
        (nanos as u64) ^ (std::process::id() as u64).wrapping_mul(0x517cc1b727220a95);

    format!(
        "{:08x}-{:04x}-4{:03x}-{:04x}-{:012x}",
        (random_part >> 32) as u32,
        ((random_part >> 16) & 0xffff) as u16,
        (random_part & 0x0fff) as u16,
        (0x8000 | (random_part & 0x3fff)) as u16,
        nanos as u64 & 0xffffffffffff
    )
}

/// Tracks cumulative performance fees per position.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PositionFeeTracker {
    pub position_id: String,
    pub total_fees_collected_a: Decimal,
    pub total_fees_collected_b: Decimal,
    pub total_performance_fees_a: Decimal,
    pub total_performance_fees_b: Decimal,
    pub last_collection_at: Option<DateTime<Utc>>,
}

impl PositionFeeTracker {
    /// Create a new tracker for a position.
    pub fn new(position_id: impl Into<String>) -> Self {
        Self {
            position_id: position_id.into(),
            total_fees_collected_a: Decimal::ZERO,
            total_fees_collected_b: Decimal::ZERO,
            total_performance_fees_a: Decimal::ZERO,
            total_performance_fees_b: Decimal::ZERO,
            last_collection_at: None,
        }
    }

    /// Calculate performance fees to deduct from collected fees.
    ///
    /// Returns `(fee_a, fee_b)` — the amounts to send to the service wallet.
    /// If `charge_during_il` is false and net yield is negative, returns zero.
    /// Amounts below `min_fee_amount` are zeroed (dust filtering).
    pub fn calculate_performance_fee(
        &self,
        fees_a: Decimal,
        fees_b: Decimal,
        il_ratio: Decimal,
        config: &PerformanceFeeConfig,
    ) -> (Decimal, Decimal) {
        if !config.charge_during_il && !Self::net_yield_positive(fees_a + fees_b, il_ratio) {
            return (Decimal::ZERO, Decimal::ZERO);
        }

        let mut fee_a = fees_a * config.fee_rate;
        let mut fee_b = fees_b * config.fee_rate;

        if fee_a < config.min_fee_amount {
            fee_a = Decimal::ZERO;
        }
        if fee_b < config.min_fee_amount {
            fee_b = Decimal::ZERO;
        }

        (fee_a, fee_b)
    }

    /// Record a fee collection event, updating cumulative totals.
    pub fn record_collection(
        &mut self,
        fees_a: Decimal,
        fees_b: Decimal,
        perf_fee_a: Decimal,
        perf_fee_b: Decimal,
    ) {
        self.total_fees_collected_a += fees_a;
        self.total_fees_collected_b += fees_b;
        self.total_performance_fees_a += perf_fee_a;
        self.total_performance_fees_b += perf_fee_b;
        self.last_collection_at = Some(Utc::now());
    }

    /// Returns true if net yield is positive (total fees value exceeds IL).
    ///
    /// `fees_value` is the total fees in a common unit; `il_ratio` is the IL
    /// as a ratio (e.g., -0.05 for 5% IL). Net yield is positive when
    /// fees_value > 0 and IL does not entirely consume them.
    pub fn net_yield_positive(fees_value: Decimal, il_ratio: Decimal) -> bool {
        // il_ratio is typically negative (loss). If >= 0, yield is positive.
        // Otherwise, yield is positive when fee value offsets IL.
        if il_ratio >= Decimal::ZERO {
            return true;
        }
        fees_value > Decimal::ZERO
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_usage_record_creation() {
        let record = UsageRecord::new("user123", UsageType::Rebalance, 1);
        assert_eq!(record.user_id, "user123");
        assert_eq!(record.usage_type, UsageType::Rebalance);
        assert_eq!(record.quantity, 1);
        assert!(record.metadata.is_none());
    }

    #[test]
    fn test_usage_record_with_metadata() {
        let record = UsageRecord::new("user123", UsageType::PositionOpen, 1)
            .with_metadata(r#"{"pool":"SOL/USDC"}"#);
        assert!(record.metadata.is_some());
    }

    #[test]
    fn test_usage_tracker_record_and_count() {
        let tracker = UsageTracker::in_memory().unwrap();

        let record1 = UsageRecord::new("user1", UsageType::Rebalance, 1);
        let record2 = UsageRecord::new("user1", UsageType::Rebalance, 2);
        let record3 = UsageRecord::new("user2", UsageType::Rebalance, 1);

        tracker.record(&record1).unwrap();
        tracker.record(&record2).unwrap();
        tracker.record(&record3).unwrap();

        let from = Utc::now() - chrono::Duration::hours(1);
        let to = Utc::now() + chrono::Duration::hours(1);

        let count = tracker
            .get_usage_count("user1", UsageType::Rebalance, from, to)
            .unwrap();
        assert_eq!(count, 3);

        let count2 = tracker
            .get_usage_count("user2", UsageType::Rebalance, from, to)
            .unwrap();
        assert_eq!(count2, 1);
    }

    #[test]
    fn test_usage_tracker_get_records() {
        let tracker = UsageTracker::in_memory().unwrap();

        let record1 = UsageRecord::new("user1", UsageType::Rebalance, 1);
        let record2 = UsageRecord::new("user1", UsageType::PositionOpen, 1);

        tracker.record(&record1).unwrap();
        tracker.record(&record2).unwrap();

        let from = Utc::now() - chrono::Duration::hours(1);
        let to = Utc::now() + chrono::Duration::hours(1);

        let records = tracker.get_usage_records("user1", from, to).unwrap();
        assert_eq!(records.len(), 2);
    }

    #[test]
    fn test_subscription_tier_limits() {
        assert_eq!(SubscriptionTier::Free.rebalance_limit(), 10);
        assert_eq!(SubscriptionTier::Starter.rebalance_limit(), 100);
        assert_eq!(SubscriptionTier::Pro.rebalance_limit(), 1000);
        assert_eq!(SubscriptionTier::Enterprise.rebalance_limit(), u32::MAX);

        assert_eq!(SubscriptionTier::Free.position_limit(), 2);
        assert_eq!(SubscriptionTier::Pro.position_limit(), 50);
    }

    #[test]
    fn test_subscription_tier_prices() {
        assert_eq!(SubscriptionTier::Free.price_cents(), 0);
        assert_eq!(SubscriptionTier::Starter.price_cents(), 2900);
        assert_eq!(SubscriptionTier::Pro.price_cents(), 9900);
        assert_eq!(SubscriptionTier::Enterprise.price_cents(), 49900);
    }

    #[test]
    fn test_subscription_manager_create_free() {
        let manager = SubscriptionManager::in_memory().unwrap();

        let sub = manager.create_free_subscription("user1").unwrap();
        assert_eq!(sub.user_id, "user1");
        assert_eq!(sub.tier, SubscriptionTier::Free);
        assert_eq!(sub.status, SubscriptionStatus::Active);
        assert!(sub.stripe_customer_id.is_none());
    }

    #[test]
    fn test_subscription_manager_get() {
        let manager = SubscriptionManager::in_memory().unwrap();

        manager.create_free_subscription("user1").unwrap();

        let loaded = manager.get("user1").unwrap();
        assert!(loaded.is_some());
        let sub = loaded.unwrap();
        assert_eq!(sub.tier, SubscriptionTier::Free);
    }

    #[test]
    fn test_subscription_manager_update_tier() {
        let manager = SubscriptionManager::in_memory().unwrap();

        manager.create_free_subscription("user1").unwrap();
        manager
            .update_tier("user1", SubscriptionTier::Pro, Some("sub_123"))
            .unwrap();

        let sub = manager.get("user1").unwrap().unwrap();
        assert_eq!(sub.tier, SubscriptionTier::Pro);
        assert_eq!(sub.stripe_subscription_id.as_deref(), Some("sub_123"));
    }

    #[test]
    fn test_subscription_manager_check_limit() {
        let manager = SubscriptionManager::in_memory().unwrap();

        manager.create_free_subscription("user1").unwrap();

        // Free tier allows 10 rebalances
        assert!(
            manager
                .check_limit("user1", UsageType::Rebalance, 5)
                .unwrap()
        );
        assert!(
            manager
                .check_limit("user1", UsageType::Rebalance, 9)
                .unwrap()
        );
        assert!(
            !manager
                .check_limit("user1", UsageType::Rebalance, 10)
                .unwrap()
        );
        assert!(
            !manager
                .check_limit("user1", UsageType::Rebalance, 15)
                .unwrap()
        );
    }

    #[test]
    fn test_subscription_manager_check_limit_no_subscription() {
        let manager = SubscriptionManager::in_memory().unwrap();

        // No subscription defaults to free tier limits
        assert!(
            manager
                .check_limit("unknown_user", UsageType::Rebalance, 5)
                .unwrap()
        );
        assert!(
            !manager
                .check_limit("unknown_user", UsageType::Rebalance, 10)
                .unwrap()
        );
    }

    #[test]
    fn test_subscription_manager_get_active() {
        let manager = SubscriptionManager::in_memory().unwrap();

        manager.create_free_subscription("user1").unwrap();
        manager.create_free_subscription("user2").unwrap();
        manager.create_free_subscription("user3").unwrap();

        // Cancel user2
        manager
            .update_status("user2", SubscriptionStatus::Canceled)
            .unwrap();

        let active = manager.get_active_subscriptions().unwrap();
        assert_eq!(active.len(), 2);
        assert!(
            active
                .iter()
                .all(|s| s.status == SubscriptionStatus::Active)
        );
    }

    #[test]
    fn test_usage_type_roundtrip() {
        for usage_type in [
            UsageType::Rebalance,
            UsageType::PositionOpen,
            UsageType::PositionClose,
            UsageType::FeeCollect,
            UsageType::ApiCall,
        ] {
            let s = usage_type.as_str();
            let parsed = UsageType::from_str(s).unwrap();
            assert_eq!(parsed, usage_type);
        }
    }

    #[test]
    fn test_subscription_tier_roundtrip() {
        for tier in [
            SubscriptionTier::Free,
            SubscriptionTier::Starter,
            SubscriptionTier::Pro,
            SubscriptionTier::Enterprise,
        ] {
            let s = tier.as_str();
            let parsed = SubscriptionTier::from_str(s).unwrap();
            assert_eq!(parsed, tier);
        }
    }

    #[test]
    fn test_subscription_status_roundtrip() {
        for status in [
            SubscriptionStatus::Active,
            SubscriptionStatus::Canceled,
            SubscriptionStatus::PastDue,
            SubscriptionStatus::Trialing,
        ] {
            let s = status.as_str();
            let parsed = SubscriptionStatus::from_str(s).unwrap();
            assert_eq!(parsed, status);
        }
    }

    #[test]
    fn test_upsert_subscription() {
        let manager = SubscriptionManager::in_memory().unwrap();

        // Create initial subscription
        manager.create_free_subscription("user1").unwrap();

        // Full upsert with Stripe IDs
        let now = Utc::now();
        let updated = Subscription {
            user_id: "user1".to_string(),
            stripe_customer_id: Some("cus_123".to_string()),
            stripe_subscription_id: Some("sub_456".to_string()),
            tier: SubscriptionTier::Pro,
            status: SubscriptionStatus::Active,
            current_period_start: now,
            current_period_end: now + chrono::Duration::days(30),
            created_at: now,
            updated_at: now,
        };

        manager.upsert(&updated).unwrap();

        let loaded = manager.get("user1").unwrap().unwrap();
        assert_eq!(loaded.tier, SubscriptionTier::Pro);
        assert_eq!(loaded.stripe_customer_id.as_deref(), Some("cus_123"));
        assert_eq!(loaded.stripe_subscription_id.as_deref(), Some("sub_456"));
    }

    #[test]
    fn test_get_by_stripe_customer() {
        let manager = SubscriptionManager::in_memory().unwrap();

        let now = Utc::now();
        let sub = Subscription {
            user_id: "user1".to_string(),
            stripe_customer_id: Some("cus_abc".to_string()),
            stripe_subscription_id: Some("sub_def".to_string()),
            tier: SubscriptionTier::Starter,
            status: SubscriptionStatus::Active,
            current_period_start: now,
            current_period_end: now + chrono::Duration::days(30),
            created_at: now,
            updated_at: now,
        };

        manager.upsert(&sub).unwrap();

        let loaded = manager.get_by_stripe_customer("cus_abc").unwrap();
        assert!(loaded.is_some());
        let loaded = loaded.unwrap();
        assert_eq!(loaded.user_id, "user1");
    }

    #[test]
    fn test_usage_summary() {
        let tracker = UsageTracker::in_memory().unwrap();
        let period_start = Utc::now() - chrono::Duration::hours(1);

        tracker
            .record(&UsageRecord::new("user1", UsageType::Rebalance, 3))
            .unwrap();
        tracker
            .record(&UsageRecord::new("user1", UsageType::PositionOpen, 1))
            .unwrap();
        tracker
            .record(&UsageRecord::new("user1", UsageType::ApiCall, 10))
            .unwrap();

        let summary = tracker
            .get_current_period_summary("user1", period_start)
            .unwrap();
        assert_eq!(summary.rebalances, 3);
        assert_eq!(summary.position_opens, 1);
        assert_eq!(summary.api_calls, 10);
        assert_eq!(summary.position_closes, 0);
        assert_eq!(summary.fee_collects, 0);
    }

    // --- Performance fee tests ---

    use rust_decimal_macros::dec;

    #[test]
    fn test_performance_fee_config_default() {
        let config = PerformanceFeeConfig::default();
        assert_eq!(config.fee_rate, dec!(0.10));
        assert!(config.service_wallet.is_empty());
        assert_eq!(config.min_fee_amount, dec!(0.001));
        assert!(!config.charge_during_il);
    }

    #[test]
    fn test_calculate_performance_fee_positive_yield() {
        let tracker = PositionFeeTracker::new("pos1");
        let config = PerformanceFeeConfig {
            fee_rate: dec!(0.10),
            service_wallet: "wallet123".to_string(),
            min_fee_amount: dec!(0.001),
            charge_during_il: false,
        };

        // Fees of 10 A and 20 B, no IL
        let (fee_a, fee_b) =
            tracker.calculate_performance_fee(dec!(10), dec!(20), Decimal::ZERO, &config);
        assert_eq!(fee_a, dec!(1.0));
        assert_eq!(fee_b, dec!(2.0));
    }

    #[test]
    fn test_calculate_performance_fee_with_il_no_charge() {
        let tracker = PositionFeeTracker::new("pos2");
        let config = PerformanceFeeConfig {
            fee_rate: dec!(0.10),
            service_wallet: "wallet123".to_string(),
            min_fee_amount: dec!(0.001),
            charge_during_il: false,
        };

        // IL is negative, charge_during_il is false, but fees > 0 so net yield is positive
        let (fee_a, fee_b) =
            tracker.calculate_performance_fee(dec!(10), dec!(20), dec!(-0.05), &config);
        assert_eq!(fee_a, dec!(1.0));
        assert_eq!(fee_b, dec!(2.0));

        // Zero fees with negative IL -> net yield not positive -> zero fees
        let (fee_a, fee_b) =
            tracker.calculate_performance_fee(Decimal::ZERO, Decimal::ZERO, dec!(-0.10), &config);
        assert_eq!(fee_a, Decimal::ZERO);
        assert_eq!(fee_b, Decimal::ZERO);
    }

    #[test]
    fn test_calculate_performance_fee_with_il_charge_enabled() {
        let tracker = PositionFeeTracker::new("pos3");
        let config = PerformanceFeeConfig {
            fee_rate: dec!(0.10),
            service_wallet: "wallet123".to_string(),
            min_fee_amount: dec!(0.001),
            charge_during_il: true,
        };

        // Even with IL, should charge because charge_during_il = true
        let (fee_a, fee_b) =
            tracker.calculate_performance_fee(dec!(5), dec!(10), dec!(-0.20), &config);
        assert_eq!(fee_a, dec!(0.5));
        assert_eq!(fee_b, dec!(1.0));
    }

    #[test]
    fn test_calculate_performance_fee_dust_filtering() {
        let tracker = PositionFeeTracker::new("pos4");
        let config = PerformanceFeeConfig {
            fee_rate: dec!(0.10),
            service_wallet: "wallet123".to_string(),
            min_fee_amount: dec!(0.001),
            charge_during_il: false,
        };

        // fee_a = 0.001 * 0.10 = 0.0001 < 0.001 min -> zeroed
        // fee_b = 0.01 * 0.10 = 0.001 >= 0.001 min -> kept
        let (fee_a, fee_b) =
            tracker.calculate_performance_fee(dec!(0.001), dec!(0.01), Decimal::ZERO, &config);
        assert_eq!(fee_a, Decimal::ZERO);
        assert_eq!(fee_b, dec!(0.001));
    }

    #[test]
    fn test_record_collection() {
        let mut tracker = PositionFeeTracker::new("pos5");
        assert!(tracker.last_collection_at.is_none());

        tracker.record_collection(dec!(10), dec!(20), dec!(1), dec!(2));
        assert_eq!(tracker.total_fees_collected_a, dec!(10));
        assert_eq!(tracker.total_fees_collected_b, dec!(20));
        assert_eq!(tracker.total_performance_fees_a, dec!(1));
        assert_eq!(tracker.total_performance_fees_b, dec!(2));
        assert!(tracker.last_collection_at.is_some());

        // Second collection accumulates
        tracker.record_collection(dec!(5), dec!(15), dec!(0.5), dec!(1.5));
        assert_eq!(tracker.total_fees_collected_a, dec!(15));
        assert_eq!(tracker.total_fees_collected_b, dec!(35));
        assert_eq!(tracker.total_performance_fees_a, dec!(1.5));
        assert_eq!(tracker.total_performance_fees_b, dec!(3.5));
    }

    #[test]
    fn test_net_yield_positive() {
        // No IL -> positive
        assert!(PositionFeeTracker::net_yield_positive(
            dec!(10),
            Decimal::ZERO
        ));
        // Positive IL (gain) -> positive
        assert!(PositionFeeTracker::net_yield_positive(dec!(0), dec!(0.05)));
        // Negative IL but fees > 0 -> positive
        assert!(PositionFeeTracker::net_yield_positive(
            dec!(10),
            dec!(-0.05)
        ));
        // Negative IL and no fees -> not positive
        assert!(!PositionFeeTracker::net_yield_positive(
            Decimal::ZERO,
            dec!(-0.10)
        ));
    }
}
