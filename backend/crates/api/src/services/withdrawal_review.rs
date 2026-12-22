//! Manual review gate for high-value withdrawals.
//!
//! Withdrawals above the configured threshold must not proceed directly to
//! signing.  Instead they are flagged as `pending_manual_review`, an alert is
//! dispatched to the operations team, and the signing keys are never invoked
//! until a dual-operator approval has been recorded.
//!
//! # Threshold
//!
//! The threshold is configurable at construction time via
//! [`ReviewConfig::new`].  The default (`$10,000 USDC`) is set as
//! [`DEFAULT_REVIEW_THRESHOLD_MINOR`] and reflects the security requirement
//! in issue #187.  Production deployments can override this through the
//! `WITHDRAWAL_REVIEW_THRESHOLD_USDC` environment variable (integer USDC,
//! no decimals required).
//!
//! # Alerting
//!
//! There is no persistent notification bus yet (it is planned but not yet
//! wired).  Following the pattern established in the chain DLQ module, alerts
//! are emitted as structured [`tracing::warn!`] events at the `warn` level
//! with a dedicated `alert` field.  Log aggregation infrastructure (Datadog,
//! Loki, etc.) can route on this field.
//!
//! # Exact arithmetic
//!
//! All comparisons use integer minor units (`i128`).  Floating point is never
//! used to represent money — a project-wide invariant enforced by the
//! workspace lints.

use engipay_core::{Asset, Money};

// ── Threshold ─────────────────────────────────────────────────────────────────

/// The default high-value threshold: $10,000 USDC.
///
/// USDC has 7 decimal places in EngiPay's internal ledger, so:
///   `10_000 USD × 10_000_000 minor-units/USD = 100_000_000_000 minor units`.
pub const DEFAULT_REVIEW_THRESHOLD_MINOR: i128 = 10_000_i128 * 10_000_000_i128;

// ── ReviewConfig ──────────────────────────────────────────────────────────────

/// Configuration for the withdrawal review gate.
///
/// Construct with [`ReviewConfig::default`] to use the built-in threshold, or
/// with [`ReviewConfig::new`] to specify a custom threshold (useful in tests
/// and for production deployments that need a different limit).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewConfig {
    /// Withdrawals **strictly greater than** this amount require manual review.
    /// Stored in USDC minor units (7 decimal places).
    pub threshold: Money,
}

impl ReviewConfig {
    /// Creates a config with a custom threshold.
    ///
    /// `threshold_minor` is in USDC minor units.  Pass `0` to require review
    /// on all withdrawals.
    pub fn new(threshold_minor: i128) -> Self {
        Self {
            threshold: Money::from_minor(Asset::Usdc, threshold_minor),
        }
    }

    /// Parses a whole-number USDC amount (no decimals) into a config.
    ///
    /// This is the single place where the `WITHDRAWAL_REVIEW_THRESHOLD_USDC`
    /// value is interpreted.  It is called once at startup from
    /// `Config::from_env`, so an invalid value fails startup rather than the
    /// first withdrawal request.
    ///
    /// Returns an error string if `raw` cannot be parsed or is out of range.
    pub fn from_whole_usdc(raw: &str) -> Result<Self, String> {
        let whole: i128 = raw.trim().parse().map_err(|_| {
            format!(
                "WITHDRAWAL_REVIEW_THRESHOLD_USDC must be a whole-number USDC amount, got {:?}",
                raw
            )
        })?;
        if whole < 0 {
            return Err(format!(
                "WITHDRAWAL_REVIEW_THRESHOLD_USDC must not be negative, got {whole}"
            ));
        }
        // Convert whole USDC to minor units (7 decimal places).
        let minor = whole
            .checked_mul(10_000_000)
            .ok_or_else(|| "WITHDRAWAL_REVIEW_THRESHOLD_USDC is too large".to_owned())?;
        Ok(Self::new(minor))
    }
}

impl Default for ReviewConfig {
    fn default() -> Self {
        Self::new(DEFAULT_REVIEW_THRESHOLD_MINOR)
    }
}

// ── ReviewDecision ────────────────────────────────────────────────────────────

/// The decision produced by [`check_withdrawal`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewDecision {
    /// The withdrawal is within the threshold and may proceed to signing.
    Approved,
    /// The withdrawal exceeds the threshold and must wait for dual-operator
    /// approval before signing keys are invoked.
    PendingManualReview {
        /// The withdrawal amount that triggered the review.
        amount: Money,
        /// The threshold that was exceeded.
        threshold: Money,
    },
}

impl ReviewDecision {
    /// The withdrawal status string stored in the database.
    pub fn status(&self) -> &'static str {
        match self {
            ReviewDecision::Approved => "approved",
            ReviewDecision::PendingManualReview { .. } => "pending_manual_review",
        }
    }

    /// Returns `true` if the withdrawal requires manual review.
    pub fn requires_review(&self) -> bool {
        matches!(self, ReviewDecision::PendingManualReview { .. })
    }
}

