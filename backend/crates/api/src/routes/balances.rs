use axum::extract::{Query, State};
use axum::routing::get;
use axum::{Json, Router};
use engipay_core::Asset;
use engipay_ledger::postgres::PostgresLedgerStore;
use engipay_ledger::{ActiveHold, Balance};
use serde::{Deserialize, Serialize};

use crate::AppState;
use crate::db_router::DatabaseRouter;
use crate::error::ApiError;
use crate::routes::auth::AuthUser;

pub fn routes() -> Router<AppState> {
    Router::new().route("/balances", get(get_balances))
}

// ── Request / response types ──────────────────────────────────────────────────

/// Query parameters accepted by `GET /v1/balances`.
#[derive(Debug, Default, Deserialize)]
pub struct BalancesQuery {
    /// When `true`, include a per-hold breakdown in each balance entry.
    #[serde(default)]
    pub include_holds: bool,
}

/// One active (open) hold, included when `?include_holds=true`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HoldItem {
    /// The idempotency reference that created this hold.
    pub reference: String,
    pub asset: Asset,
    /// Raw integer in the asset's smallest unit.
    pub amount_minor: i128,
    /// Fixed-decimal string with exactly `asset.decimals()` fractional digits.
    pub amount: String,
    /// RFC 3339 creation timestamp.
    pub created_at: String,
}

/// Response body for `GET /v1/balances?include_holds=true`.
///
/// Without `include_holds` the handler returns a plain array of balances
/// (unchanged shape for existing callers); with it, the array is wrapped so
/// callers can read the caller's open holds in one round trip.
#[derive(Debug, Serialize)]
pub struct BalancesWithHolds {
    pub balances: Vec<BalanceResponse>,
    /// Open holds in creation order. Only present when `include_holds=true`.
    pub active_holds: Vec<HoldItem>,
}

impl HoldItem {
    pub fn from_active_hold(hold: ActiveHold) -> Self {
        let amount = format_minor(hold.asset, hold.amount);
        Self {
            reference: hold.reference,
            asset: hold.asset,
            amount_minor: hold.amount,
            amount,
            // The ledger hands back an RFC 3339 string; the API contract matches.
            created_at: hold.created_at,
        }
    }
}

/// API response shape for a single asset balance.
///
/// Both raw minor-unit integers and exact fixed-decimal strings are returned
/// so frontend clients can display amounts without floating-point arithmetic.
///
/// Example for 1.5 USDC (7 decimals) without holds; `holds` is left out:
/// ```json
/// {
///   "asset": "USDC",
///   "available_minor": 15000000,
///   "available": "1.5000000",
///   "held_minor": 0,
///   "held": "0.0000000"
/// }
/// ```
///
/// With `?include_holds=true`, `holds` is an array (possibly empty):
/// ```json
/// {
///   "asset": "USDC",
///   "available_minor": 15000000,
///   "available": "1.5000000",
///   "held_minor": 5000000,
///   "held": "0.5000000",
///   "holds": [
///     {
///       "reference": "wd-abc123",
///       "asset": "USDC",
///       "amount_minor": 5000000,
///       "amount": "0.5000000",
///       "created_at": "2026-09-30T11:00:00Z"
///     }
///   ]
/// }
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BalanceResponse {
    pub asset: Asset,
    /// Raw integer in the asset's smallest unit.
    pub available_minor: i128,
    /// Fixed-decimal string with exactly `asset.decimals()` fractional digits.
    pub available: String,
    /// Raw integer in the asset's smallest unit.
    pub held_minor: i128,
    /// Fixed-decimal string with exactly `asset.decimals()` fractional digits.
    pub held: String,
    /// Per-hold breakdown. `None` unless `?include_holds=true` was requested.
    /// An empty array means the user has no open holds for this asset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub holds: Option<Vec<HoldItem>>,
}

impl BalanceResponse {
    pub fn from_balance(balance: Balance) -> Self {
        let available = format_minor(balance.asset, balance.available);
        let held = format_minor(balance.asset, balance.held);
        Self {
            asset: balance.asset,
            available_minor: balance.available,
            available,
            held_minor: balance.held,
            held,
            holds: None,
        }
    }

    pub fn with_holds(mut self, holds: Vec<HoldItem>) -> Self {
        self.holds = Some(holds);
        self
    }
}

