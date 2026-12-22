//! engipay-chain
//!
//!   engipay-chain                                   watch for deposits
//!   engipay-chain serve                            internal HTTP API
//!   engipay-chain stellar-send <to> <amount> <asset>  testnet payment
//!   engipay-chain withdrawals                       broadcast pending withdrawals (testnet signer)
//!   engipay-chain dlq list                         list pending uncredited deposits
//!   engipay-chain dlq reprocess <id>               reprocess one uncredited deposit
//!   engipay-chain dlq resolve <id> "<note>"        mark one uncredited deposit resolved
//!
//! Configuration comes from the environment; see backend/.env.example.

use std::collections::{HashSet, VecDeque};
use std::env;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, bail};
use engipay_chain::deposit_creditor::DepositCreditor;
use engipay_chain::routes;
use engipay_chain::routes::ChainHttpState;
use engipay_chain::routes::estimate_fee::FeeQuotes;
use engipay_chain::routes::router_with_state;
use engipay_chain::stellar::cursor::{CursorStore, STELLAR_CHAIN_KEY, cursor_to_ledger};
use engipay_chain::stellar::horizon::cursor_for_ledger;
use engipay_chain::stellar::payment::{
    CustodySigner, LocalTestnetSigner, PaymentRequest, StellarSigner,
};
use engipay_chain::stellar::soroban::{
    DEFAULT_SOROBAN_POLL, SOROBAN_CHAIN_KEY, watch_soroban_transfers,
};
use engipay_chain::stellar::watcher::UnsupportedDepositRefunder;
use engipay_chain::stellar::{StellarClient, StellarConfig, StellarNetwork};
use engipay_chain::workers::balance_monitor::BalanceMonitorWorker;
use engipay_chain::workers::reconcile::{DEFAULT_INTERVAL as RECONCILE_INTERVAL, ReconcileWorker};
use engipay_chain::workers::withdrawal::{
    DEFAULT_POLL_INTERVAL, StellarWithdrawalSender, WithdrawalWorker,
};
use engipay_chain::{ChainClient, is_creditable};
use engipay_core::{Asset, Money};
use sqlx::postgres::PgPoolOptions;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

/// References remembered to avoid reporting a deposit twice when polls overlap.
const SEEN_CAPACITY: usize = 10_000;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    init_tracing();

    let args: Vec<String> = env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None => watch().await,
        Some("serve") => serve().await,
        Some("stellar-send") => stellar_send(&args[1..]).await,
        Some("withdrawals") => withdrawals().await,
        Some("dlq") => dlq_command(&args[1..]).await,
        Some(other) => bail!("unknown command {other:?}; see the top of crates/chain/src/main.rs"),
    }
}

/// Initialise structured logging.
///
/// When `LOG_FORMAT=json` is set, each log line is emitted as a JSON object so
/// log aggregators (Datadog, Loki, CloudWatch) can parse fields without regex.
/// Without it, the human-readable plain formatter is used.
fn init_tracing() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let builder = tracing_subscriber::fmt().with_env_filter(filter);
    if env::var("LOG_FORMAT").as_deref() == Ok("json") {
        builder.json().init();
    } else {
        builder.init();
    }
}

/// Reads the optional internal API credential from the environment.
///
/// When `CHAIN_INTERNAL_TOKEN` is not set, returns `None`; the caller is
/// responsible for ensuring the listener is bound to loopback only in that case.
fn internal_token() -> Option<Arc<str>> {
    env::var("CHAIN_INTERNAL_TOKEN")
        .ok()
        .filter(|t| !t.is_empty())
        .map(|t| Arc::from(t.as_str()))
}

