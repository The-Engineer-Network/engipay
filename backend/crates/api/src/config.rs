use std::env;

#[derive(Debug, Clone)]
pub struct Config {
    pub bind_addr: String,
    pub database_url: Option<String>,
    pub replica_database_url: Option<String>,
    pub db_max_connections: u32,
    pub allowed_origins: Vec<String>,
    pub json_logs: bool,
    pub stellar_server_secret: Option<String>,
    /// HMAC-SHA256 signing key for session JWTs (see `auth::jwt`).
    pub jwt_secret: String,
    /// The custody account on Stellar (`G...`). Users get a unique muxed `M...`
    /// address derived from it. When unset the Stellar deposit-address endpoint
    /// returns 503.
    pub stellar_custody_account: Option<String>,
    /// Shared Base (EVM) custody address (`0x...`). When unset the Base
    /// deposit-address endpoint returns 503.
    pub base_custody_address: Option<String>,
    /// Shared Bitcoin custody address. When unset the Bitcoin deposit-address
    /// endpoint returns 503.
    pub bitcoin_custody_address: Option<String>,
    /// Daily transaction limit for tier 0 (in USDC minor units, 7 decimals).
    /// Higher tiers scale by (tier + 1). Default: 500 USDC.
    pub tier_0_daily_limit_minor: i128,
    /// Kobo that buy one whole USDC, for Naira buy quotes (`BUY_KOBO_PER_USDC`).
    /// Unset means no quote can be made: the rate is never invented.
    pub buy_kobo_per_usdc: Option<i128>,
    /// Fee on Naira buys in basis points (`BUY_FEE_BPS`). Unset means no quote.
    pub buy_fee_bps: Option<u32>,
    /// Identifier of the current Ed25519 key used to sign transaction receipts
    /// (`RECEIPT_SIGNING_KEY_ID`). Embedded in every receipt so verifiers can
    /// pick the matching public key.
    pub receipt_signing_key_id: String,
    /// Current Ed25519 secret key used to sign receipts (`RECEIPT_SIGNING_KEY`),
    /// encoded as base64 or hex. When unset, receipts cannot be issued.
    pub receipt_signing_key: Option<String>,
    /// Historical public keys `(key_id, public_key)` kept so receipts signed
    /// before a key rotation remain verifiable (`RECEIPT_PUBLIC_KEYS`, formatted
    /// as `keyid:base64pubkey,keyid2:base64pubkey2`).
    pub receipt_historical_public_keys: Vec<(String, String)>,
    /// Stellar Anchor URL for SEP-24 deposits and withdrawals (e.g. "https://testanchor.stellar.org").
    pub stellar_anchor_url: String,
    /// Stellar Anchor home domain for SEP-10 authentication (e.g. "testanchor.stellar.org").
    pub stellar_anchor_home_domain: String,
    /// Withdrawal amount (in USDC minor units, 7 decimals) at or above which a
    /// withdrawal is flagged for manual review (`WITHDRAWAL_REVIEW_THRESHOLD_USDC`).
    pub withdrawal_review_threshold_minor: i128,
    /// Set `ENGIPAY_ENV=production` to enable production mode. In production
    /// the API refuses to start when any provider is still a fake.
    pub production_mode: bool,
    /// Shared bearer token that internal workers present on internal-only
    /// routes such as settling holds (`INTERNAL_API_TOKEN`). When unset those
    /// routes reject every request.
    pub internal_api_token: Option<String>,
    /// Which price source conversion quotes use (`PRICE_SOURCE`): `fake` or
    /// `live`. Defaults to `fake` for local development and tests; production
    /// mode requires `live`.
    pub price_source: PriceSourceMode,
    /// Maximum age of a price quote before it is considered stale
    /// (`PRICE_MAX_AGE_SECS`). Default: 60 seconds.
    pub price_max_age_secs: u64,
    /// Maximum relative disagreement between live sources, in basis points,
    /// before a quote is refused (`PRICE_MAX_DISAGREEMENT_BPS`). Default: 200
    /// (2%).
    pub price_max_disagreement_bps: u32,
    /// Enables on-chain Base swaps through a DEX aggregator
    /// (`BASE_SWAP_ENABLED`). Off by default.
    pub base_swap_enabled: bool,
    /// Base DEX aggregator API base URL (`BASE_AGGREGATOR_URL`).
    pub base_aggregator_url: Option<String>,
    /// Base DEX aggregator API key (`BASE_AGGREGATOR_API_KEY`).
    pub base_aggregator_api_key: Option<String>,
    /// Maximum slippage tolerated for a swap, in basis points
    /// (`BASE_SWAP_MAX_SLIPPAGE_BPS`). Default: 50 (0.5%).
    pub base_swap_max_slippage_bps: u32,
    /// Base network the swap module targets (`BASE_NETWORK`): `sepolia` or
    /// `mainnet`. Defaults to `sepolia`.
    pub base_network: BaseNetwork,
}