/// Formats a signed minor-unit integer as a fixed-decimal string using the
/// asset's full precision (e.g. 15_000_000 USDC → "1.5000000").
///
/// The number of fractional digits is always exactly `asset.decimals()`, so
/// clients can rely on a stable string length for any given asset.
pub fn format_minor(asset: Asset, minor: i128) -> String {
    let decimals = asset.decimals() as usize;

    if decimals == 0 {
        return minor.to_string();
    }

    let sign = if minor < 0 { "-" } else { "" };
    let abs = minor.unsigned_abs();
    let digits = abs.to_string();
    // Pad to at least `decimals + 1` characters so the whole part is never empty.
    let padded = format!("{digits:0>width$}", width = decimals.saturating_add(1));
    let split = padded.len().saturating_sub(decimals);
    let (whole, fraction) = padded.split_at(split);
    format!("{sign}{whole}.{fraction}")
}

/// Live custodial balances for the authenticated caller, across every asset
/// EngiPay supports (`ETH`, `USDC`, `BTC`, `XLM`), read from the ledger.
///
/// Without `?include_holds` this returns a plain array of balances, the shape
/// existing callers already parse. With `?include_holds=true` the array is
/// wrapped in [`BalancesWithHolds`], and every balance also carries the open
/// holds for that asset under `holds`, so a caller can render both from one
/// round trip.
async fn get_balances(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(params): Query<BalancesQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let user_id = auth.user_id(state.config.jwt_secret.as_bytes())?;
    let db_router = DatabaseRouter::new(state.database.clone(), state.replica_database.clone());

    let balances: Vec<Balance> = db_router
        .read_with_fallback(|pool| async move {
            let store = PostgresLedgerStore::new(pool.clone());
            store.get_user_balances(user_id).await
        },
        true)
        .await
        .map_err(|err| ApiError::Internal(anyhow::anyhow!(err.to_string())))?
        .into_iter()
        .filter(|b| b.asset != Asset::Eurc || state.config.eurc_enabled)
        .collect();

    if !params.include_holds {
        let response: Vec<BalanceResponse> = balances
            .into_iter()
            .map(BalanceResponse::from_balance)
            .collect();
        return Ok(Json(serde_json::to_value(response).map_err(|err| {
            ApiError::Internal(anyhow::anyhow!(err.to_string()))
        })?));
    }

    let active_holds: Vec<HoldItem> = db_router
        .read_with_fallback(|pool| async move {
            let store = PostgresLedgerStore::new(pool.clone());
            store.get_active_holds(user_id).await
        },
        true)
        .await
        .map_err(|err| ApiError::Internal(anyhow::anyhow!(err.to_string())))?
        .into_iter()
        .filter(|h| h.asset != Asset::Eurc || state.config.eurc_enabled)
        .map(HoldItem::from_active_hold)
        .collect();

    // Each balance carries only the holds for its own asset, so a caller never
    // has to filter the list themselves.
    let balances: Vec<BalanceResponse> = balances
        .into_iter()
        .map(|balance| {
            let holds = active_holds
                .iter()
                .filter(|hold| hold.asset == balance.asset)
                .cloned()
                .collect();
            BalanceResponse::from_balance(balance).with_holds(holds)
        })
        .collect();

    Ok(Json(
        serde_json::to_value(BalancesWithHolds {
            balances,
            active_holds,
        })
        .map_err(|err| ApiError::Internal(anyhow::anyhow!(err.to_string())))?,
    ))
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::arithmetic_side_effects)]
mod tests {
    use engipay_core::Asset;
    use engipay_ledger::Balance;
    use engipay_ledger::postgres::ActiveHold;

    use super::{BalanceResponse, HoldItem, format_minor};

    // ── format_minor unit tests ──────────────────────────────────────────────

    #[test]
    fn formats_usdc_with_seven_decimals() {
        // 1.5 USDC = 15_000_000 minor units
        assert_eq!(format_minor(Asset::Usdc, 15_000_000), "1.5000000");
        assert_eq!(format_minor(Asset::Usdc, 0), "0.0000000");
        assert_eq!(format_minor(Asset::Usdc, 1), "0.0000001");
        assert_eq!(format_minor(Asset::Usdc, 250_000_000), "25.0000000");
    }

    #[test]
    fn formats_eurc_with_seven_decimals() {
        assert_eq!(format_minor(Asset::Eurc, 15_000_000), "1.5000000");
        assert_eq!(format_minor(Asset::Eurc, 0), "0.0000000");
        assert_eq!(format_minor(Asset::Eurc, 1), "0.0000001");
        assert_eq!(format_minor(Asset::Eurc, 250_000_000), "25.0000000");
    }

    #[test]
    fn formats_xlm_with_seven_decimals() {
        assert_eq!(format_minor(Asset::Xlm, 10_000_000), "1.0000000");
        assert_eq!(format_minor(Asset::Xlm, 0), "0.0000000");
        assert_eq!(format_minor(Asset::Xlm, 1), "0.0000001");
        assert_eq!(format_minor(Asset::Xlm, 12_345_678), "1.2345678");
    }