// ── check_withdrawal ──────────────────────────────────────────────────────────

/// Determines whether a withdrawal requires manual review.
///
/// Withdrawals whose `amount` is **strictly greater than**
/// `config.threshold` are flagged as `pending_manual_review` and an alert is
/// logged.  All comparisons are exact integer arithmetic — no floating point.
///
/// # Arguments
///
/// * `amount`  — the withdrawal amount in USDC minor units.
/// * `config`  — the review threshold configuration.
///
/// # Returns
///
/// A [`ReviewDecision`]:
/// - [`ReviewDecision::Approved`] when `amount <= threshold`.
/// - [`ReviewDecision::PendingManualReview`] when `amount > threshold`.
///
/// # Alerting
///
/// When a withdrawal is flagged, a structured `warn!` log event is emitted
/// with `alert = "high_value_withdrawal"`.  Operations tooling should route
/// on this field.
pub fn check_withdrawal(amount: Money, config: &ReviewConfig) -> ReviewDecision {
    if amount.minor > config.threshold.minor {
        // Emit a structured alert. The operations team monitors for
        // `alert = "high_value_withdrawal"` in log aggregation.
        tracing::warn!(
            alert = "high_value_withdrawal",
            amount_minor = amount.minor,
            threshold_minor = config.threshold.minor,
            status = "pending_manual_review",
            "high-value withdrawal flagged for manual review; \
             signing keys will NOT be invoked until dual-operator approval"
        );

        ReviewDecision::PendingManualReview {
            amount,
            threshold: config.threshold,
        }
    } else {
        ReviewDecision::Approved
    }
}

// ── Dual-operator review state machine ────────────────────────────────────────

/// The number of distinct operator approvals required before a withdrawal held
/// for manual review is released to signing.
pub const REQUIRED_APPROVALS: usize = 2;

/// A single operator decision recorded against a withdrawal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewAction {
    /// An operator approved the withdrawal.
    Approve,
    /// An operator rejected the withdrawal, with a human-readable reason.
    Reject { reason: String },
}

impl ReviewAction {
    /// The action string stored in the audit table.
    pub fn as_str(&self) -> &'static str {
        match self {
            ReviewAction::Approve => "approve",
            ReviewAction::Reject { .. } => "reject",
        }
    }
}

/// The outcome of applying an operator decision to a withdrawal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewOutcome {
    /// The withdrawal is still held; more distinct approvals are required.
    Pending { approvals: usize },
    /// The withdrawal has been released to signing.
    Released,
    /// The withdrawal was rejected and the hold released (balance restored).
    Rejected,
}

/// Errors that can occur while applying a review decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewError {
    /// The withdrawal is not currently held for manual review.
    NotPending,
    /// The same operator has already approved this withdrawal.
    DuplicateOperator,
    /// A rejection must include a non-empty reason.
    MissingReason,
}

impl std::fmt::Display for ReviewError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReviewError::NotPending => {
                write!(f, "withdrawal is not pending manual review")
            }
            ReviewError::DuplicateOperator => {
                write!(f, "operator has already approved this withdrawal")
            }
            ReviewError::MissingReason => {
                write!(f, "a rejection reason is required")
            }
        }
    }
}

impl std::error::Error for ReviewError {}

/// In-memory state for a withdrawal held for manual review.
///
/// Tracks the distinct operators who have approved so far.  The state machine
/// enforces that two **different** operator identities must approve before the
/// withdrawal is released to signing, and that a rejection releases the hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewState {
    /// Whether the withdrawal is still held for manual review.
    pub pending: bool,
    /// Distinct operator identities that have approved so far.
    pub approvals: Vec<String>,
}

impl ReviewState {
    /// Creates a new state for a withdrawal held for manual review.
    pub fn pending() -> Self {
        Self {
            pending: true,
            approvals: Vec::new(),
        }
    }

    /// Applies an operator decision, returning the resulting outcome.
    ///
    /// Approvals from the same operator are rejected as
    /// [`ReviewError::DuplicateOperator`].  Once [`REQUIRED_APPROVALS`]
    /// distinct operators have approved, the withdrawal is released.
    /// A rejection releases the hold immediately.
    pub fn apply(
        &mut self,
        operator: &str,
        action: ReviewAction,
    ) -> Result<ReviewOutcome, ReviewError> {
        if !self.pending {
            return Err(ReviewError::NotPending);
        }
        match action {
            ReviewAction::Approve => {
                if self.approvals.iter().any(|op| op == operator) {
                    return Err(ReviewError::DuplicateOperator);
                }
                self.approvals.push(operator.to_owned());
                if self.approvals.len() >= REQUIRED_APPROVALS {
                    self.pending = false;
                    Ok(ReviewOutcome::Released)
                } else {
                    Ok(ReviewOutcome::Pending {
                        approvals: self.approvals.len(),
                    })
                }
            }
            ReviewAction::Reject { reason } => {
                if reason.trim().is_empty() {
                    return Err(ReviewError::MissingReason);
                }
                self.pending = false;
                Ok(ReviewOutcome::Rejected)
            }
        }
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::arithmetic_side_effects)]
mod tests {
    use super::*;

