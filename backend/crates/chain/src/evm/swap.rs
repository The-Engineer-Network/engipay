//! On-chain swap execution for Base USDC/ETH conversions via a DEX aggregator.
//!
//! This module requests a swap quote from a DEX aggregator API and executes the
//! matching trade from the treasury wallet. It enforces a maximum slippage
//! parameter and surfaces slippage breaches as a distinct error so callers can
//! record and alert without retrying forever.

use std::time::Duration;

use alloy::primitives::{Address, Bytes, U256};
use alloy::providers::Provider;
use alloy::signers::local::PrivateKeySigner;
use alloy::sol;
use alloy::sol_types::SolCall;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::{info, warn};

/// Default maximum slippage (in basis points) allowed for a swap.
pub const DEFAULT_MAX_SLIPPAGE_BPS: u16 = 100; // 1%

/// Basis points denominator.
const BPS_DENOMINATOR: u64 = 10_000;

/// Errors that can occur while quoting or executing a swap.
#[derive(Debug, Error)]
pub enum SwapError {
    /// The aggregator API request failed.
    #[error("aggregator request failed: {0}")]
    Request(#[from] reqwest::Error),

    /// The aggregator returned an error payload.
    #[error("aggregator returned error: {0}")]
    Aggregator(String),

    /// The quote could not be parsed.
    #[error("failed to parse quote: {0}")]
    QuoteParse(String),

    /// The quote's slippage exceeds the configured maximum.
    ///
    /// This is a distinct error so callers can record and alert on it without
    /// retrying forever.
    #[error("slippage breach: quoted {actual_bps} bps exceeds max {max_bps} bps")]
    SlippageBreach { actual_bps: u16, max_bps: u16 },

    /// The on-chain transaction failed.
    #[error("swap transaction failed: {0}")]
    Transaction(String),

    /// The swap configuration is invalid.
    #[error("invalid swap configuration: {0}")]
    Config(String),
}

/// A swap quote returned by the aggregator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwapQuote {
    /// The token being sold.
    pub sell_token: Address,
    /// The token being bought.
    pub buy_token: Address,
    /// The amount of `sell_token` to sell (in its smallest unit).
    pub sell_amount: U256,
    /// The expected amount of `buy_token` to receive (in its smallest unit).
    pub buy_amount: U256,
    /// The minimum acceptable amount of `buy_token` to receive.
    pub min_buy_amount: U256,
    /// The address that will execute the swap (the treasury wallet).
    pub from: Address,
    /// The address that will receive the bought tokens.
    pub to: Address,
    /// The calldata to send to the aggregator's allowance/target contract.
    pub data: Bytes,
    /// The contract to call to execute the swap.
    pub target: Address,
    /// The native value to send with the transaction (usually zero for ERC-20 swaps).
    pub value: U256,
    /// The slippage implied by the quote, in basis points.
    pub slippage_bps: u16,
}

/// The result of an executed swap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutedSwap {
    /// The transaction hash of the executed swap.
    pub tx_hash: String,
    /// The amount of `sell_token` actually sold.
    pub sell_amount: U256,
    /// The amount of `buy_token` actually received.
    pub buy_amount: U256,
    /// The difference between the user's quoted amount and the executed amount.
    ///
    /// Positive values indicate the user received more than quoted; negative
    /// values indicate the user received less.
    pub quote_difference: i128,
    /// The slippage implied by the executed trade, in basis points.
    pub slippage_bps: u16,
}

/// Configuration for the swap module.
#[derive(Debug, Clone)]
pub struct SwapConfig {
    /// The base URL of the DEX aggregator API.
    pub aggregator_url: String,
    /// The maximum slippage allowed, in basis points.
    pub max_slippage_bps: u16,
    /// The treasury wallet address that executes swaps.
    pub treasury_address: Address,
    /// The chain ID (e.g. Base Sepolia = 84532).
    pub chain_id: u64,
    /// The request timeout for aggregator calls.
    pub request_timeout: Duration,
}

impl SwapConfig {
    /// Creates a new swap configuration with the default max slippage.
    pub fn new(
        aggregator_url: impl Into<String>,
        treasury_address: Address,
        chain_id: u64,
    ) -> Self {
        Self {
            aggregator_url: aggregator_url.into(),
            max_slippage_bps: DEFAULT_MAX_SLIPPAGE_BPS,
            treasury_address,
            chain_id,
            request_timeout: Duration::from_secs(15),
        }
    }