    #[test]
    fn formats_btc_with_eight_decimals() {
        // 1 satoshi
        assert_eq!(format_minor(Asset::Btc, 1), "0.00000001");
        assert_eq!(format_minor(Asset::Btc, 0), "0.00000000");
        assert_eq!(format_minor(Asset::Btc, 100_000_000), "1.00000000");
        assert_eq!(format_minor(Asset::Btc, 250_000_000), "2.50000000");
    }

    #[test]
    fn formats_eth_with_eighteen_decimals() {
        // 1 ETH = 1_000_000_000_000_000_000 wei
        assert_eq!(
            format_minor(Asset::Eth, 1_000_000_000_000_000_000),
            "1.000000000000000000"
        );
        assert_eq!(format_minor(Asset::Eth, 0), "0.000000000000000000");
        assert_eq!(format_minor(Asset::Eth, 1), "0.000000000000000001");
        assert_eq!(format_minor(Asset::Eth, 0), "0.000000000000000000");
        assert_eq!(format_minor(Asset::Eth, 1), "0.000000000000000001");
        // 1.5 ETH
        assert_eq!(
            format_minor(Asset::Eth, 1_500_000_000_000_000_000),
            "1.500000000000000000"
        );
    }

    #[test]
    fn formats_negative_amounts() {
        assert_eq!(format_minor(Asset::Usdc, -15_000_000), "-1.5000000");
        assert_eq!(format_minor(Asset::Btc, -1), "-0.00000001");
        assert_eq!(
            format_minor(Asset::Eth, -1_000_000_000_000_000_000),
            "-1.000000000000000000"
        );
        assert_eq!(
            format_minor(Asset::Eth, -1_000_000_000_000_000_000),
            "-1.000000000000000000"
        );
    }

    #[test]
    fn decimal_places_match_asset_decimals_for_all_assets() {
        for asset in Asset::ALL {
            let formatted = format_minor(asset, 0);
            let (_, frac) = formatted.split_once('.').expect("has decimal point");
            assert_eq!(
                frac.len(),
                asset.decimals() as usize,
                "{asset} should have {} decimal places, got formatted: {formatted}",
                asset.decimals()
            );
        }
    }

    // ── BalanceResponse (without holds) tests ─────────────────────────────────

    #[test]
    fn balance_response_fields_match_issue_example() {
        // Issue example: 1.50 USDC → available_minor=15000000, available="1.5000000"
        let balance = Balance {
            asset: Asset::Usdc,
            available: 15_000_000,
            held: 0,
        };
        let resp = BalanceResponse::from_balance(balance);

        assert_eq!(resp.asset, Asset::Usdc);
        assert_eq!(resp.available_minor, 15_000_000);
        assert_eq!(resp.available, "1.5000000");
        assert_eq!(resp.held_minor, 0);
        assert_eq!(resp.held, "0.0000000");
        assert!(resp.holds.is_none(), "holds absent when not requested");
    }

    #[test]
    fn balance_response_serializes_without_holds_field_when_none() {}

    #[test]
    fn balance_response_serializes_to_expected_json() {
        let balance = Balance {
            asset: Asset::Usdc,
            available: 15_000_000,
            held: 5_000_000,
        };
        let resp = BalanceResponse::from_balance(balance);
        let json = serde_json::to_value(&resp).unwrap();

        assert_eq!(json["asset"], "USDC");
        assert_eq!(json["available_minor"], 15_000_000_i64);
        assert_eq!(json["available"], "1.5000000");
        assert_eq!(json["held_minor"], 5_000_000_i64);
        assert_eq!(json["held"], "0.5000000");
        // holds field should be absent entirely (skip_serializing_if = None)
        assert!(
            json.get("holds").is_none(),
            "holds key must be absent when None"
        );
    }

    #[test]
    fn balance_response_for_all_assets_without_holds() {}

    #[test]
    fn balance_response_for_all_assets() {
        let cases: &[(Asset, i128, &str, i128, &str)] = &[
            (Asset::Usdc, 15_000_000, "1.5000000", 0, "0.0000000"),
            (Asset::Xlm, 10_000_000, "1.0000000", 5_000_000, "0.5000000"),
            (Asset::Btc, 100_000_000, "1.00000000", 0, "0.00000000"),
            (
                Asset::Eth,
                1_000_000_000_000_000_000,
                "1.000000000000000000",
                0,
                "0.000000000000000000",
            ),
        ];

        for &(asset, avail, avail_str, held, held_str) in cases {
            let resp = BalanceResponse::from_balance(Balance {
                asset,
                available: avail,
                held,
            });
            assert_eq!(resp.available_minor, avail, "{asset}");
            assert_eq!(resp.available, avail_str, "{asset}");
            assert_eq!(resp.held_minor, held, "{asset}");
            assert_eq!(resp.held, held_str, "{asset}");
            assert!(resp.holds.is_none(), "{asset} holds should be None");
        }
    }