/// Serves the internal HTTP API the api service calls.
///
/// Bound to loopback by default: if the address is not loopback, a
/// `CHAIN_INTERNAL_TOKEN` must be set so every request carries a shared
/// secret, compared in constant time, before it reaches a handler.
///
/// Stellar quotes come from network constants; `BASE_RPC_URL` and
/// `BITCOIN_ESPLORA_URL` turn on the live Base and Bitcoin quotes, and a chain
/// without an endpoint answers `503`.
async fn serve() -> anyhow::Result<()> {
    let address = env::var("CHAIN_HTTP_ADDR")
        .unwrap_or_else(|_| "127.0.0.1:8081".to_owned())
        .parse::<std::net::SocketAddr>()
        .context("CHAIN_HTTP_ADDR must be a host:port address, e.g. 127.0.0.1:8081")?;

    let token = internal_token();
    if !address.ip().is_loopback() && token.is_none() {
        bail!(
            "CHAIN_INTERNAL_TOKEN must be set when CHAIN_HTTP_ADDR ({address}) is not a \
             loopback address; binding without a credential on a non-loopback address \
             exposes the internal API to any network peer"
        );
    }

    let fees = FeeQuotes::new(
        env::var("BASE_RPC_URL").ok(),
        env::var("BITCOIN_ESPLORA_URL").ok(),
    )
    .context("invalid fee source configuration")?;

    let mut state = ChainHttpState::new(Arc::new(fees));
    if let Some(t) = token {
        state = state.with_token(t);
    }

    let listener = tokio::net::TcpListener::bind(address)
        .await
        .with_context(|| format!("could not bind {address}"))?;
    info!(
        %address,
        base_rpc = env::var("BASE_RPC_URL").is_ok(),
        bitcoin_esplora = env::var("BITCOIN_ESPLORA_URL").is_ok(),
        auth = state.internal_token.is_some(),
        "chain service internal API listening"
    );

    axum::serve(listener, router_with_state(state))
        .with_graceful_shutdown(async {
            if tokio::signal::ctrl_c().await.is_err() {
                warn!("could not listen for shutdown signal");
            }
        })
        .await
        .context("the internal API server stopped unexpectedly")?;
    Ok(())
}

fn eurc_enabled() -> bool {
    env::var("EURC_ENABLED")
        .is_ok_and(|value| value.trim().eq_ignore_ascii_case("true") || value.trim() == "1")
}

fn stellar_client() -> anyhow::Result<Option<StellarClient>> {
    let Ok(custody) = env::var("STELLAR_CUSTODY_ACCOUNT") else {
        return Ok(None);
    };
    let network_name = env::var("STELLAR_NETWORK").unwrap_or_else(|_| "testnet".to_owned());
    let network = StellarNetwork::parse(&network_name).with_context(|| {
        format!("STELLAR_NETWORK must be testnet or mainnet, got {network_name:?}")
    })?;
    let config = StellarConfig::new_with_rpc(
        network,
        env::var("STELLAR_HORIZON_URL").ok(),
        env::var("STELLAR_RPC_URL").ok(),
        &custody,
    )?
    .with_eurc_enabled(eurc_enabled());
    Ok(Some(StellarClient::new(config)?))
}

/// Builds a database pool from `DATABASE_URL` if it is set. Returns `None`
/// when no URL is configured so the watcher can operate without a database
/// during development and smoke tests.
async fn db_pool() -> anyhow::Result<Option<sqlx::PgPool>> {
    let Ok(url) = env::var("DATABASE_URL") else {
        return Ok(None);
    };
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&url)
        .await
        .context("could not connect to DATABASE_URL")?;
    Ok(Some(pool))
}