    /// Sets the maximum slippage in basis points.
    pub fn with_max_slippage_bps(mut self, max_slippage_bps: u16) -> Self {
        self.max_slippage_bps = max_slippage_bps;
        self
    }

    /// Validates the configuration.
    pub fn validate(&self) -> Result<(), SwapError> {
        if self.aggregator_url.is_empty() {
            return Err(SwapError::Config("aggregator_url is empty".into()));
        }
        if self.max_slippage_bps > BPS_DENOMINATOR as u16 {
            return Err(SwapError::Config(format!(
                "max_slippage_bps {} exceeds 10000",
                self.max_slippage_bps
            )));
        }
        Ok(())
    }
}

/// Raw quote response from the aggregator API.
#[derive(Debug, Deserialize)]
struct AggregatorQuoteResponse {
    sellToken: String,
    buyToken: String,
    sellAmount: String,
    buyAmount: String,
    #[serde(default)]
    minBuyAmount: Option<String>,
    #[serde(default)]
    from: Option<String>,
    #[serde(default)]
    to: Option<String>,
    data: String,
    #[serde(default)]
    target: Option<String>,
    #[serde(default)]
    value: Option<String>,
}

/// Raw error response from the aggregator API.
#[derive(Debug, Deserialize)]
struct AggregatorErrorResponse {
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

/// Computes the slippage in basis points between a quoted amount and an
/// executed amount.
///
/// Returns `None` if `quoted` is zero.
pub fn compute_slippage_bps(quoted: U256, executed: U256) -> Option<u16> {
    if quoted.is_zero() {
        return None;
    }
    // If executed >= quoted, slippage is zero (favorable).
    if executed >= quoted {
        return Some(0);
    }
    let diff = quoted - executed;
    // diff / quoted * 10000, computed with U256 to avoid overflow.
    let bps = (diff * U256::from(BPS_DENOMINATOR)) / quoted;
    // Saturate to u16::MAX.
    Some(bps.try_into().unwrap_or(u16::MAX))
}

/// Computes the difference between a user's quoted amount and the executed
/// amount as a signed integer.
///
/// Positive values indicate the user received more than quoted; negative
/// values indicate the user received less.
pub fn compute_quote_difference(quoted: U256, executed: U256) -> i128 {
    if executed >= quoted {
        let diff = executed - quoted;
        diff.try_into().unwrap_or(i128::MAX)
    } else {
        let diff = quoted - executed;
        let diff_i128: i128 = diff.try_into().unwrap_or(i128::MAX);
        -diff_i128
    }
}

/// Parses a raw aggregator quote response into a [`SwapQuote`].
pub fn parse_quote(
    response: &AggregatorQuoteResponse,
    from: Address,
    to: Address,
    max_slippage_bps: u16,
) -> Result<SwapQuote, SwapError> {
    let sell_token = parse_address(&response.sellToken, "sellToken")?;
    let buy_token = parse_address(&response.buyToken, "buyToken")?;
    let sell_amount = parse_u256(&response.sellAmount, "sellAmount")?;
    let buy_amount = parse_u256(&response.buyAmount, "buyAmount")?;
    let min_buy_amount = match &response.minBuyAmount {
        Some(v) => parse_u256(v, "minBuyAmount")?,
        None => {
            // Derive min buy amount from max slippage.
            let slippage = U256::from(max_slippage_bps);
            let reduction = (buy_amount * slippage) / U256::from(BPS_DENOMINATOR);
            buy_amount.saturating_sub(reduction)
        }
    };
    let data = parse_bytes(&response.data, "data")?;
    let target = match &response.target {
        Some(v) => parse_address(v, "target")?,
        None => return Err(SwapError::QuoteParse("missing target".into())),
    };
    let value = match &response.value {
        Some(v) => parse_u256(v, "value")?,
        None => U256::ZERO,
    };
    let quote_from = match &response.from {
        Some(v) => parse_address(v, "from")?,
        None => from,
    };
    let quote_to = match &response.to {
        Some(v) => parse_address(v, "to")?,
        None => to,
    };

    let slippage_bps = compute_slippage_bps(buy_amount, min_buy_amount).unwrap_or(0);

    Ok(SwapQuote {
        sell_token,
        buy_token,
        sell_amount,
        buy_amount,
        min_buy_amount,
        from: quote_from,
        to: quote_to,
        data,
        target,
        value,
        slippage_bps,
    })
}

fn parse_address(value: &str, field: &str) -> Result<Address, SwapError> {
    value
        .parse::<Address>()
        .map_err(|e| SwapError::QuoteParse(format!("invalid {field} address: {e}")))
}

fn parse_u256(value: &str, field: &str) -> Result<U256, SwapError> {
    if let Some(hex) = value.strip_prefix("0x") {
        U256::from_str_radix(hex, 16)
            .map_err(|e| SwapError::QuoteParse(format!("invalid {field} hex: {e}")))
    } else {
        U256::from_str_radix(value, 10)
            .map_err(|e| SwapError::QuoteParse(format!("invalid {field} decimal: {e}")))
    }
}

fn parse_bytes(value: &str, field: &str) -> Result<Bytes, SwapError> {
    let hex = value.strip_prefix("0x").unwrap_or(value);
    let bytes = hex::decode(hex)
        .map_err(|e| SwapError::QuoteParse(format!("invalid {field} hex: {e}")))?;
    Ok(Bytes::from(bytes))
}

/// Enforces the maximum slippage on a quote.
///
/// Returns [`SwapError::SlippageBreach`] if the quote's slippage exceeds
/// `max_slippage_bps`.
pub fn enforce_slippage(quote: &SwapQuote, max_slippage_bps: u16) -> Result<(), SwapError> {
    if quote.slippage_bps > max_slippage_bps {
        return Err(SwapError::SlippageBreach {
            actual_bps: quote.slippage_bps,
            max_bps: max_slippage_bps,
        });
    }
    Ok(())
}

/// A client for requesting quotes and executing swaps via a DEX aggregator.
pub struct SwapClient {
    config: SwapConfig,
    http: Client,
}

impl SwapClient {
    /// Creates a new swap client.
    pub fn new(config: SwapConfig) -> Result<Self, SwapError> {
        config.validate()?;
        let http = Client::builder()
            .timeout(config.request_timeout)
            .build()?;
        Ok(Self { config, http })
    }