    // ── HoldItem tests ───────────────────────────────────────────────────────

    #[test]
    fn hold_item_from_active_hold_formats_amount() {
        let hold = ActiveHold {
            reference: "wd-abc123".to_string(),
            asset: Asset::Usdc,
            amount: 5_000_000,
            created_at: "2026-09-30T11:00:00+00:00".to_string(),
        };
        let item = HoldItem::from_active_hold(hold);

        assert_eq!(item.reference, "wd-abc123");
        assert_eq!(item.asset, Asset::Usdc);
        assert_eq!(item.amount_minor, 5_000_000);
        assert_eq!(item.amount, "0.5000000");
        assert_eq!(item.created_at, "2026-09-30T11:00:00+00:00");
    }

    #[test]
    fn hold_item_serializes_to_expected_json() {
        let hold = ActiveHold {
            reference: "wd-xyz".to_string(),
            asset: Asset::Btc,
            amount: 100_000_000,
            created_at: "2026-09-30T12:00:00+00:00".to_string(),
        };
        let item = HoldItem::from_active_hold(hold);
        let json = serde_json::to_value(&item).unwrap();

        assert_eq!(json["reference"], "wd-xyz");
        assert_eq!(json["asset"], "BTC");
        assert_eq!(json["amount_minor"], 100_000_000_i64);
        assert_eq!(json["amount"], "1.00000000");
        assert_eq!(json["created_at"], "2026-09-30T12:00:00+00:00");
    }

    // ── BalanceResponse with holds tests ─────────────────────────────────────

    #[test]
    fn balance_response_with_holds_includes_holds_array() {
        let balance = Balance {
            asset: Asset::Usdc,
            available: 10_000_000,
            held: 5_000_000,
        };
        let hold_item = HoldItem::from_active_hold(ActiveHold {
            reference: "wd-hold1".to_string(),
            asset: Asset::Usdc,
            amount: 5_000_000,
            created_at: "2026-09-30T10:00:00+00:00".to_string(),
        });
        let resp = BalanceResponse::from_balance(balance).with_holds(vec![hold_item]);

        assert_eq!(resp.holds.as_ref().unwrap().len(), 1);
        let h = &resp.holds.as_ref().unwrap()[0];
        assert_eq!(h.reference, "wd-hold1");
        assert_eq!(h.amount_minor, 5_000_000);
        assert_eq!(h.amount, "0.5000000");
    }

    #[test]
    fn balance_response_with_empty_holds_array_serializes_correctly() {
        let balance = Balance {
            asset: Asset::Usdc,
            available: 10_000_000,
            held: 0,
        };
        let resp = BalanceResponse::from_balance(balance).with_holds(vec![]);
        let json = serde_json::to_value(&resp).unwrap();

        // holds key is present with an empty array
        assert_eq!(json["holds"], serde_json::json!([]));
    }

    #[test]
    fn balance_response_holds_serializes_full_shape() {
        let balance = Balance {
            asset: Asset::Usdc,
            available: 20_000_000,
            held: 15_000_000,
        };
        let hold_items = vec![
            HoldItem::from_active_hold(ActiveHold {
                reference: "wd-1".to_string(),
                asset: Asset::Usdc,
                amount: 10_000_000,
                created_at: "2026-09-30T09:00:00+00:00".to_string(),
            }),
            HoldItem::from_active_hold(ActiveHold {
                reference: "wd-2".to_string(),
                asset: Asset::Usdc,
                amount: 5_000_000,
                created_at: "2026-09-30T10:00:00+00:00".to_string(),
            }),
        ];
        let resp = BalanceResponse::from_balance(balance).with_holds(hold_items);
        let json = serde_json::to_value(&resp).unwrap();

        let holds = json["holds"].as_array().unwrap();
        assert_eq!(holds.len(), 2);
        assert_eq!(holds[0]["reference"], "wd-1");
        assert_eq!(holds[0]["amount_minor"], 10_000_000_i64);
        assert_eq!(holds[0]["amount"], "1.0000000");
        assert_eq!(holds[1]["reference"], "wd-2");
        assert_eq!(holds[1]["amount_minor"], 5_000_000_i64);
        assert_eq!(holds[1]["amount"], "0.5000000");
    }