/// Selects the price source used for conversion quotes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PriceSourceMode {
    /// Deterministic fake prices, for tests and local development.
    Fake,
    /// Live prices aggregated from external sources.
    Live,
}

/// Base network targeted by the on-chain swap module.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BaseNetwork {
    Sepolia,
    Mainnet,
}

/// Default maximum price age: 60 seconds.
pub const DEFAULT_PRICE_MAX_AGE_SECS: u64 = 60;
/// Default maximum relative disagreement between sources: 200 bps (2%).
pub const DEFAULT_PRICE_MAX_DISAGREEMENT_BPS: u32 = 200;
/// Default maximum swap slippage: 50 bps (0.5%).
pub const DEFAULT_BASE_SWAP_MAX_SLIPPAGE_BPS: u32 = 50;
=======

/// Default withdrawal review threshold: 100 USDC, in minor units.
pub const DEFAULT_REVIEW_THRESHOLD_MINOR: i128 = 100 * 10_000_000;

#[derive(Debug, thiserror::Error)]
#[error("{name} is invalid: {reason}")]
pub struct ConfigError {
    name: &'static str,
    reason: String,
}

impl Config {
    /// Reads configuration from the environment. Secrets such as the database
    /// password arrive this way and are never written to the repository.
    pub fn from_env() -> Result<Self, ConfigError> {
        let db_max_connections = match env::var("DB_MAX_CONNECTIONS") {
            Ok(value) => value.parse().map_err(|_| ConfigError {
                name: "DB_MAX_CONNECTIONS",
                reason: format!("expected a whole number, got {value:?}"),
            })?,
            Err(_) => 10,
        };

        let tier_0_daily_limit_minor = match env::var("TIER_0_DAILY_LIMIT_MINOR") {
            Ok(value) => value.parse().map_err(|_| ConfigError {
                name: "TIER_0_DAILY_LIMIT_MINOR",
                reason: format!("expected a whole number, got {value:?}"),
            })?,
            Err(_) => 500 * 10_000_000, // Default: 500 USDC
        };

        let buy_kobo_per_usdc = match env::var("BUY_KOBO_PER_USDC") {
            Ok(value) if !value.trim().is_empty() => {
                Some(value.trim().parse().map_err(|_| ConfigError {
                    name: "BUY_KOBO_PER_USDC",
                    reason: format!("expected a whole number of kobo, got {value:?}"),
                })?)
            }
            _ => None,
        };

        let buy_fee_bps = match env::var("BUY_FEE_BPS") {
            Ok(value) if !value.trim().is_empty() => {
                Some(value.trim().parse().map_err(|_| ConfigError {
                    name: "BUY_FEE_BPS",
                    reason: format!("expected basis points (0-9999), got {value:?}"),
                })?)
            }
            _ => None,
        };

        let withdrawal_review_threshold_minor = match env::var("WITHDRAWAL_REVIEW_THRESHOLD_USDC") {
            Ok(value) if !value.trim().is_empty() => {
                let usdc: i128 = value.trim().parse().map_err(|_| ConfigError {
                    name: "WITHDRAWAL_REVIEW_THRESHOLD_USDC",
                    reason: format!("expected a whole number of USDC, got {value:?}"),
                })?;
                if usdc < 0 {
                    return Err(ConfigError {
                        name: "WITHDRAWAL_REVIEW_THRESHOLD_USDC",
                        reason: format!("must not be negative, got {value:?}"),
                    });
                }
                usdc.checked_mul(10_000_000).ok_or_else(|| ConfigError {
                    name: "WITHDRAWAL_REVIEW_THRESHOLD_USDC",
                    reason: format!("is too large to convert to minor units, got {value:?}"),
                })?
            }
            _ => DEFAULT_REVIEW_THRESHOLD_MINOR,
        };

        let production_mode = env::var("ENGIPAY_ENV")
            .is_ok_and(|v| v.trim().eq_ignore_ascii_case("production"));

        let price_source = match env::var("PRICE_SOURCE") {
            Ok(value) if !value.trim().is_empty() => match value.trim().to_ascii_lowercase().as_str() {
                "fake" => PriceSourceMode::Fake,
                "live" => PriceSourceMode::Live,
                other => {
                    return Err(ConfigError {
                        name: "PRICE_SOURCE",
                        reason: format!("expected `fake` or `live`, got {other:?}"),
                    })
                }
            },
            _ if production_mode => PriceSourceMode::Live,
            _ => PriceSourceMode::Fake,
        };
        if production_mode && price_source == PriceSourceMode::Fake {
            return Err(ConfigError {
                name: "PRICE_SOURCE",
                reason: "must be `live` in production mode".to_owned(),
            });
        }

        let price_max_age_secs = match env::var("PRICE_MAX_AGE_SECS") {
            Ok(value) if !value.trim().is_empty() => {
                let secs: u64 = value.trim().parse().map_err(|_| ConfigError {
                    name: "PRICE_MAX_AGE_SECS",
                    reason: format!("expected a whole number of seconds, got {value:?}"),
                })?;
                if secs == 0 {
                    return Err(ConfigError {
                        name: "PRICE_MAX_AGE_SECS",
                        reason: "must be greater than zero".to_owned(),
                    });
                }
                secs
            }
            _ => DEFAULT_PRICE_MAX_AGE_SECS,
        };

        let price_max_disagreement_bps = match env::var("PRICE_MAX_DISAGREEMENT_BPS") {
            Ok(value) if !value.trim().is_empty() => {
                let bps: u32 = value.trim().parse().map_err(|_| ConfigError {
                    name: "PRICE_MAX_DISAGREEMENT_BPS",
                    reason: format!("expected basis points (0-10000), got {value:?}"),
                })?;
                if bps > 10_000 {
                    return Err(ConfigError {
                        name: "PRICE_MAX_DISAGREEMENT_BPS",
                        reason: format!("must be at most 10000, got {value:?}"),
                    });
                }
                bps
            }
            _ => DEFAULT_PRICE_MAX_DISAGREEMENT_BPS,
        };

        let base_swap_enabled = env::var("BASE_SWAP_ENABLED")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));

        let base_aggregator_url = env::var("BASE_AGGREGATOR_URL")
            .ok()
            .filter(|url| !url.trim().is_empty())
            .map(|url| url.trim().to_owned());

        let base_aggregator_api_key = env::var("BASE_AGGREGATOR_API_KEY")
            .ok()
            .filter(|key| !key.trim().is_empty())
            .map(|key| key.trim().to_owned());

        let base_swap_max_slippage_bps = match env::var("BASE_SWAP_MAX_SLIPPAGE_BPS") {
            Ok(value) if !value.trim().is_empty() => {
                let bps: u32 = value.trim().parse().map_err(|_| ConfigError {
                    name: "BASE_SWAP_MAX_SLIPPAGE_BPS",
                    reason: format!("expected basis points (0-10000), got {value:?}"),
                })?;
                if bps > 10_000 {
                    return Err(ConfigError {
                        name: "BASE_SWAP_MAX_SLIPPAGE_BPS",
                        reason: format!("must be at most 10000, got {value:?}"),
                    });
                }
                bps
            }
            _ => DEFAULT_BASE_SWAP_MAX_SLIPPAGE_BPS,
        };

        let base_network = match env::var("BASE_NETWORK") {
            Ok(value) if !value.trim().is_empty() => {
                match value.trim().to_ascii_lowercase().as_str() {
                    "sepolia" | "base-sepolia" => BaseNetwork::Sepolia,
                    "mainnet" | "base" => BaseNetwork::Mainnet,
                    other => {
                        return Err(ConfigError {
                            name: "BASE_NETWORK",
                            reason: format!("expected `sepolia` or `mainnet`, got {other:?}"),
                        })
                    }
                }
            }
            _ => BaseNetwork::Sepolia,
        };

        if base_swap_enabled && base_aggregator_url.is_none() {
            return Err(ConfigError {
                name: "BASE_AGGREGATOR_URL",
                reason: "must be set when BASE_SWAP_ENABLED is enabled".to_owned(),
            });
        }

        let receipt_signing_key_id = match env::var("RECEIPT_SIGNING_KEY_ID") {
            Ok(value) if !value.trim().is_empty() => value.trim().to_owned(),
            _ => "receipt-key-1".to_owned(),
        };

        let receipt_signing_key = env::var("RECEIPT_SIGNING_KEY")
            .ok()
            .filter(|key| !key.trim().is_empty())
            .map(|key| key.trim().to_owned());

        let receipt_historical_public_keys = match env::var("RECEIPT_PUBLIC_KEYS") {
            Ok(value) if !value.trim().is_empty() => value
                .split(',')
                .map(|entry| entry.trim())
                .filter(|entry| !entry.is_empty())
                .map(|entry| {
                    let (key_id, public_key) =
                        entry.split_once(':').ok_or_else(|| ConfigError {
                            name: "RECEIPT_PUBLIC_KEYS",
                            reason: format!("expected `keyid:base64pubkey` entries, got {entry:?}"),
                        })?;
                    let key_id = key_id.trim();
                    let public_key = public_key.trim();
                    if key_id.is_empty() || public_key.is_empty() {
                        return Err(ConfigError {
                            name: "RECEIPT_PUBLIC_KEYS",
                            reason: format!(
                                "expected non-empty `keyid:base64pubkey` entries, got {entry:?}"
                            ),
                        });
                    }
                    Ok((key_id.to_owned(), public_key.to_owned()))
                })
                .collect::<Result<Vec<_>, ConfigError>>()?,
            _ => Vec::new(),
        };

        Ok(Self {
            bind_addr: env::var("BIND_ADDR").unwrap_or_else(|_| "0.0.0.0:8080".to_owned()),
            database_url: env::var("DATABASE_URL")
                .ok()
                .filter(|url| !url.trim().is_empty()),
            replica_database_url: env::var("REPLICA_DATABASE_URL")
                .ok()
                .filter(|url| !url.trim().is_empty()),
            db_max_connections,
            allowed_origins: env::var("ALLOWED_ORIGINS")
                .unwrap_or_else(|_| "http://localhost:3000".to_owned())
                .split(',')
                .map(|origin| origin.trim().to_owned())
                .filter(|origin| !origin.is_empty())
                .collect(),
            json_logs: env::var("LOG_FORMAT")
                .is_ok_and(|format| format.eq_ignore_ascii_case("json")),
            stellar_server_secret: env::var("STELLAR_SERVER_SECRET").ok(),
            jwt_secret: env::var("JWT_SECRET").map_err(|_| ConfigError {
                name: "JWT_SECRET",
                reason: "must be set to a random secret used to sign session tokens".to_owned(),
            })?,
            stellar_custody_account: env::var("STELLAR_CUSTODY_ACCOUNT")
                .ok()
                .filter(|s| !s.trim().is_empty()),
            base_custody_address: env::var("BASE_CUSTODY_ADDRESS")
                .ok()
                .filter(|s| !s.trim().is_empty()),
            bitcoin_custody_address: env::var("BITCOIN_CUSTODY_ADDRESS")
                .ok()
                .filter(|s| !s.trim().is_empty()),
            tier_0_daily_limit_minor,
            buy_kobo_per_usdc,
            buy_fee_bps,
            receipt_signing_key_id,
            receipt_signing_key,
            receipt_historical_public_keys,
            stellar_anchor_url: env::var("STELLAR_ANCHOR_URL")
                .unwrap_or_else(|_| "https://testanchor.stellar.org".to_owned()),
            stellar_anchor_home_domain: env::var("STELLAR_ANCHOR_HOME_DOMAIN")
                .unwrap_or_else(|_| "testanchor.stellar.org".to_owned()),
            withdrawal_review_threshold_minor,
            production_mode,
            internal_api_token: env::var("INTERNAL_API_TOKEN")
                .ok()
                .filter(|token| !token.trim().is_empty())
                .map(|token| token.trim().to_owned()),
            price_source,
            price_max_age_secs,
            price_max_disagreement_bps,
            base_swap_enabled,
            base_aggregator_url,
            base_aggregator_api_key,
            base_swap_max_slippage_bps,
            base_network,
        })
    }

    /// A configuration for tests: no database, the local web origin.
    pub fn for_tests() -> Self {
        Self {
            bind_addr: "127.0.0.1:0".to_owned(),
            database_url: None,
            replica_database_url: None,
            db_max_connections: 1,
            allowed_origins: vec!["http://localhost:3000".to_owned()],
            json_logs: false,
            stellar_server_secret: None,
            jwt_secret: "test-secret-do-not-use-in-production".to_owned(),
            stellar_custody_account: None,
            base_custody_address: None,
            bitcoin_custody_address: None,
            tier_0_daily_limit_minor: 500 * 10_000_000,
            buy_kobo_per_usdc: None,
            buy_fee_bps: None,
            receipt_signing_key_id: "test-receipt-key".to_owned(),
            // Deterministic Ed25519 test keypair (seed of 32 zero bytes) so
            // tests can both sign and verify receipts. Never use in production.
            receipt_signing_key: Some("nWGxne/9WmC6hEr0kuwsxERJxWl7MmkZcDusAxyuf2A=".to_owned()),
            receipt_historical_public_keys: vec![(
                "test-receipt-key".to_owned(),
                "11qYAYKxCrfVS/7TyWQHOg7hcvPapiMlrwIaaPcHURo=".to_owned(),
            )],
            stellar_anchor_url: "https://testanchor.stellar.org".to_owned(),
            stellar_anchor_home_domain: "testanchor.stellar.org".to_owned(),
            withdrawal_review_threshold_minor: DEFAULT_REVIEW_THRESHOLD_MINOR,
            production_mode: false,
            internal_api_token: Some("test-internal-token-do-not-use-in-production".to_owned()),
            price_source: PriceSourceMode::Fake,
            price_max_age_secs: DEFAULT_PRICE_MAX_AGE_SECS,
            price_max_disagreement_bps: DEFAULT_PRICE_MAX_DISAGREEMENT_BPS,
            base_swap_enabled: false,
            base_aggregator_url: None,
            base_aggregator_api_key: None,
            base_swap_max_slippage_bps: DEFAULT_BASE_SWAP_MAX_SLIPPAGE_BPS,
            base_network: BaseNetwork::Sepolia,
        }
    }
}