async fn watch() -> anyhow::Result<()> {
    // ΓöÇΓöÇ Shared shutdown token ΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇ
    // One token drives both the HTTP server and the watcher loop: Ctrl+C
    // cancels the token, which gracefully drains in-flight requests before the
    // process exits.  If the server exits on its own (e.g. a bind error after
    // startup) the watcher loop also stops rather than running headless.
    let shutdown = CancellationToken::new();

    // ΓöÇΓöÇ Internal HTTP server ΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇ
    // Always start the internal HTTP server so the API can reach fee estimates
    // even when no Stellar custody account is configured.
    let internal_addr =
        env::var("CHAIN_INTERNAL_ADDR").unwrap_or_else(|_| "127.0.0.1:8081".to_owned());

    let internal_addr_parsed =
        internal_addr
            .parse::<std::net::SocketAddr>()
            .with_context(|| {
                format!("CHAIN_INTERNAL_ADDR must be a host:port, got {internal_addr:?}")
            })?;

    let token = internal_token();
    if !internal_addr_parsed.ip().is_loopback() && token.is_none() {
        bail!(
            "CHAIN_INTERNAL_TOKEN must be set when CHAIN_INTERNAL_ADDR ({internal_addr}) is not \
             a loopback address"
        );
    }

    let fees = routes::estimate_fee::FeeQuotes::new(
        env::var("BASE_RPC_URL").ok(),
        env::var("BITCOIN_ESPLORA_URL").ok(),
    )
    .map_err(|error| anyhow::anyhow!("could not configure the fee oracle: {error}"))?;

    let mut state = ChainHttpState::new(Arc::new(fees));
    if let Some(t) = token {
        state = state.with_token(t);
    }

    let app = router_with_state(state);
    let listener = tokio::net::TcpListener::bind(&internal_addr)
        .await
        .with_context(|| format!("could not bind internal server to {internal_addr}"))?;
    info!(
        address = %internal_addr,
        auth = env::var("CHAIN_INTERNAL_TOKEN").is_ok(),
        "engipay-chain internal server listening"
    );

    // Spawn the server with graceful shutdown wired to the shared token.
    let server_ct = shutdown.clone();
    let server_handle = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async move { server_ct.cancelled().await })
            .await
    });
    tokio::pin!(server_handle);

    // ΓöÇΓöÇ No-Stellar early exit ΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇΓöÇ
    let Some(stellar) = stellar_client()? else {
        info!("no networks configured; set STELLAR_CUSTODY_ACCOUNT to watch Stellar deposits");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                shutdown.cancel();
            }
            result = &mut server_handle => {
                match result {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => return Err(anyhow::anyhow!("internal HTTP server error: {e}")),
                    Err(e) => return Err(anyhow::anyhow!("internal HTTP server panicked: {e}")),
                }
            }
        }
        return Ok(());
    };

    let pool = db_pool().await?;
    let cursor_store: Option<CursorStore> = pool.as_ref().map(|p| CursorStore::new(p.clone()));

    // Build the creditor when we have a database pool. Without a pool the
    // watcher falls back to logging-only mode (useful for smoke tests and
    // local development without Postgres).
    let creditor: Option<Arc<DepositCreditor>> = pool
        .as_ref()
        .map(|p| Arc::new(DepositCreditor::new(p.clone())));

    // Refunder for unsupported incoming assets (fake USDC, unknown tokens):
    // records each one in `unsupported_deposits`, returns it to the sender
    // when they hold a trustline and the amount clears the dust threshold,
    // and otherwise flags the row for an operator. Nothing here ever credits
    // a user balance.
    let unsupported_refunder: Option<Arc<UnsupportedDepositRefunder>> = pool.as_ref().map(|p| {
        let signer = env::var("STELLAR_TESTNET_SECRET").ok().and_then(|secret| {
            let custody = stellar.config().custody_account.clone();
            LocalTestnetSigner::from_secret(secret.trim(), stellar.config().network)
                .ok()
                .and_then(|local| match CustodySigner::new(local, &custody) {
                    Ok(bound) => Some(Arc::new(bound) as Arc<dyn StellarSigner>),
                    Err(error) => {
                        warn!(
                            %error,
                            "STELLAR_TESTNET_SECRET does not control the custody account; unsupported deposits will be flagged instead of refunded"
                        );
                        None
                    }
                })
        });
        Arc::new(UnsupportedDepositRefunder::new(
            stellar.clone(),
            signer,
            p.clone(),
        ))
    });

    let poll = Duration::from_secs(
        env::var("STELLAR_POLL_SECONDS")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(5),
    );

    // Determine the starting ledger:
    // 1. Explicit override via STELLAR_START_LEDGER (useful for backfills).
    // 2. Persisted cursor from the database (normal restart path).
    // 3. Current ledger tip (first-ever run with no database).
    let mut next_ledger: u64 = if let Ok(value) = env::var("STELLAR_START_LEDGER") {
        value
            .parse()
            .context("STELLAR_START_LEDGER must be a ledger number")?
    } else if let Some(store) = &cursor_store {
        match store.load(STELLAR_CHAIN_KEY).await? {
            Some(saved_cursor) => {
                // The saved cursor is a TOID; recover the ledger by shifting
                // the top 32 bits back out. This is a conservative estimate ΓÇö
                // we will re-process the same ledger rather than miss it.
                //
                // If the cursor is unparsable or corrupt, refuse to start.
                // Falling back to ledger 0 would replay the entire chain and
                // cause duplicate credits.
                cursor_to_ledger(&saved_cursor).with_context(|| {
                    format!(
                        "stored cursor {saved_cursor:?} is invalid; fix or delete the chain_cursors row"
                    )
                })?
            }
            None => stellar.latest_height().await?,
        }
    } else {
        stellar.latest_height().await?
    };

    info!(
        network = ?stellar.config().network,
        custody = %stellar.config().custody_account,
        from_ledger = next_ledger,
        db_cursor = cursor_store.is_some(),
        creditor_enabled = creditor.is_some(),
        "watching stellar deposits"
    );

    let mut seen: HashSet<String> = HashSet::new();
    let mut seen_order: VecDeque<String> = VecDeque::new();
    let mut ticker = tokio::time::interval(poll);

    // Spin up the daily reconciliation worker if we have a database pool.
    // It runs as a separate task so it never blocks the deposit watcher.
    let reconcile_shutdown = CancellationToken::new();
    if let Some(ref p) = pool {
        let reconcile_interval = env::var("RECONCILE_INTERVAL_SECONDS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .map(Duration::from_secs)
            .unwrap_or(RECONCILE_INTERVAL);

        // Build a fresh StellarClient for the reconciler (StellarClient is not
        // Clone, and the deposit watcher needs its own to avoid shared state).
        if let Ok(Some(reconcile_stellar)) = stellar_client() {
            // Attach the optional Base and Bitcoin clients so reconciliation
            // covers every configured chain, not only Stellar: the run's
            // metrics and alerts are per chain and asset.
            let reconcile_base = match (env::var("BASE_RPC_URL"), env::var("BASE_CUSTODY_ADDRESS"))
            {
                (Ok(rpc), Ok(addresses)) => {
                    let addresses: Vec<String> = addresses
                        .split(',')
                        .map(|s| s.trim().to_owned())
                        .filter(|s| !s.is_empty())
                        .collect();
                    engipay_chain::evm::BaseClient::new(
                        engipay_chain::evm::BaseNetwork::Base,
                        rpc,
                        &addresses,
                    )
                    .ok()
                    .map(|client| client.with_eurc_enabled(eurc_enabled()))
                }
                _ => None,
            };
            let reconcile_bitcoin = match (
                env::var("BITCOIN_ESPLORA_URL"),
                env::var("BITCOIN_CUSTODY_ADDRESS"),
            ) {
                (Ok(url), Ok(addresses)) => {
                    let addresses: Vec<String> = addresses
                        .split(',')
                        .map(|s| s.trim().to_owned())
                        .filter(|s| !s.is_empty())
                        .collect();
                    Some(engipay_chain::bitcoin::BitcoinEsploraClient::new(
                        url,
                        engipay_chain::bitcoin::UtxoWatcher::new(),
                        addresses,
                    ))
                }
                _ => None,
            };
            let worker = ReconcileWorker::new(p.clone(), reconcile_stellar);
            let worker = match reconcile_base {
                Some(client) => worker.with_base(client),
                None => worker,
            };
            let worker = match reconcile_bitcoin {
                Some(client) => worker.with_bitcoin(client),
                None => worker,
            };
            let token = reconcile_shutdown.clone();
            tokio::spawn(async move {
                worker.run(reconcile_interval, token).await;
            });
            info!(
                interval_secs = reconcile_interval.as_secs(),
                "reconciliation worker started"
            );
        }
    }

    // Start the hot-wallet monitor alongside reconciliation. Each monitor
    // client is independent of the deposit watcher so balance polling cannot
    // interfere with deposit ingestion.
    if let Some(ref monitor_pool) = pool {
        let monitor_base = match (env::var("BASE_RPC_URL"), env::var("BASE_CUSTODY_ADDRESS")) {
            (Ok(rpc), Ok(addresses)) => {
                let addresses: Vec<String> = addresses
                    .split(',')
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .collect();
                engipay_chain::evm::BaseClient::new(
                    engipay_chain::evm::BaseNetwork::Base,
                    rpc,
                    &addresses,
                )
                .ok()
            }
            _ => None,
        };
        let monitor_bitcoin = match (
            env::var("BITCOIN_ESPLORA_URL"),
            env::var("BITCOIN_CUSTODY_ADDRESS"),
        ) {
            (Ok(url), Ok(addresses)) => {
                let addresses: Vec<String> = addresses
                    .split(',')
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .collect();
                Some(engipay_chain::bitcoin::BitcoinEsploraClient::new(
                    url,
                    engipay_chain::bitcoin::UtxoWatcher::new(),
                    addresses,
                ))
            }
            _ => None,
        };
        let worker = BalanceMonitorWorker::new(
            monitor_pool.clone(),
            stellar.clone(),
            monitor_base,
            monitor_bitcoin,
        );
        let token = shutdown.clone();
        tokio::spawn(async move {
            let interval = env::var("HOT_WALLET_MONITOR_INTERVAL_SECONDS")
                .ok()
                .and_then(|value| value.parse::<u64>().ok())
                .filter(|seconds| *seconds > 0)
                .map(Duration::from_secs)
                .unwrap_or(engipay_chain::workers::balance_monitor::DEFAULT_INTERVAL);
            worker.run(interval, token).await;
        });
        info!("hot-wallet balance monitor started");
    }

    // ── Base (EVM) deposit watcher ──────────────────────────────────────────
    // Started when BASE_RPC_URL and BASE_CUSTODY_ADDRESS are both set;
    // shares the same shutdown token so Ctrl+C stops everything together.
    if let (Ok(base_rpc), Ok(base_custody)) =
        (env::var("BASE_RPC_URL"), env::var("BASE_CUSTODY_ADDRESS"))
    {
        use engipay_chain::evm::{BaseClient, BaseNetwork};
        use engipay_chain::watch::{ChainWatch, CursorFormat, watch_chain};

        let custody_addrs: Vec<String> = base_custody
            .split(',')
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect();
        match BaseClient::new(BaseNetwork::Base, base_rpc, &custody_addrs) {
            Ok(base_client) => {
                let base_client = base_client.with_eurc_enabled(eurc_enabled());
                let base_cfg = ChainWatch {
                    chain_key: engipay_chain::evm::BASE_CHAIN_KEY,
                    network: "base".to_owned(),
                    custody: custody_addrs.clone(),
                    poll: Duration::from_secs(2),
                    start_override: env::var("BASE_START_BLOCK")
                        .ok()
                        .and_then(|v| v.parse().ok()),
                    format: CursorFormat::BlockNumber,
                };
                let base_cursor = pool.as_ref().map(|p| CursorStore::new(p.clone()));
                let base_creditor = creditor.clone();
                let base_shutdown = shutdown.clone();
                tokio::spawn(async move {
                    if let Err(e) = watch_chain(
                        Arc::new(base_client),
                        base_cfg,
                        base_cursor,
                        base_creditor,
                        base_shutdown,
                    )
                    .await
                    {
                        tracing::error!(error = %e, "Base watcher stopped with error");
                    }
                });
                info!(custody = ?custody_addrs, "Base deposit watcher started");
            }
            Err(e) => {
                warn!(error = %e, "BASE_RPC_URL and BASE_CUSTODY_ADDRESS set but BaseClient failed to build; Base deposits will not be watched");
            }
        }
    } else {
        info!("BASE_RPC_URL or BASE_CUSTODY_ADDRESS not set; Base deposits will not be watched");
    }

    // ── Bitcoin deposit watcher ──────────────────────────────────────────────
    // Started when BITCOIN_ESPLORA_URL and BITCOIN_CUSTODY_ADDRESS are both set.
    if let (Ok(esplora_url), Ok(btc_custody)) = (
        env::var("BITCOIN_ESPLORA_URL"),
        env::var("BITCOIN_CUSTODY_ADDRESS"),
    ) {
        use engipay_chain::bitcoin::{BitcoinEsploraClient, UtxoWatcher};
        use engipay_chain::watch::{ChainWatch, CursorFormat, watch_chain};

        let custody_addrs: Vec<String> = btc_custody
            .split(',')
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect();

        let utxo_watcher = UtxoWatcher::new();
        let btc_cfg = ChainWatch {
            chain_key: engipay_chain::bitcoin::BITCOIN_CHAIN_ID,
            network: "bitcoin".to_owned(),
            custody: custody_addrs.clone(),
            poll: Duration::from_secs(60),
            start_override: env::var("BITCOIN_START_HEIGHT")
                .ok()
                .and_then(|v| v.parse().ok()),
            format: CursorFormat::BlockNumber,
        };
        let btc_cursor = pool.as_ref().map(|p| CursorStore::new(p.clone()));
        let btc_creditor = creditor.clone();
        let btc_shutdown = shutdown.clone();
        let btc_client =
            BitcoinEsploraClient::new(esplora_url, utxo_watcher, custody_addrs.clone());
        tokio::spawn(async move {
            if let Err(e) = watch_chain(
                Arc::new(btc_client),
                btc_cfg,
                btc_cursor,
                btc_creditor,
                btc_shutdown,
            )
            .await
            {
                tracing::error!(error = %e, "Bitcoin watcher stopped with error");
            }
        });
        info!(custody = ?custody_addrs, "Bitcoin deposit watcher started");
    } else {
        info!(
            "BITCOIN_ESPLORA_URL or BITCOIN_CUSTODY_ADDRESS not set; Bitcoin deposits will not be watched"
        );
    }

    // ── Soroban (RPC) USDC transfer watcher ─────────────────────────────────
    // Started only when a Stellar RPC URL is configured. It shares the
    // Horizon watcher's DepositCreditor, so a SAC transfer also observed by
    // Horizon is credited once, and keeps its own persisted cursor under
    // SOROBAN_CHAIN_KEY so restarts resume independently.
    if let Ok(rpc_url) = env::var("STELLAR_RPC_URL") {
        let rpc_url = rpc_url.trim().trim_end_matches('/').to_owned();
        if rpc_url.is_empty() {
            info!("STELLAR_RPC_URL is empty; Soroban USDC transfers will not be watched");
        } else {
            let network = stellar.config().network;
            let custody = stellar.config().custody_account.clone();
            let soroban_cursor = pool.as_ref().map(|p| CursorStore::new(p.clone()));
            let soroban_creditor = creditor.clone();
            let soroban_shutdown = shutdown.clone();
            let soroban_poll = env::var("SOROBAN_POLL_SECONDS")
                .ok()
                .and_then(|value| value.parse().ok())
                .map(Duration::from_secs)
                .unwrap_or(DEFAULT_SOROBAN_POLL);
            tokio::spawn(async move {
                let http = reqwest::Client::new();
                watch_soroban_transfers(
                    &http,
                    &rpc_url,
                    network,
                    &custody,
                    soroban_cursor,
                    soroban_creditor,
                    soroban_shutdown,
                    soroban_poll,
                )
                .await;
            });
            info!(
                rpc_url = %rpc_url,
                cursor_key = SOROBAN_CHAIN_KEY,
                poll_secs = soroban_poll.as_secs(),
                "Soroban USDC transfer watcher started"
            );
        }
    } else {
        info!("STELLAR_RPC_URL not set; Soroban USDC transfers will not be watched");
    }

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                info!("shutting down");
                shutdown.cancel();
                reconcile_shutdown.cancel();
                // Wait for the HTTP server to drain in-flight requests.
                let _ = (&mut server_handle).await;
                return Ok(());
            }
            result = &mut server_handle => {
                // The HTTP server stopped on its own ΓÇö this is unexpected.
                reconcile_shutdown.cancel();
                return match result {
                    Ok(Ok(())) => bail!("internal HTTP server stopped unexpectedly"),
                    Ok(Err(e)) => Err(anyhow::anyhow!("internal HTTP server error: {e}")),
                    Err(e) => Err(anyhow::anyhow!("internal HTTP server task panicked: {e}")),
                };
            }
            _ = ticker.tick() => {}
        }

        // Read the tip first, then everything from the last tip onwards. Polls
        // overlap by one ledger on purpose; `seen` drops the repeats.
        let tip = match stellar.latest_height().await {
            Ok(tip) => tip,
            Err(error) => {
                warn!(%error, "horizon unavailable; retrying");
                continue;
            }
        };
        let deposits = match stellar.deposits_since(next_ledger).await {
            Ok(deposits) => deposits,
            Err(error) => {
                warn!(%error, "could not read deposits; retrying");
                continue;
            }
        };

        for deposit in deposits {
            if !is_creditable(&stellar, &deposit) || seen.contains(&deposit.reference) {
                continue;
            }

            // Deduplicate before calling the creditor so the in-memory `seen`
            // set short-circuits the overlap-by-one without a database round-trip.
            seen.insert(deposit.reference.clone());
            seen_order.push_back(deposit.reference.clone());
            while seen_order.len() > SEEN_CAPACITY {
                if let Some(oldest) = seen_order.pop_front() {
                    seen.remove(&oldest);
                }
            }

            match &creditor {
                Some(c) => {
                    // Credit the ledger. The creditor handles DLQ routing for
                    // unresolvable addresses and ledger errors; it never panics
                    // or returns an error that would crash this loop.
                    c.process(deposit).await;
                    engipay_chain::metrics::DEPOSITS_CREDITED
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                None => {
                    // No database: log what would have been credited.
                    info!(
                        amount    = %deposit.money,
                        reference = %deposit.reference,
                        address   = %deposit.address,
                        "stellar deposit creditable (no database configured ΓÇö not credited)"
                    );
                }
            }
        }

        // Unsupported incoming payments (fake USDC, other tokens) are recorded
        // and refunded; they are never credited to a user balance.
        if let Some(refunder) = &unsupported_refunder {
            match stellar.unsupported_payments_since(next_ledger).await {
                Ok(unsupported) => {
                    for payment in unsupported {
                        if seen.contains(&payment.reference) {
                            continue;
                        }
                        seen.insert(payment.reference.clone());
                        seen_order.push_back(payment.reference.clone());
                        while seen_order.len() > SEEN_CAPACITY {
                            if let Some(oldest) = seen_order.pop_front() {
                                seen.remove(&oldest);
                            }
                        }
                        refunder.handle(payment).await;
                    }
                }
                Err(error) => {
                    warn!(%error, "could not read unsupported stellar payments; retrying");
                }
            }
        }

        // Advance cursor. Persist it atomically so a restart resumes here.
        next_ledger = tip;
        engipay_chain::metrics::LAST_PROCESSED_LEDGER
            .store(tip, std::sync::atomic::Ordering::Relaxed);

        if let Some(store) = &cursor_store {
            let cursor_value = cursor_for_ledger(tip)
                .map(|c| c.to_string())
                .unwrap_or_else(|| tip.to_string());
            if let Err(error) = store.save(STELLAR_CHAIN_KEY, &cursor_value).await {
                warn!(%error, "could not persist cursor; will retry next poll");
            }
        }
    }
}