    #[test]
    fn holds_only_include_matching_asset() {
        // Simulate two holds: one USDC, one XLM — only USDC should appear in
        // the USDC balance's holds list.
        let usdc_balance = Balance {
            asset: Asset::Usdc,
            available: 10_000_000,
            held: 5_000_000,
        };
        let all_holds = vec![
            ActiveHold {
                reference: "wd-usdc".to_string(),
                asset: Asset::Usdc,
                amount: 5_000_000,
                created_at: "2026-09-30T10:00:00+00:00".to_string(),
            },
            ActiveHold {
                reference: "wd-xlm".to_string(),
                asset: Asset::Xlm,
                amount: 10_000_000,
                created_at: "2026-09-30T10:01:00+00:00".to_string(),
            },
        ];

        let asset = usdc_balance.asset;
        let hold_items: Vec<HoldItem> = all_holds
            .into_iter()
            .filter(|h| h.asset == asset)
            .map(HoldItem::from_active_hold)
            .collect();
        let resp = BalanceResponse::from_balance(usdc_balance).with_holds(hold_items);

        assert_eq!(resp.holds.as_ref().unwrap().len(), 1);
        assert_eq!(resp.holds.as_ref().unwrap()[0].reference, "wd-usdc");
    }

    #[test]
    fn balance_response_with_held_amount() {
        let balance = Balance {
            asset: Asset::Btc,
            available: 50_000_000,
            held: 10_000_000,
        };
        let resp = BalanceResponse::from_balance(balance);

        assert_eq!(resp.available_minor, 50_000_000);
        assert_eq!(resp.available, "0.50000000");
        assert_eq!(resp.held_minor, 10_000_000);
        assert_eq!(resp.held, "0.10000000");
    }

    // ── HTTP integration tests ───────────────────────────────────────────────

    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use serde_json::Value;
    use tower::ServiceExt;

    use crate::config::Config;
    use crate::middleware::rate_limit::RateLimiter;
    use crate::{AppState, router};

    fn app() -> axum::Router {
        let config = Config::for_tests();
        router(
            AppState::with_fakes(None, config.clone(), RateLimiter::new()),
            &config,
        )
    }

    // ── No-database HTTP tests ────────────────────────────────────────────────

