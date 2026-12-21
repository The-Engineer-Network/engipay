//! Database router that can route read/write operations to primary or replica pools.
//!
//! Rules:
//! - Write operations (transfers, deposits, holds, etc.) always go to the primary database.
//! - Read operations (balances, feeds, statements) go to the replica if available and
//!   the endpoint tolerates potential lag. Otherwise fall back to primary.
//! - If the replica is unavailable, always fall back to primary.
//! - Track replica lag to make routing decisions.

use std::future::Future;
use std::time::{Duration, Instant};

use sqlx::PgPool;
use tracing::{info, instrument, warn};

/// Represents the health and lag status of a replica database.
#[derive(Debug, Clone)]
pub struct ReplicaStatus {
    /// Whether the replica pool is available and connected.
    pub available: bool,
    /// How far behind the replica is compared to the primary (in seconds).
    /// None means we cannot determine the lag.
    pub lag_seconds: Option<f64>,
    /// When the replica status was last checked.
    pub last_checked: Instant,
}

/// A database router that can route to primary or replica pools.
///
/// Rules:
/// - Write operations always go to the primary database.
/// - Read operations go to the replica if available and the endpoint tolerates
///   potential lag. Otherwise fall back to primary.
/// - If the replica is unavailable, always fall back to primary.
pub struct DatabaseRouter {
    /// Primary database pool (always available for writes).
    primary_pool: Option<PgPool>,
    /// Replica database pool (may be None for read-only setups).
    replica_pool: Option<PgPool>,
    /// Current replica status (availability and lag).
    replica_status: ReplicaStatus,
    /// How long to wait before checking replica status again.
    #[allow(dead_code)]
    status_check_interval: Duration,
}

impl DatabaseRouter {
    /// Create a new DatabaseRouter with optional primary and replica pools.
    pub fn new(primary_pool: Option<PgPool>, replica_pool: Option<PgPool>) -> Self {
        let now = Instant::now();
        let replica_available = replica_pool.is_some();
        Self {
            primary_pool,
            replica_pool,
            replica_status: ReplicaStatus {
                available: replica_available,
                lag_seconds: None,
                last_checked: now,
            },
            status_check_interval: Duration::from_secs(30),
        }
    }

    /// Check the replica status and update internal state.
    #[instrument(skip(self))]
    pub async fn check_replica_status(&mut self) -> &ReplicaStatus {
        let start = Instant::now();

        if let Some(pool) = &self.replica_pool {
            // Try a simple query to check if the replica is available
            // and measure lag if possible
            match self.check_replica_availability(pool).await {
                Ok(status) => {
                    self.replica_status = status;
                    info!(
                        "Replica status checked in {:?}. Available: {}, Lag: {:?}s",
                        start.elapsed(),
                        self.replica_status.available,
                        self.replica_status.lag_seconds
                    );
                }
                Err(e) => {
                    warn!("Failed to check replica status: {}", e);
                    self.replica_status.available = false;
                    self.replica_status.lag_seconds = None;
                }
            }
        } else {
            self.replica_status.available = false;
        }

        &self.replica_status
    }

    /// Check if we should use the replica for a read operation.
    ///
    /// @param tolerance_seconds Maximum acceptable replica lag in seconds.
    /// @param is_money_operation true if this is a balance check or money-moving path
    ///   that must always read from the primary to prevent stale data.
    /// @return true if replica should be used, false if primary should be used.
    pub fn should_use_replica(&self, tolerance_seconds: f64, is_money_operation: bool) -> bool {
        Self::should_use_replica_for_status(
            &self.replica_status,
            tolerance_seconds,
            is_money_operation,
        )
    }

    fn should_use_replica_for_status(
        status: &ReplicaStatus,
        tolerance_seconds: f64,
        is_money_operation: bool,
    ) -> bool {
        // Money-moving paths must always read from the primary to prevent stale data
        // that could lead to double-spending or incorrect balances.
        if is_money_operation {
            return false;
        }

        if !status.available {
            return false;
        }

        match status.lag_seconds {
            Some(lag) if lag <= tolerance_seconds => true,
            Some(_) => {
                // Replica is too far behind, fall back to primary
                false
            }
            None => {
                // Cannot determine lag, be conservative and use primary
                false
            }
        }
    }

    /// Get a reference to the appropriate pool for the operation type.
    pub fn get_pool_for_write(&self) -> Option<&PgPool> {
        self.primary_pool.as_ref()
    }

    pub fn get_pool_for_read(&self, use_replica: bool) -> Option<&PgPool> {
        if use_replica {
            self.replica_pool.as_ref()
        } else {
            self.primary_pool.as_ref()
        }
    }