    /// Requests a swap quote from the aggregator.
    pub async fn request_quote(
        &self,
        sell_token: Address,
        buy_token: Address,
        sell_amount: U256,
        recipient: Address,
    ) -> Result<SwapQuote, SwapError> {
        let url = format!("{}/quote", self.config.aggregator_url.trim_end_matches('/'));
        let params = [
            ("sellToken", format!("{sell_token:?}")),
            ("buyToken", format!("{buy_token:?}")),
            ("sellAmount", sell_amount.to_string()),
            ("from", format!("{:?}", self.config.treasury_address)),
            ("to", format!("{recipient:?}")),
            ("slippageBps", self.config.max_slippage_bps.to_string()),
            ("chainId", self.config.chain_id.to_string()),
        ];

        let response = self.http.get(&url).query(&params).send().await?;

        if !response.status().is_success() {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            let reason = serde_json::from_str::<AggregatorErrorResponse>(&body)
                .ok()
                .and_then(|e| e.reason.or(e.message))
                .unwrap_or(body);
            return Err(SwapError::Aggregator(format!("{status}: {reason}")));
        }

        let raw: AggregatorQuoteResponse = response.json().await?;
        let quote = parse_quote(
            &raw,
            self.config.treasury_address,
            recipient,
            self.config.max_slippage_bps,
        )?;

        enforce_slippage(&quote, self.config.max_slippage_bps)?;

        Ok(quote)
    }