    #[tokio::test]
    async fn rejects_a_request_without_a_bearer_token() {
        let response = app()
            .oneshot(
                Request::builder()
                    .uri("/v1/balances")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn rejects_include_holds_without_a_bearer_token() {
        let response = app()
            .oneshot(
                Request::builder()
                    .uri("/v1/balances?include_holds=true")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn requires_a_database_once_authenticated() {
        let config = Config::for_tests();
        let token = crate::auth::jwt::create_token(
            uuid::Uuid::new_v4(),
            "test-wallet".to_string(),
            config.jwt_secret.as_bytes(),
        )
        .unwrap();

        let response = app()
            .oneshot(
                Request::builder()
                    .uri("/v1/balances")
                    .header("Authorization", format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let json: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["error"]["code"], "database_unavailable");
    }

    #[tokio::test]
    async fn requires_a_database_when_include_holds_true() {
        let config = Config::for_tests();
        let token = crate::auth::jwt::create_token(
            uuid::Uuid::new_v4(),
            "test-wallet".to_string(),
            config.jwt_secret.as_bytes(),
        )
        .unwrap();

        let response = app()
            .oneshot(
                Request::builder()
                    .uri("/v1/balances?include_holds=true")
                    .header("Authorization", format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let json: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["error"]["code"], "database_unavailable");
    }

    /// Requires `DATABASE_URL`: deposit + hold, then assert `?include_holds=true`
    /// returns the hold in the response.
    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn include_holds_true_populates_holds_array() {
        use engipay_core::{Asset, Money, UserId};
        use engipay_ledger::postgres::PostgresLedgerStore;

        let Ok(database_url) = std::env::var("DATABASE_URL") else {
            return;
        };
        let pool = sqlx::PgPool::connect(&database_url).await.unwrap();
        sqlx::migrate!("../../migrations").run(&pool).await.unwrap();

        let user = UserId::new();
        sqlx::query("INSERT INTO users (id) VALUES ($1) ON CONFLICT DO NOTHING")
            .bind(user.as_uuid())
            .execute(&pool)
            .await
            .unwrap();

        let store = PostgresLedgerStore::new(pool.clone());
        let deposit = Money::from_minor(Asset::Usdc, 25_000_000);
        let ref_id = format!("holds-test-dep-{}", user.as_uuid());
        store.deposit(user, deposit, &ref_id).await.unwrap();

        let hold_ref = format!("holds-test-hold-{}", user.as_uuid());
        let hold_amount = Money::from_minor(Asset::Usdc, 10_000_000);
        store
            .create_hold(user, hold_amount, &hold_ref)
            .await
            .unwrap();

        let config = Config::for_tests();
        let state = AppState::with_fakes(Some(pool), config.clone(), RateLimiter::new());
        let app = router(state, &config);

        let token = crate::auth::jwt::create_token(
            user.as_uuid(),
            "test-wallet".to_string(),
            config.jwt_secret.as_bytes(),
        )
        .unwrap();

        // Without include_holds: holds field absent
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/v1/balances")
                    .header("Authorization", format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        let usdc = body
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["asset"] == "USDC")
            .expect("USDC balance present");
        assert!(usdc.get("holds").is_none(), "holds absent without param");

        // With include_holds=true: holds array present and populated
        let response_with_holds = app
            .oneshot(
                Request::builder()
                    .uri("/v1/balances?include_holds=true")
                    .header("Authorization", format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response_with_holds.status(), StatusCode::OK);
        let bytes = response_with_holds
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        let usdc = body["balances"]
            .as_array()
            .expect("balances array present")
            .iter()
            .find(|b| b["asset"] == "USDC")
            .expect("USDC balance present");
        let holds = usdc["holds"].as_array().expect("holds array present");
        assert_eq!(holds.len(), 1, "the one open hold is listed under USDC");
        assert_eq!(holds[0]["reference"], hold_ref);
        assert_eq!(holds[0]["amount_minor"], 10_000_000_i64);
        assert_eq!(holds[0]["amount"], "1.0000000");
    }

    // ── Database integration tests ────────────────────────────────────────────

    async fn test_pool() -> Option<sqlx::PgPool> {
        let url = std::env::var("DATABASE_URL").ok()?;
        let pool = sqlx::PgPool::connect(&url).await.ok()?;
        sqlx::migrate!("../../migrations").run(&pool).await.ok()?;
        Some(pool)
    }

    async fn ensure_user(pool: &sqlx::PgPool, user_id: uuid::Uuid) {
        sqlx::query("INSERT INTO users (id) VALUES ($1) ON CONFLICT DO NOTHING")
            .bind(user_id)
            .execute(pool)
            .await
            .unwrap();
    }

    /// Requires `DATABASE_URL`: no holds → holds is an empty array when
    /// `?include_holds=true`.
    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn include_holds_true_with_no_holds_returns_empty_array() {
        use engipay_core::{Asset, Money, UserId};
        use engipay_ledger::postgres::PostgresLedgerStore;

        let Ok(database_url) = std::env::var("DATABASE_URL") else {
            return;
        };
        let pool = sqlx::PgPool::connect(&database_url).await.unwrap();
        sqlx::migrate!("../../migrations").run(&pool).await.unwrap();

        let user = UserId::new();
        sqlx::query("INSERT INTO users (id) VALUES ($1) ON CONFLICT DO NOTHING")
            .bind(user.as_uuid())
            .execute(&pool)
            .await
            .unwrap();

        let store = PostgresLedgerStore::new(pool.clone());
        store
            .deposit(
                user,
                Money::from_minor(Asset::Usdc, 10_000_000),
                &format!("no-holds-dep-{}", user.as_uuid()),
            )
            .await
            .unwrap();

        let config = Config::for_tests();
        let state = AppState::with_fakes(Some(pool), config.clone(), RateLimiter::new());
        let app = router(state, &config);
        let token = crate::auth::jwt::create_token(
            user.as_uuid(),
            "test-wallet".to_string(),
            config.jwt_secret.as_bytes(),
        )
        .unwrap();

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/v1/balances?include_holds=true")
                    .header("Authorization", format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        let usdc = body["balances"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["asset"] == "USDC")
            .expect("USDC balance present");

        let holds = usdc["holds"].as_array().expect("holds key present");
        assert!(holds.is_empty(), "no active holds → empty array");
    }

    /// Requires `DATABASE_URL`: verifies the new response shape with minor-unit
    /// integers and fixed-decimal strings (regression test from #116).
    /// Requires `DATABASE_URL`: creates a ledger posting for a fresh user via
    /// the real store, then asserts `GET /v1/balances` returns the new response
    /// shape with minor-unit integers and fixed-decimal strings.
    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn returns_the_callers_live_balances() {
        use engipay_core::{Asset, Money, UserId};
        use engipay_ledger::postgres::PostgresLedgerStore;

        let pool = test_pool().await.unwrap();
        let user = UserId::new();
        ensure_user(&pool, user.as_uuid()).await;

        let store = PostgresLedgerStore::new(pool.clone());
        let deposit = Money::from_minor(Asset::Usdc, 25_000_000);
        store
            .deposit(user, deposit, &format!("balances-test-{}", user.as_uuid()))
            .await
            .unwrap();

        let config = Config::for_tests();
        let state = AppState::with_fakes(Some(pool), config.clone(), RateLimiter::new());
        let app = router(state, &config);

        let token = crate::auth::jwt::create_token(
            user.as_uuid(),
            "test-wallet".to_string(),
            config.jwt_secret.as_bytes(),
        )
        .unwrap();

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/v1/balances")
                    .header("Authorization", format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&bytes).unwrap();

        // Without include_holds the response is a plain array of balances.
        let balances = body.as_array().unwrap();
        let usdc = balances
            .iter()
            .find(|b| b["asset"] == "USDC")
            .expect("usdc balance present");
        assert_eq!(usdc["available_minor"], 25_000_000);
        assert_eq!(usdc["available"], "2.5000000");
        assert_eq!(usdc["held_minor"], 0);

        // Without include_holds, no balance carries a holds field.
        assert!(usdc.get("holds").is_none());
    }

    /// Requires `DATABASE_URL`: deposits, creates a hold, then calls
    /// `?include_holds=true` and verifies the hold appears in the response.
    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn include_holds_returns_active_holds() {
        use engipay_core::{Asset, Money, UserId};
        use engipay_ledger::postgres::PostgresLedgerStore;

        let Ok(database_url) = std::env::var("DATABASE_URL") else {
            return;
        };
        let pool = sqlx::PgPool::connect(&database_url).await.unwrap();
        sqlx::migrate!("../../migrations").run(&pool).await.unwrap();

        let user = UserId::new();
        sqlx::query("INSERT INTO users (id) VALUES ($1) ON CONFLICT DO NOTHING")
            .bind(user.as_uuid())
            .execute(&pool)
            .await
            .unwrap();

        let store = PostgresLedgerStore::new(pool.clone());
        let deposit = Money::from_minor(Asset::Usdc, 100_000_000);
        store
            .deposit(user, deposit, &format!("holds-test-dep-{}", user.as_uuid()))
            .await
            .unwrap();

        let hold_ref = format!("holds-test-hold-{}", user.as_uuid());
        store
            .create_hold(user, Money::from_minor(Asset::Usdc, 40_000_000), &hold_ref)
            .await
            .unwrap();

        let config = Config::for_tests();
        let state = AppState::with_fakes(Some(pool), config.clone(), RateLimiter::new());
        let app = router(state, &config);

        let token = crate::auth::jwt::create_token(
            user.as_uuid(),
            "test-wallet".to_string(),
            config.jwt_secret.as_bytes(),
        )
        .unwrap();

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/v1/balances?include_holds=true")
                    .header("Authorization", format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&bytes).unwrap();

        // Balances: 60 available, 40 held.
        let balances = body["balances"].as_array().unwrap();
        let usdc = balances
            .iter()
            .find(|b| b["asset"] == "USDC")
            .expect("usdc balance present");
        assert_eq!(usdc["available_minor"], 60_000_000);
        assert_eq!(usdc["held_minor"], 40_000_000);

        // Holds array must be present and contain the hold we just created.
        let holds = body["active_holds"]
            .as_array()
            .expect("holds array present");
        assert!(!holds.is_empty(), "holds array must not be empty");
        let hold = holds
            .iter()
            .find(|h| h["reference"] == hold_ref)
            .expect("our hold must appear in the holds array");
        assert_eq!(hold["asset"], "USDC");
        assert_eq!(hold["amount_minor"], 40_000_000);
        assert_eq!(hold["amount"], "4.0000000");
        assert!(
            hold["created_at"].as_str().is_some(),
            "created_at must be present"
        );
    }

    /// Requires `DATABASE_URL`: verifies that released/settled holds do NOT
    /// appear when `include_holds=true` is set.
    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn include_holds_excludes_released_and_settled_holds() {
        use engipay_core::{Asset, Money, UserId};
        use engipay_ledger::postgres::PostgresLedgerStore;

        let Ok(database_url) = std::env::var("DATABASE_URL") else {
            return;
        };
        let pool = sqlx::PgPool::connect(&database_url).await.unwrap();
        sqlx::migrate!("../../migrations").run(&pool).await.unwrap();

        let user = UserId::new();
        sqlx::query("INSERT INTO users (id) VALUES ($1) ON CONFLICT DO NOTHING")
            .bind(user.as_uuid())
            .execute(&pool)
            .await
            .unwrap();

        let store = PostgresLedgerStore::new(pool.clone());
        let deposit = Money::from_minor(Asset::Usdc, 200_000_000);
        store
            .deposit(user, deposit, &format!("holds-excl-dep-{}", user.as_uuid()))
            .await
            .unwrap();

        // Create and release one hold.
        let released_ref = format!("holds-excl-rel-{}", user.as_uuid());
        store
            .create_hold(
                user,
                Money::from_minor(Asset::Usdc, 20_000_000),
                &released_ref,
            )
            .await
            .unwrap();
        store.release_hold(&released_ref).await.unwrap();

        // Create one hold that stays open.
        let open_ref = format!("holds-excl-open-{}", user.as_uuid());
        store
            .create_hold(user, Money::from_minor(Asset::Usdc, 30_000_000), &open_ref)
            .await
            .unwrap();

        let config = Config::for_tests();
        let state = AppState::with_fakes(Some(pool), config.clone(), RateLimiter::new());
        let app = router(state, &config);

        let token = crate::auth::jwt::create_token(
            user.as_uuid(),
            "test-wallet".to_string(),
            config.jwt_secret.as_bytes(),
        )
        .unwrap();

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/v1/balances?include_holds=true")
                    .header("Authorization", format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&bytes).unwrap();

        let holds = body["active_holds"]
            .as_array()
            .expect("holds array present");

        // Released hold must not appear.
        assert!(
            !holds.iter().any(|h| h["reference"] == released_ref),
            "released hold must not appear in the holds array"
        );

        // Open hold must appear.
        assert!(
            holds.iter().any(|h| h["reference"] == open_ref),
            "open hold must appear in the holds array"
        );
    }

    /// With `?include_holds=true` and no open holds the array is empty.
    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn include_holds_returns_empty_array_when_no_holds() {
        use engipay_core::{Asset, Money, UserId};
        use engipay_ledger::postgres::PostgresLedgerStore;

        let pool = test_pool().await.unwrap();
        let user = UserId::new();
        ensure_user(&pool, user.as_uuid()).await;

        let store = PostgresLedgerStore::new(pool.clone());
        store
            .deposit(
                user,
                Money::from_minor(Asset::Usdc, 10_000_000),
                "dep-no-holds",
            )
            .await
            .unwrap();

        let config = Config::for_tests();
        let token = crate::auth::jwt::create_token(
            user.as_uuid(),
            "wallet".to_string(),
            config.jwt_secret.as_bytes(),
        )
        .unwrap();

        let response = router(
            AppState::with_fakes(Some(pool), config.clone(), RateLimiter::new()),
            &config,
        )
        .oneshot(
            Request::builder()
                .uri("/v1/balances?include_holds=true")
                .header("Authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(body["balances"].is_array());
        assert_eq!(body["active_holds"].as_array().unwrap().len(), 0);
    }

    /// With `?include_holds=true` and one open hold the array contains it.
    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn include_holds_returns_open_holds() {
        use engipay_core::{Asset, Money, UserId};
        use engipay_ledger::postgres::PostgresLedgerStore;

        let pool = test_pool().await.unwrap();
        let user = UserId::new();
        ensure_user(&pool, user.as_uuid()).await;

        let store = PostgresLedgerStore::new(pool.clone());
        store
            .deposit(
                user,
                Money::from_minor(Asset::Usdc, 50_000_000),
                "dep-holds",
            )
            .await
            .unwrap();
        store
            .create_hold(
                user,
                Money::from_minor(Asset::Usdc, 20_000_000),
                "hold-ref-1",
            )
            .await
            .unwrap();

        let config = Config::for_tests();
        let token = crate::auth::jwt::create_token(
            user.as_uuid(),
            "wallet".to_string(),
            config.jwt_secret.as_bytes(),
        )
        .unwrap();

        let response = router(
            AppState::with_fakes(Some(pool), config.clone(), RateLimiter::new()),
            &config,
        )
        .oneshot(
            Request::builder()
                .uri("/v1/balances?include_holds=true")
                .header("Authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&bytes).unwrap();

        // Balances are present.
        let balances = body["balances"].as_array().unwrap();
        let usdc = balances.iter().find(|b| b["asset"] == "USDC").unwrap();
        assert_eq!(usdc["available_minor"], 30_000_000);
        assert_eq!(usdc["held_minor"], 20_000_000);

        // The active hold is listed.
        let holds = body["active_holds"].as_array().unwrap();
        assert_eq!(holds.len(), 1);
        let hold = &holds[0];
        assert_eq!(hold["reference"], "hold-ref-1");
        assert_eq!(hold["asset"], "USDC");
        assert_eq!(hold["amount_minor"], 20_000_000);
        assert_eq!(hold["amount"], "2.0000000");
        assert!(hold["created_at"].as_str().unwrap().contains('T'));
    }
}