    /// Execute a read query with automatic fallback to primary if replica is unavailable.
    #[instrument(skip(self, query_fn))]
    pub async fn read_with_fallback<F, Fut, T>(
        &self,
        query_fn: F,
        is_money_operation: bool,
    ) -> Result<T, sqlx::Error>
    where
        F: FnOnce(PgPool) -> Fut,
        Fut: Future<Output = Result<T, sqlx::Error>> + Send,
    {
        let use_replica = if is_money_operation {
            false
        } else if let Some(replica) = &self.replica_pool {
            match self.check_replica_availability(replica).await {
                Ok(status) => Self::should_use_replica_for_status(
                    &status,
                    5.0, // 5 second tolerance
                    is_money_operation,
                ),
                Err(e) => {
                    warn!("Failed to check replica status: {}", e);
                    false
                }
            }
        } else {
            false
        };

        let pool = self.get_pool_for_read(use_replica);

        if let Some(pool) = pool {
            info!(
                "Executing read query on {}",
                if use_replica { "replica" } else { "primary" }
            );
            query_fn(pool.clone()).await
        } else if let Some(primary) = &self.primary_pool {
            // Fallback to primary
            info!("Replica unavailable, falling back to primary");
            query_fn(primary.clone()).await
        } else {
            Err(sqlx::Error::Configuration(
                "primary database pool is not initialized".into(),
            ))
        }
    }

    /// Execute a write query always on the primary pool.
    #[instrument(skip(self, write_fn))]
    pub async fn write_with_primary<F, Fut, T>(&self, write_fn: F) -> Result<T, sqlx::Error>
    where
        F: FnOnce(PgPool) -> Fut,
        Fut: Future<Output = Result<T, sqlx::Error>> + Send,
    {
        let primary = self.primary_pool.as_ref().ok_or_else(|| {
            sqlx::Error::Configuration("primary database pool is not initialized".into())
        })?;

        info!("Executing write query on primary");
        write_fn(primary.clone()).await
    }

    async fn check_replica_availability(
        &self,
        pool: &PgPool,
    ) -> Result<ReplicaStatus, sqlx::Error> {
        // Try a simple query to verify the replica is accessible
        sqlx::query("SELECT 1 AS healthy").fetch_one(pool).await?;

        // Check replication lag if possible (PostgreSQL specific)
        // We try to get the difference between primary and replica commit timestamps
        let lag_seconds: Option<f64> = self.try_measure_lag(pool).await;

        Ok(ReplicaStatus {
            available: true,
            lag_seconds,
            last_checked: Instant::now(),
        })
    }

    async fn try_measure_lag(&self, _pool: &PgPool) -> Option<f64> {
        // Try to get replication slot info or commit timestamps
        // This is PostgreSQL-specific and may not be available in all setups
        // For now, we'll try to get the latest transaction timestamp

        // Method 1: Try to get the latest transaction timestamp from the primary
        // and compare with replica (if we had separate pools we could compare)
        // Since we share the same instance for now, return None

        // For future: could check pg_replication_slots, pg_stat_replication, etc.
        // But those require access to the primary's system views

        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::PgPool;

    #[tokio::test]
    async fn test_replica_status_check() {
        // Test with no replica pool
        let mut router = DatabaseRouter::new(Some(create_test_pool()), None);
        let status = router.check_replica_status().await;
        assert!(!status.available);
    }

    #[test]
    fn test_routing_when_replica_missing() {
        let router = DatabaseRouter::new(Some(create_test_pool()), None);
        assert!(!router.should_use_replica(5.0, false));
        assert!(!router.should_use_replica(5.0, true));
        assert!(router.get_pool_for_read(false).is_some());
        assert!(router.get_pool_for_read(true).is_none());
        assert!(router.get_pool_for_write().is_some());
    }

    #[test]
    fn test_routing_when_replica_lagging() {
        let mut router = DatabaseRouter::new(Some(create_test_pool()), Some(create_test_pool()));
        router.replica_status = ReplicaStatus {
            available: true,
            lag_seconds: Some(10.0),
            last_checked: Instant::now(),
        };
        assert!(!router.should_use_replica(5.0, false));
        assert!(!router.should_use_replica(5.0, true));

        // Unknown lag conservatively falls back to primary.
        router.replica_status.lag_seconds = None;
        assert!(!router.should_use_replica(5.0, false));
    }

    #[test]
    fn test_routing_when_replica_healthy() {
        let mut router = DatabaseRouter::new(Some(create_test_pool()), Some(create_test_pool()));
        router.replica_status = ReplicaStatus {
            available: true,
            lag_seconds: Some(2.0),
            last_checked: Instant::now(),
        };
        assert!(router.should_use_replica(5.0, false));
        assert!(!router.should_use_replica(5.0, true));
        assert!(router.get_pool_for_read(true).is_some());

        // Lag equal to tolerance is still accepted.
        router.replica_status.lag_seconds = Some(5.0);
        assert!(router.should_use_replica(5.0, false));
    }

    #[tokio::test]
    async fn test_helpers_without_primary_return_error() {
        let router = DatabaseRouter::new(None, None);

        let read_res = router
            .read_with_fallback(
                |pool| async move {
                    let _ = pool.clone();
                    Ok::<_, sqlx::Error>(42)
                },
                true,
            )
            .await;
        assert!(read_res.is_err());

        let write_res = router
            .write_with_primary(|pool| async move {
                let _ = pool.clone();
                Ok::<_, sqlx::Error>(7)
            })
            .await;
        assert!(write_res.is_err());
    }

    fn create_test_pool() -> PgPool {
        PgPool::connect_lazy("postgres://localhost/engipay_test")
            .expect("valid lazy postgres pool url")
    }
}
