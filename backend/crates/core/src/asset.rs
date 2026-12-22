use std::collections::HashMap;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

/// A chain-specific deployment of an asset (contract address or Stellar issuer).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AssetChain {
    pub chain: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contract: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issuer: Option<String>,
}

/// A row from the `assets` registry table.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AssetRecord {
    pub code: String,
    pub decimals: i16,
    pub chains: Vec<AssetChain>,
    pub enabled: bool,
}

/// Cached registry of assets loaded from the database at start-up.
#[derive(Debug, Default, Clone)]
pub struct AssetRegistry {
    assets: HashMap<String, AssetRecord>,
}

static REGISTRY: OnceLock<AssetRegistry> = OnceLock::new();

impl AssetRegistry {
    pub fn new(records: Vec<AssetRecord>) -> Self {
        let assets = records
            .into_iter()
            .map(|r| (r.code.clone(), r))
            .collect();
        Self { assets }
    }

    /// Load the registry from the database at start-up.
    pub async fn load(pool: &sqlx::PgPool) -> Result<Self, sqlx::Error> {
        let rows: Vec<(String, i16, serde_json::Value, bool)> = sqlx::query_as(
            "SELECT code, decimals, chains, enabled FROM assets ORDER BY code",
        )
        .fetch_all(pool)
        .await?;

        let records = rows
            .into_iter()
            .map(|(code, decimals, chains, enabled)| AssetRecord {
                code,
                decimals,
                chains: serde_json::from_value(chains).unwrap_or_default(),
                enabled,
            })
            .collect();

        Ok(Self::new(records))
    }

    /// Install the loaded registry as the process-wide cache.
    pub fn install(self) {
        let _ = REGISTRY.set(self);
    }

    /// Access the process-wide registry, if loaded.
    pub fn global() -> Option<&'static AssetRegistry> {
        REGISTRY.get()
    }

    pub fn get(&self, code: &str) -> Option<&AssetRecord> {
        self.assets.get(code)
    }

    pub fn contains(&self, code: &str) -> bool {
        self.assets.contains_key(code)
    }

    pub fn is_enabled(&self, code: &str) -> bool {
        self.assets.get(code).map(|a| a.enabled).unwrap_or(false)
    }

    pub fn decimals(&self, code: &str) -> Option<i16> {
        self.assets.get(code).map(|a| a.decimals)
    }

    /// Validate that an asset code exists and is enabled.
    pub fn validate_asset(&self, code: &str) -> Result<&AssetRecord, String> {
        match self.assets.get(code) {
            Some(a) if a.enabled => Ok(a),
            Some(_) => Err(format!("asset {code} is disabled")),
            None => Err(format!("unknown asset {code}")),
        }
    }

    /// Validate that an asset is supported on the given chain.
    pub fn validate_chain(&self, code: &str, chain: &str) -> Result<&AssetChain, String> {
        let asset = self.validate_asset(code)?;
        asset
            .chains
            .iter()
            .find(|c| c.chain.eq_ignore_ascii_case(chain))
            .ok_or_else(|| format!("asset {code} is not supported on chain {chain}"))
    }

    /// Validate an amount against the asset's decimals (non-negative, within precision).
    pub fn validate_amount(&self, code: &str, amount: i64) -> Result<(), String> {
        let asset = self.validate_asset(code)?;
        if amount < 0 {
            return Err(format!("amount for {code} must be non-negative"));
        }
        let max = 10i64.checked_pow(asset.decimals as u32).unwrap_or(i64::MAX);
        if amount >= max {
            return Err(format!("amount for {code} exceeds supported precision"));
        }
        Ok(())
    }

    pub fn all(&self) -> impl Iterator<Item = &AssetRecord> {
        self.assets.values()
    }

    pub fn enabled_assets(&self) -> Vec<&AssetRecord> {
        let mut list: Vec<&AssetRecord> = self.assets.values().filter(|a| a.enabled).collect();
        list.sort_by(|a, b| a.code.cmp(&b.code));
        list
    }
}

/// Backwards-compatible asset codes previously hard-coded in the enum.
pub const ETH: &str = "ETH";
pub const USDC: &str = "USDC";
pub const BTC: &str = "BTC";
pub const XLM: &str = "XLM";
