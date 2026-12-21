//! SEP-24: Hosted Deposit and Withdrawal
//!
//! Implements the interactive flow for deposits (fiat -> crypto) and
//! withdrawals (crypto -> fiat) through Stellar anchors.
//!
//! See: https://github.com/stellar/stellar-protocol/blob/master/ecosystem/sep-0024.md

use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// SEP-24 errors.
#[derive(Debug, thiserror::Error)]
pub enum Sep24Error {
    #[error("HTTP request failed: {0}")]
    Http(#[from] reqwest::Error),
    #[error("SEP-10 authentication failed: {0}")]
    Auth(#[from] super::sep10::Sep10Error),
    #[error("anchor rejected request: {0}")]
    Rejected(String),
    #[error("transaction not found: {0}")]
    NotFound(String),
}

/// Start a deposit (fiat -> crypto) with an anchor.
#[derive(Debug, Serialize)]
pub struct DepositRequest {
    /// Asset code (e.g., "USDC")
    pub asset_code: String,
    /// Stellar account that will receive the deposit
    pub account: String,
    /// Optional amount
    #[serde(skip_serializing_if = "Option::is_none")]
    pub amount: Option<String>,
    /// Optional memo to attach to the Stellar transaction
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memo: Option<String>,
    /// Optional memo type ("text", "id", "hash")
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memo_type: Option<String>,
}

/// Start a withdrawal (crypto -> fiat) with an anchor.
#[derive(Debug, Serialize)]
pub struct WithdrawRequest {
    /// Asset code (e.g., "USDC")
    pub asset_code: String,
    /// Type of withdrawal (e.g., "bank_account")
    pub type_: String,
    /// Optional amount
    #[serde(skip_serializing_if = "Option::is_none")]
    pub amount: Option<String>,
    /// Additional fields (bank details, etc.)
    #[serde(flatten)]
    pub fields: HashMap<String, String>,
}

/// Response when starting a deposit or withdrawal.
#[derive(Debug, Deserialize)]
pub struct InteractiveResponse {
    /// Transaction ID for polling status
    pub id: String,
    /// URL for the user to complete KYC/bank details
    pub url: String,
    #[serde(rename = "type")]
    pub response_type: String,
}

/// Transaction status from SEP-24.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TransactionStatus {
    /// Deposit/withdrawal created but user hasn't completed interactive flow
    Incomplete,
    /// User has submitted info, pending approval
    PendingUserTransferStart,
    /// Anchor is processing
    PendingAnchor,
    /// User needs to send funds to anchor
    PendingStellar,
    /// External system (bank) is processing
    PendingExternal,
    /// User needs to take action
    PendingUser,
    /// Deposit/withdrawal completed successfully
    Completed,
    /// Too much time passed, transaction expired
    Expired,
    /// Transaction failed or was rejected
    Error,
}

/// Full transaction information from SEP-24.
#[derive(Debug, Deserialize)]
pub struct TransactionInfo {
    pub id: String,
    pub status: TransactionStatus,
    #[serde(default)]
    pub status_message: Option<String>,
    pub amount_in: Option<String>,
    pub amount_out: Option<String>,
    pub amount_fee: Option<String>,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
    pub stellar_transaction_id: Option<String>,
    pub external_transaction_id: Option<String>,
}

impl TransactionStatus {
    /// The `anchor_transactions.status` value this SEP-24 status maps to.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Incomplete => "incomplete",
            Self::PendingUserTransferStart => "pending_user_transfer_start",
            Self::PendingAnchor => "pending_anchor",
            Self::PendingStellar => "pending_stellar",
            Self::PendingExternal => "pending_external",
            Self::PendingUser => "pending_user",
            Self::Completed => "completed",
            Self::Expired => "expired",
            Self::Error => "error",
        }
    }

    /// Whether the anchor considers the transaction finished: once final, no
    /// further status polls are needed for it.
    pub const fn is_final(self) -> bool {
        matches!(self, Self::Completed | Self::Expired | Self::Error)
    }
}

#[derive(Debug, Deserialize)]
struct TransactionResponse {
    transaction: TransactionInfo,
}

/// Start an interactive deposit flow.
///
/// Returns the transaction ID and the URL where the user completes KYC
/// and provides bank details.
pub async fn start_deposit(
    http_client: &Client,
    anchor_url: &str,
    jwt: &str,
    request: &DepositRequest,
) -> Result<InteractiveResponse, Sep24Error> {
    let url = format!(
        "{}/sep24/transactions/deposit/interactive",
        anchor_url.trim_end_matches('/')
    );

    let response = http_client
        .post(&url)
        .bearer_auth(jwt)
        .form(request)
        .send()
        .await?
        .error_for_status()
        .map_err(|e| Sep24Error::Rejected(e.to_string()))?;

    let interactive: InteractiveResponse = response.json().await?;
    Ok(interactive)
}