async fn stellar_send(args: &[String]) -> anyhow::Result<()> {
    let [destination, amount, asset] = args else {
        bail!("usage: engipay-chain stellar-send <destination> <amount> <XLM|USDC>");
    };
    let client = stellar_client()?
        .context("set STELLAR_CUSTODY_ACCOUNT (and STELLAR_NETWORK=testnet) first")?;
    let secret = env::var("STELLAR_TESTNET_SECRET")
        .context("set STELLAR_TESTNET_SECRET to the testnet account that pays")?;
    let signer = LocalTestnetSigner::from_secret(&secret, client.config().network)?;
    drop(secret);

    let asset: Asset = asset.parse()?;
    let request = PaymentRequest {
        destination: destination.clone(),
        money: Money::parse(asset, amount)?,
        memo: None,
        use_claimable_balance: false,
    };
    info!(from = %signer.account(), to = %request.destination, amount = %request.money, "sending");
    let hash = client.send_payment(&signer, &request).await?;
    println!("{hash}");
    Ok(())
}

/// Broadcasts `pending_broadcast` withdrawals until interrupted. Signs with
/// `STELLAR_TESTNET_SECRET`, which [`LocalTestnetSigner`] refuses on mainnet.
async fn withdrawals() -> anyhow::Result<()> {
    let pool = db_pool()
        .await?
        .context("set DATABASE_URL to run the withdrawal worker")?;
    let client = stellar_client()?
        .context("set STELLAR_CUSTODY_ACCOUNT (and STELLAR_NETWORK=testnet) first")?;
    let secret = env::var("STELLAR_TESTNET_SECRET")
        .context("set STELLAR_TESTNET_SECRET to the testnet account that pays")?;
    let signer = LocalTestnetSigner::from_secret(&secret, client.config().network)?;
    drop(secret);
    info!(from = %signer.account(), "withdrawal worker starting");

    let worker_pool = pool.clone();
    let worker = WithdrawalWorker::new(worker_pool).with_sender(Arc::new(
        StellarWithdrawalSender::new(client.clone(), Arc::new(signer)),
    ));
    let shutdown = CancellationToken::new();
    let on_signal = shutdown.clone();
    tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        on_signal.cancel();
    });

    // Wire finality polling and settlement into the withdrawals command
    let finality_shutdown = shutdown.clone();
    let finality_pool = pool.clone();
    let finality_client = client.clone();
    tokio::spawn(async move {
        use engipay_chain::stellar::broadcast::{FinalityPoller, poll_transaction_finality};
        use engipay_chain::stellar::settlement::apply_finality;
        use engipay_chain::withdrawals::PgWithdrawalStore;
        use engipay_ledger::postgres::PostgresLedgerStore;

        let poller = FinalityPoller::new();
        let store = PgWithdrawalStore::new(finality_pool.clone());
        let ledger = PostgresLedgerStore::new(finality_pool.clone());

        while !finality_shutdown.is_cancelled() {
            if let Ok(rows) = sqlx::query_as::<_, (uuid::Uuid, String)>(
                "SELECT id, tx_hash FROM withdrawals WHERE status = 'broadcast_accepted' AND tx_hash IS NOT NULL LIMIT 10"
            )
            .fetch_all(&finality_pool)
            .await {
                for (id, tx_hash) in rows {
                    let outcome = poll_transaction_finality(&finality_client, &tx_hash, &poller).await;
                    let _ = apply_finality(&store, &ledger, id, outcome).await;
                }
            }
            tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
        }
    });

    worker.run(DEFAULT_POLL_INTERVAL, shutdown).await;
    Ok(())
}