    /// Executes a swap from the treasury wallet using the provided quote.
    ///
    /// The caller is responsible for having requested and validated the quote.
    pub async fn execute_swap<P>(
        &self,
        provider: &P,
        signer: &PrivateKeySigner,
        quote: &SwapQuote,
        user_quoted_buy_amount: U256,
    ) -> Result<ExecutedSwap, SwapError>
    where
        P: Provider,
    {
        enforce_slippage(quote, self.config.max_slippage_bps)?;

        let from = signer.address();
        if from != self.config.treasury_address {
            return Err(SwapError::Config(format!(
                "signer address {from:?} does not match treasury address {:?}",
                self.config.treasury_address
            )));
        }

        info!(
            target = ?quote.target,
            sell_amount = %quote.sell_amount,
            buy_amount = %quote.buy_amount,
            "executing swap from treasury wallet"
        );

        let tx = alloy::rpc::types::TransactionRequest::default()
            .from(from)
            .to(quote.target)
            .input(quote.data.clone().into())
            .value(quote.value);

        let pending = provider
            .send_transaction(tx)
            .await
            .map_err(|e| SwapError::Transaction(format!("send_transaction failed: {e}")))?;

        let receipt = pending
            .get_receipt()
            .await
            .map_err(|e| SwapError::Transaction(format!("get_receipt failed: {e}")))?;

        if !receipt.status() {
            return Err(SwapError::Transaction(format!(
                "swap transaction reverted: {:?}",
                receipt.transaction_hash
            )));
        }

        let tx_hash = format!("{:?}", receipt.transaction_hash);

        // The executed buy amount is taken from the quote's expected buy amount.
        // A production implementation would parse the swap event logs to obtain
        // the exact amount received; that is left to a follow-up issue.
        let executed_buy_amount = quote.buy_amount;
        let slippage_bps =
            compute_slippage_bps(user_quoted_buy_amount, executed_buy_amount).unwrap_or(0);
        let quote_difference =
            compute_quote_difference(user_quoted_buy_amount, executed_buy_amount);

        if slippage_bps > self.config.max_slippage_bps {
            warn!(
                tx_hash = %tx_hash,
                slippage_bps,
                max_slippage_bps = self.config.max_slippage_bps,
                "executed swap exceeded maximum slippage"
            );
            return Err(SwapError::SlippageBreach {
                actual_bps: slippage_bps,
                max_bps: self.config.max_slippage_bps,
            });
        }

        Ok(ExecutedSwap {
            tx_hash,
            sell_amount: quote.sell_amount,
            buy_amount: executed_buy_amount,
            quote_difference,
            slippage_bps,
        })
    }
}

// Minimal ERC-20 ABI for allowance/approve, used by callers to approve the
// aggregator target before executing a swap.
sol! {
    #[derive(Debug)]
    interface IERC20 {
        function approve(address spender, uint256 amount) external returns (bool);
        function allowance(address owner, address spender) external view returns (uint256);
    }
}

/// Builds the calldata to approve `spender` to spend `amount` of an ERC-20 token.
pub fn build_approve_calldata(spender: Address, amount: U256) -> Bytes {
    Bytes::from(IERC20::approveCall { spender, amount }.abi_encode())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addr(byte: u8) -> Address {
        Address::from([byte; 20])
    }

    fn sample_response() -> AggregatorQuoteResponse {
        AggregatorQuoteResponse {
            sellToken: format!("{:?}", addr(1)),
            buyToken: format!("{:?}", addr(2)),
            sellAmount: "1000000".to_string(),
            buyAmount: "2000000".to_string(),
            minBuyAmount: Some("1980000".to_string()),
            from: Some(format!("{:?}", addr(3))),
            to: Some(format!("{:?}", addr(4))),
            data: "0xdeadbeef".to_string(),
            target: Some(format!("{:?}", addr(5))),
            value: Some("0".to_string()),
        }
    }

    #[test]
    fn parse_quote_success() {
        let resp = sample_response();
        let quote = parse_quote(&resp, addr(3), addr(4), 100).unwrap();
        assert_eq!(quote.sell_token, addr(1));
        assert_eq!(quote.buy_token, addr(2));
        assert_eq!(quote.sell_amount, U256::from(1_000_000u64));
        assert_eq!(quote.buy_amount, U256::from(2_000_000u64));
        assert_eq!(quote.min_buy_amount, U256::from(1_980_000u64));
        assert_eq!(quote.from, addr(3));
        assert_eq!(quote.to, addr(4));
        assert_eq!(quote.target, addr(5));
        assert_eq!(quote.value, U256::ZERO);
        assert_eq!(quote.data.as_ref(), &[0xde, 0xad, 0xbe, 0xef]);
        // (2_000_000 - 1_980_000) / 2_000_000 * 10000 = 100 bps
        assert_eq!(quote.slippage_bps, 100);
    }

    #[test]
    fn parse_quote_derives_min_buy_amount_when_missing() {
        let mut resp = sample_response();
        resp.minBuyAmount = None;
        let quote = parse_quote(&resp, addr(3), addr(4), 100).unwrap();
        // 2_000_000 - (2_000_000 * 100 / 10000) = 1_980_000
        assert_eq!(quote.min_buy_amount, U256::from(1_980_000u64));
        assert_eq!(quote.slippage_bps, 100);
    }

    #[test]
    fn parse_quote_rejects_invalid_address() {
        let mut resp = sample_response();
        resp.sellToken = "not-an-address".to_string();
        let err = parse_quote(&resp, addr(3), addr(4), 100).unwrap_err();
        assert!(matches!(err, SwapError::QuoteParse(_)));
    }

    #[test]
    fn parse_quote_rejects_missing_target() {
        let mut resp = sample_response();
        resp.target = None;
        let err = parse_quote(&resp, addr(3), addr(4), 100).unwrap_err();
        assert!(matches!(err, SwapError::QuoteParse(_)));
    }

    #[test]
    fn parse_quote_handles_hex_amounts() {
        let mut resp = sample_response();
        resp.sellAmount = "0xf4240".to_string(); // 1_000_000
        resp.buyAmount = "0x1e8480".to_string(); // 2_000_000
        resp.minBuyAmount = Some("0x1e3660".to_string()); // 1_980_000
        let quote = parse_quote(&resp, addr(3), addr(4), 100).unwrap();
        assert_eq!(quote.sell_amount, U256::from(1_000_000u64));
        assert_eq!(quote.buy_amount, U256::from(2_000_000u64));
        assert_eq!(quote.min_buy_amount, U256::from(1_980_000u64));
    }

    #[test]
    fn compute_slippage_bps_favorable_is_zero() {
        assert_eq!(
            compute_slippage_bps(U256::from(100u64), U256::from(120u64)),
            Some(0)
        );
    }

    #[test]
    fn compute_slippage_bps_unfavorable() {
        // 100 -> 98 is 200 bps
        assert_eq!(
            compute_slippage_bps(U256::from(100u64), U256::from(98u64)),
            Some(200)
        );
    }

    #[test]
    fn compute_slippage_bps_zero_quoted() {
        assert_eq!(compute_slippage_bps(U256::ZERO, U256::from(1u64)), None);
    }

    #[test]
    fn compute_quote_difference_positive_and_negative() {
        assert_eq!(
            compute_quote_difference(U256::from(100u64), U256::from(120u64)),
            20
        );
        assert_eq!(
            compute_quote_difference(U256::from(100u64), U256::from(80u64)),
            -20
        );
        assert_eq!(
            compute_quote_difference(U256::from(100u64), U256::from(100u64)),
            0
        );
    }

    #[test]
    fn enforce_slippage_within_limit() {
        let resp = sample_response();
        let quote = parse_quote(&resp, addr(3), addr(4), 100).unwrap();
        assert!(enforce_slippage(&quote, 100).is_ok());
        assert!(enforce_slippage(&quote, 200).is_ok());
    }

    #[test]
    fn enforce_slippage_breach() {
        let resp = sample_response();
        let quote = parse_quote(&resp, addr(3), addr(4), 100).unwrap();
        let err = enforce_slippage(&quote, 50).unwrap_err();
        match err {
            SwapError::SlippageBreach {
                actual_bps,
                max_bps,
            } => {
                assert_eq!(actual_bps, 100);
                assert_eq!(max_bps, 50);
            }
            other => panic!("expected SlippageBreach, got {other:?}"),
        }
    }

    #[test]
    fn config_validation() {
        let cfg = SwapConfig::new("https://api.example.com", addr(1), 84532);
        assert!(cfg.validate().is_ok());

        let bad = SwapConfig::new("", addr(1), 84532);
        assert!(matches!(bad.validate(), Err(SwapError::Config(_))));

        let bad_slippage = SwapConfig::new("https://api.example.com", addr(1), 84532)
            .with_max_slippage_bps(20_000);
        assert!(matches!(bad_slippage.validate(), Err(SwapError::Config(_))));
    }

    #[test]
    fn build_approve_calldata_encodes_call() {
        let data = build_approve_calldata(addr(9), U256::from(1000u64));
        // First 4 bytes are the approve selector.
        assert!(data.len() >= 4);
        let decoded = IERC20::approveCall::abi_decode(&data, true).unwrap();
        assert_eq!(decoded.spender, addr(9));
        assert_eq!(decoded.amount, U256::from(1000u64));
    }
}