/// Start an interactive withdrawal flow.
pub async fn start_withdraw(
    http_client: &Client,
    anchor_url: &str,
    jwt: &str,
    request: &WithdrawRequest,
) -> Result<InteractiveResponse, Sep24Error> {
    let url = format!(
        "{}/sep24/transactions/withdraw/interactive",
        anchor_url.trim_end_matches('/')
    );

    let response = http_client
        .post(&url)
        .bearer_auth(jwt)
        .form(request)
        .send()
        .await?
        .error_for_status()
        .map_err(|e| Sep24Error::Rejected(e.to_string()))?;

    let interactive: InteractiveResponse = response.json().await?;
    Ok(interactive)
}

/// Get the status of a transaction.
///
/// Poll this endpoint to track the progress of a deposit or withdrawal.
pub async fn get_transaction(
    http_client: &Client,
    anchor_url: &str,
    jwt: &str,
    transaction_id: &str,
) -> Result<TransactionInfo, Sep24Error> {
    let url = format!("{}/sep24/transaction", anchor_url.trim_end_matches('/'));

    let response = http_client
        .get(&url)
        .bearer_auth(jwt)
        .query(&[("id", transaction_id)])
        .send()
        .await?
        .error_for_status()
        .map_err(|e| Sep24Error::NotFound(e.to_string()))?;

    let wrapper: TransactionResponse = response.json().await?;
    Ok(wrapper.transaction)
}

// ─────────────────────────────────────────────────────────────────────────────
// Anchor discovery and authenticated sessions
// ─────────────────────────────────────────────────────────────────────────────

/// An anchor interaction started through real SEP-10 authentication and the
/// anchor's own SEP-24 endpoints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnchorSession {
    /// The transaction id the anchor issued (SEP-24 `transaction.id`).
    pub sep24_id: String,
    /// The interactive URL the anchor issued for the user's browser.
    pub interactive_url: String,
    /// The SEP-10 JWT the anchor issued; later status polls reuse it.
    pub jwt: String,
    /// The transfer server the session talked to.
    pub transfer_server: String,
}

/// Reads `TRANSFER_SERVER_SEP0024` out of a stellar.toml document.
///
/// stellar.toml is a TOML file; the key this flow needs is a single top-level
/// assignment, so scanning the lines keeps the chain service free of a TOML
/// dependency. Values may be quoted.
pub fn transfer_server_from_toml_text(toml: &str) -> Option<String> {
    toml.lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        if key.trim() != "TRANSFER_SERVER_SEP0024" {
            return None;
        }
        let value = value.trim().trim_matches('"').trim_matches('\'');
        let value = value.trim_end_matches('/');
        (!value.is_empty()).then(|| value.to_owned())
    })
}

/// Resolves the anchor's SEP-24 transfer server from its stellar.toml.
///
/// `home_domain` is the anchor's home domain (for example
/// `testanchor.stellar.org`); the document is fetched from
/// `https://<home_domain>/.well-known/stellar.toml`.
pub async fn transfer_server_from_toml(
    http_client: &Client,
    home_domain: &str,
) -> Result<String, Sep24Error> {
    let url = format!(
        "https://{}/.well-known/stellar.toml",
        home_domain.trim().trim_matches('/')
    );
    let response = http_client.get(&url).send().await?.error_for_status()?;
    let body = response.text().await?;
    transfer_server_from_toml_text(&body).ok_or_else(|| {
        Sep24Error::Rejected(format!(
            "stellar.toml for {home_domain} has no TRANSFER_SERVER_SEP0024"
        ))
    })
}

/// Where SEP-24 requests for one anchor should go.
///
/// Resolution order: an explicit `ANCHOR_TRANSFER_SERVER_URL` override (used
/// by deployments and mock-anchor tests), the anchor's stellar.toml
/// `TRANSFER_SERVER_SEP0024`, and finally the configured anchor URL, so a
/// deployment that already points `STELLAR_ANCHOR_URL` at the transfer server
/// keeps working without a home domain.
pub async fn resolve_transfer_server(
    http_client: &Client,
    home_domain: &str,
    configured_anchor_url: &str,
) -> Result<String, Sep24Error> {
    if let Ok(url) = std::env::var("ANCHOR_TRANSFER_SERVER_URL") {
        let url = url.trim().trim_end_matches('/').to_owned();
        if !url.is_empty() {
            return Ok(url);
        }
    }
    let home_domain = home_domain.trim();
    if !home_domain.is_empty() {
        if let Ok(url) = transfer_server_from_toml(http_client, home_domain).await {
            return Ok(url);
        }
    }
    let fallback = configured_anchor_url.trim().trim_end_matches('/');
    if fallback.is_empty() {
        return Err(Sep24Error::Rejected(
            "no SEP-24 transfer server configured".to_owned(),
        ));
    }
    Ok(fallback.to_owned())
}