/// Manages the Dead-Letter Queue (uncredited deposits).
///
///   engipay-chain dlq list                   List pending deposits
///   engipay-chain dlq reprocess <id>         Reprocess one deposit
///   engipay-chain dlq resolve <id> "<note>"  Mark one deposit resolved
async fn dlq_command(args: &[String]) -> anyhow::Result<()> {
    let pool = db_pool()
        .await?
        .context("set DATABASE_URL to manage the DLQ")?;

    match args.first().map(String::as_str) {
        Some("list") => dlq_list(&pool).await,
        Some("reprocess") => {
            let id = args
                .get(1)
                .context("usage: dlq reprocess <id>")?
                .parse()
                .context("id must be an integer")?;
            dlq_reprocess(&pool, id).await
        }
        Some("resolve") => {
            let id = args
                .get(1)
                .context("usage: dlq resolve <id> \"<note>\"")?
                .parse()
                .context("id must be an integer")?;
            let note = args.get(2).context("usage: dlq resolve <id> \"<note>\"")?;
            dlq_resolve(&pool, id, note).await
        }
        Some(other) => bail!("unknown dlq subcommand {other:?}; try list, reprocess, or resolve"),
        None => bail!("usage: dlq <list|reprocess|resolve>"),
    }
}

async fn dlq_list(pool: &sqlx::PgPool) -> anyhow::Result<()> {
    use engipay_chain::dlq_commands;

    let rows = dlq_commands::list(pool).await?;
    if rows.is_empty() {
        println!("No pending uncredited deposits.");
        return Ok(());
    }

    println!("Pending uncredited deposits ({} total):\n", rows.len());
    for row in &rows {
        println!("  ID:         {}", row.id);
        println!("  Created:    {}", row.created_at);
        println!("  Reason:     {}", row.reason);
        println!(
            "  Reference:  {}",
            row.raw_payload["reference"].as_str().unwrap_or("?")
        );
        println!(
            "  Address:    {}",
            row.raw_payload["address"].as_str().unwrap_or("?")
        );
        println!(
            "  Amount:     {} (minor units)",
            row.raw_payload["amount_minor"].as_i64().unwrap_or(0)
        );
        println!(
            "  Asset:      {}",
            row.raw_payload["asset"].as_str().unwrap_or("?")
        );
        println!();
    }
    Ok(())
}

async fn dlq_reprocess(pool: &sqlx::PgPool, id: i64) -> anyhow::Result<()> {
    use engipay_chain::deposit_creditor::DepositCreditor;
    use engipay_chain::dlq_commands;

    info!(id, "reprocessing uncredited deposit");
    let creditor = DepositCreditor::new(pool.clone());
    dlq_commands::reprocess(pool, id, &creditor).await?;
    println!("Uncredited deposit {id} reprocessed successfully.");
    Ok(())
}

async fn dlq_resolve(pool: &sqlx::PgPool, id: i64, note: &str) -> anyhow::Result<()> {
    use engipay_chain::dlq_commands;

    info!(id, note, "marking uncredited deposit as resolved");
    dlq_commands::resolve(pool, id, note).await?;
    println!("Uncredited deposit {id} marked as resolved.");
    Ok(())
}