    // Helper: 1 USDC = 10_000_000 minor units (7 decimals).
    fn usdc(whole: i128) -> Money {
        Money::from_minor(Asset::Usdc, whole.saturating_mul(10_000_000))
    }

    fn usdc_minor(minor: i128) -> Money {
        Money::from_minor(Asset::Usdc, minor)
    }

    // ── ReviewConfig ──────────────────────────────────────────────────────────

    #[test]
    fn default_threshold_is_10_000_usdc() {
        let config = ReviewConfig::default();
        assert_eq!(config.threshold.minor, DEFAULT_REVIEW_THRESHOLD_MINOR);
        assert_eq!(config.threshold.minor, usdc(10_000).minor);
    }

    #[test]
    fn custom_threshold_stores_correct_minor_units() {
        let config = ReviewConfig::new(usdc(5_000).minor);
        assert_eq!(config.threshold.minor, 5_000 * 10_000_000);
    }

    #[test]
    fn zero_threshold_flags_all_positive_withdrawals() {
        let config = ReviewConfig::new(0);
        assert!(check_withdrawal(usdc_minor(1), &config).requires_review());
    }

    // ── check_withdrawal: normal / approved cases ─────────────────────────────

    #[test]
    fn withdrawal_below_threshold_is_approved() {
        let config = ReviewConfig::default();
        let decision = check_withdrawal(usdc(9_999), &config);
        assert_eq!(decision, ReviewDecision::Approved);
        assert!(!decision.requires_review());
    }

    #[test]
    fn withdrawal_at_threshold_is_approved() {
        let config = ReviewConfig::default();
        let decision = check_withdrawal(usdc(10_000), &config);
        assert_eq!(decision, ReviewDecision::Approved);
    }

    #[test]
    fn withdrawal_above_threshold_requires_review() {
        let config = ReviewConfig::default();
        let decision = check_withdrawal(usdc(10_001), &config);
        assert!(decision.requires_review());
        assert_eq!(decision.status(), "pending_manual_review");
    }

    // ── Dual-operator approval ────────────────────────────────────────────────

    #[test]
    fn single_approval_is_not_enough() {
        let mut state = ReviewState::pending();
        let outcome = state.apply("alice", ReviewAction::Approve).unwrap();
        assert_eq!(outcome, ReviewOutcome::Pending { approvals: 1 });
        assert!(state.pending);
    }

    #[test]
    fn second_distinct_approval_releases_withdrawal() {
        let mut state = ReviewState::pending();
        state.apply("alice", ReviewAction::Approve).unwrap();
        let outcome = state.apply("bob", ReviewAction::Approve).unwrap();
        assert_eq!(outcome, ReviewOutcome::Released);
        assert!(!state.pending);
    }

    #[test]
    fn same_operator_cannot_approve_twice() {
        let mut state = ReviewState::pending();
        state.apply("alice", ReviewAction::Approve).unwrap();
        let err = state.apply("alice", ReviewAction::Approve).unwrap_err();
        assert_eq!(err, ReviewError::DuplicateOperator);
        assert!(state.pending);
    }

    #[test]
    fn rejection_releases_hold() {
        let mut state = ReviewState::pending();
        let outcome = state
            .apply(
                "alice",
                ReviewAction::Reject {
                    reason: "suspected fraud".to_owned(),
                },
            )
            .unwrap();
        assert_eq!(outcome, ReviewOutcome::Rejected);
        assert!(!state.pending);
    }

    #[test]
    fn rejection_requires_reason() {
        let mut state = ReviewState::pending();
        let err = state
            .apply(
                "alice",
                ReviewAction::Reject {
                    reason: "   ".to_owned(),
                },
            )
            .unwrap_err();
        assert_eq!(err, ReviewError::MissingReason);
        assert!(state.pending);
    }

    #[test]
    fn decision_on_released_withdrawal_is_rejected() {
        let mut state = ReviewState::pending();
        state.apply("alice", ReviewAction::Approve).unwrap();
        state.apply("bob", ReviewAction::Approve).unwrap();
        let err = state.apply("carol", ReviewAction::Approve).unwrap_err();
        assert_eq!(err, ReviewError::NotPending);
    }
}