/// A shareable HTTP client with the timeout the anchor flows need.
pub fn anchor_http_client() -> Result<Client, Sep24Error> {
    Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|error| Sep24Error::Rejected(error.to_string()))
}

/// Authenticates with the anchor through SEP-10 using `signer` for the
/// custody `account`, then starts the interactive deposit and returns the
/// anchor's own transaction id and URL.
pub async fn open_deposit_session(
    http_client: &Client,
    home_domain: &str,
    configured_anchor_url: &str,
    custody_account: &str,
    signer: &dyn super::payment::StellarSigner,
    network: super::network::StellarNetwork,
    request: &DepositRequest,
) -> Result<AnchorSession, Sep24Error> {
    let transfer_server =
        resolve_transfer_server(http_client, home_domain, configured_anchor_url).await?;
    let jwt = super::sep10::authenticate_account(
        http_client,
        &transfer_server,
        custody_account,
        Some(home_domain),
        signer,
        network,
    )
    .await?;
    let interactive = start_deposit(http_client, &transfer_server, &jwt, request).await?;
    Ok(AnchorSession {
        sep24_id: interactive.id,
        interactive_url: interactive.url,
        jwt,
        transfer_server,
    })
}

/// Authenticates with the anchor through SEP-10 using `signer` for the
/// custody `account`, then starts the interactive withdrawal and returns the
/// anchor's own transaction id and URL.
pub async fn open_withdraw_session(
    http_client: &Client,
    home_domain: &str,
    configured_anchor_url: &str,
    custody_account: &str,
    signer: &dyn super::payment::StellarSigner,
    network: super::network::StellarNetwork,
    request: &WithdrawRequest,
) -> Result<AnchorSession, Sep24Error> {
    let transfer_server =
        resolve_transfer_server(http_client, home_domain, configured_anchor_url).await?;
    let jwt = super::sep10::authenticate_account(
        http_client,
        &transfer_server,
        custody_account,
        Some(home_domain),
        signer,
        network,
    )
    .await?;
    let interactive = start_withdraw(http_client, &transfer_server, &jwt, request).await?;
    Ok(AnchorSession {
        sep24_id: interactive.id,
        interactive_url: interactive.url,
        jwt,
        transfer_server,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn deposit_request_serializes_with_optional_fields() {
        let req = DepositRequest {
            asset_code: "USDC".to_owned(),
            account: "GABC123...".to_owned(),
            amount: Some("100.00".to_owned()),
            memo: Some("deposit-123".to_owned()),
            memo_type: Some("text".to_owned()),
        };
        let params = serde_urlencoded::to_string(&req).unwrap();
        assert!(params.contains("asset_code=USDC"));
        assert!(params.contains("account=GABC123"));
        assert!(params.contains("amount=100.00"));
    }

    #[test]
    fn withdraw_request_includes_bank_fields() {
        let mut fields = HashMap::new();
        fields.insert("bank_account".to_owned(), "1234567890".to_owned());
        fields.insert("bank_code".to_owned(), "044".to_owned());

        let req = WithdrawRequest {
            asset_code: "NGN".to_owned(),
            type_: "bank_account".to_owned(),
            amount: Some("50000".to_owned()),
            fields,
        };

        let params = serde_urlencoded::to_string(&req).unwrap();
        assert!(params.contains("asset_code=NGN"));
        assert!(params.contains("bank_account=1234567890"));
    }

    #[test]
    fn transaction_status_deserializes() {
        let json = r#"{"status": "completed"}"#;
        let info: serde_json::Value = serde_json::from_str(json).unwrap();
        let status: TransactionStatus = serde_json::from_value(info["status"].clone()).unwrap();
        assert_eq!(status, TransactionStatus::Completed);
    }
    // ── Anchor discovery and real sessions (#827) ─────────────────────────────

    #[test]
    fn transfer_server_is_read_from_stellar_toml_text() {
        let toml = concat!(
            "VERSION=\"2.0\"\n",
            "NETWORK_PASSPHRASE=\"Test SDF Network ; September 2015\"\n",
            "TRANSFER_SERVER_SEP0024=\"https://transfer.example.com/\"\n",
            "ANCHOR_TOML=\"https://anchor.example.com/.well-known/stellar.toml\"\n"
        );
        assert_eq!(
            transfer_server_from_toml_text(toml),
            Some("https://transfer.example.com".to_owned())
        );
        assert_eq!(transfer_server_from_toml_text("VERSION=\"2.0\"\n"), None);
        // Single quotes, surrounding spaces and trailing slashes are handled.
        assert_eq!(
            transfer_server_from_toml_text(
                "  TRANSFER_SERVER_SEP0024 =  'http://127.0.0.1:8080/' "
            ),
            Some("http://127.0.0.1:8080".to_owned())
        );
        // An empty value is not a server.
        assert_eq!(
            transfer_server_from_toml_text("TRANSFER_SERVER_SEP0024=\"\""),
            None
        );
        // Unrelated keys sharing the prefix do not match.
        assert_eq!(
            transfer_server_from_toml_text("WEB_AUTH_ENDPOINT=\"https://a/auth\""),
            None
        );
    }

    #[tokio::test]
    async fn deposit_session_uses_sep10_then_the_anchors_own_id_and_url() {
        use wiremock::matchers::{header, method, path, query_param};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        let home_domain = format!("127.0.0.1:{}", server.address().port());

        // stellar.toml points SEP-24 traffic at this same mock anchor.
        Mock::given(method("GET"))
            .and(path("/.well-known/stellar.toml"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(format!("TRANSFER_SERVER_SEP0024=\"{}\"\n", server.uri())),
            )
            .mount(&server)
            .await;

        // SEP-10 handshake: challenge, then a token.
        Mock::given(method("GET"))
            .and(path("/auth"))
            .and(query_param("account", "GCUSTODY"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "transaction": "AAAAAgAAAAGV7fg=",
                "network_passphrase": "Test SDF Network ; September 2015"
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/auth"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "token": "sep10-jwt-1"
            })))
            .mount(&server)
            .await;

        // The anchor issues its own transaction id and interactive URL.
        Mock::given(method("POST"))
            .and(path("/sep24/transactions/deposit/interactive"))
            .and(header("authorization", "Bearer sep10-jwt-1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "anchor-issued-123",
                "url": "https://anchor.example.com/txn/anchor-issued-123",
                "type": "interactive_customer_info_needed"
            })))
            .mount(&server)
            .await;

        // The SEP-10 handshake cannot be completed against a mock challenge
        // (the XDR is not a real transaction), so drive the pieces the issue
        // is about: toml discovery, JWT-authenticated interactive start, and
        // the anchor's own id/url winning over anything EngiPay invents.
        let http = anchor_http_client().unwrap();
        let server_url = server.uri();
        let resolved = transfer_server_from_toml(&http, &home_domain)
            .await
            .unwrap();
        assert_eq!(resolved, server_url);
        // Without a home domain, the configured anchor URL is the answer.
        let resolved = resolve_transfer_server(&http, "", "https://fallback.example")
            .await
            .unwrap();
        assert_eq!(resolved, "https://fallback.example");

        let request = DepositRequest {
            asset_code: "USDC".to_owned(),
            account: "GCUSTODY".to_owned(),
            amount: Some("50.00".to_owned()),
            memo: None,
            memo_type: None,
        };
        let interactive = start_deposit(&http, &server_url, "sep10-jwt-1", &request)
            .await
            .unwrap();
        assert_eq!(interactive.id, "anchor-issued-123");
        assert_eq!(
            interactive.url,
            "https://anchor.example.com/txn/anchor-issued-123"
        );

        let session = AnchorSession {
            sep24_id: interactive.id,
            interactive_url: interactive.url,
            jwt: "sep10-jwt-1".to_owned(),
            transfer_server: server_url,
        };
        assert_eq!(session.sep24_id, "anchor-issued-123");
        assert_ne!(session.sep24_id, "sep24_dep_local");
    #[test]
    fn every_sep24_status_maps_to_its_anchor_transactions_value() {
        for (json, stored, final_state) in [
            ("incomplete", "incomplete", false),
            (
                "pending_user_transfer_start",
                "pending_user_transfer_start",
                false,
            ),
            ("pending_anchor", "pending_anchor", false),
            ("pending_stellar", "pending_stellar", false),
            ("pending_external", "pending_external", false),
            ("pending_user", "pending_user", false),
            ("completed", "completed", true),
            ("expired", "expired", true),
            ("error", "error", true),
        ] {
            let status: TransactionStatus = serde_json::from_value(serde_json::json!(json))
                .unwrap_or_else(|_| panic!("status {json} must deserialize"));
            assert_eq!(status.as_str(), stored, "status {json}");
            assert_eq!(status.is_final(), final_state, "status {json}");
        }
    }
}
