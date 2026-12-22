//! Bitcoin transaction building and broadcasting for withdrawals.
//!
//! # Coin Selection Strategy
//!
//! This implementation uses **largest-first** coin selection: UTXOs are sorted
//! by value (descending) and selected until the target amount + estimated fee
//! is covered. This strategy:
//! - Minimizes UTXO fragmentation
//! - Is deterministic and easy to test
//! - Works well for typical withdrawal patterns
//!
//! # Change Handling
//!
//! Change is returned to a designated change address provided at sender
//! construction. If the change amount is below the dust threshold (546 sats),
//! it is added to the fee rather than creating an uneconomical output.
//!
//! # Fee Policy
//!
//! Fees are calculated as: `tx_size_bytes * sats_per_byte`. The rate defaults
//! to 2 sat/byte (testnet-appropriate) and can be configured. Production
//! deployments should query mempool.space or a similar API for dynamic rates.
//!
//! # Confirmation Tracking
//!
//! Transactions are tracked until they reach 2 confirmations, at which point
//! the ledger hold is released or the withdrawal is settled.
//!
//! # Signing
//!
//! Transactions are signed with a descriptor wallet loaded from configuration
//! (a `wpkh(...)` or `tr(...)` descriptor). Private key material is never
//! hardcoded in source and is never logged. The signer refuses mainnet
//! transactions unless mainnet is explicitly enabled in configuration.

use std::fmt;
use std::str::FromStr;

use bitcoin::absolute::LockTime;
use bitcoin::secp256k1::{All, Secp256k1, SecretKey};
use bitcoin::sighash::SighashCache;
use bitcoin::transaction::Version;
use bitcoin::{Address, Network, OutPoint, ScriptBuf, Sequence, Transaction, TxIn, TxOut, Witness};
use engipay_core::{Asset, Money};
use uuid::Uuid;
use thiserror::Error;
use tracing::info;

use super::Txid;
use super::esplora::BitcoinEsploraClient;
use super::utxo::UtxoWatcher;
use crate::ChainError;
use crate::withdrawals::{StatusUpdate, WithdrawalError, WithdrawalStatus, WithdrawalStore};

/// Minimum output value (dust threshold) in satoshis.
/// Outputs below this are uneconomical and should not be created.
const DUST_THRESHOLD: u64 = 546;

/// Default fee rate in satoshis per byte (testnet-appropriate).
const DEFAULT_FEE_RATE: u64 = 2;

/// Estimated transaction size in bytes for fee calculation.
/// Based on: 1 input (~148 bytes) + 2 outputs (~68 bytes) + overhead (~10 bytes).
/// This is a conservative estimate; actual size varies by input/output types.
const ESTIMATED_TX_SIZE: u64 = 226;

/// Error type for Bitcoin transaction operations.
#[derive(Debug, Error)]
pub enum BitcoinSenderError {
    #[error("mainnet operations are not supported by the local test signer")]
    MainnetRefused,

    #[error(
        "insufficient funds: need {needed} sats (including {fee} sats fee), have {available} sats"
    )]
    InsufficientFunds {
        needed: u64,
        fee: u64,
        available: u64,
    },

    #[error("invalid destination address: {0}")]
    InvalidAddress(String),

    #[error("transaction building failed: {0}")]
    BuildFailed(String),

    #[error("broadcast failed: {0}")]
    BroadcastFailed(String),

    #[error("Bitcoin broadcast endpoint is temporarily unavailable: {0}")]
    BroadcastUnavailable(String),

    #[error("Bitcoin transaction was rejected by the network: {0}")]
    BroadcastRejected(String),

    #[error("RPC error: {0}")]
    RpcError(String),

    #[error("no UTXOs available for coin selection")]
    NoUtxos,

    #[error("withdrawal {id} is {status}, not awaiting Bitcoin broadcast")]
    WithdrawalNotPending { id: Uuid, status: WithdrawalStatus },

    #[error("withdrawal {id} does not match the requested Bitcoin amount or destination")]
    WithdrawalRequestMismatch { id: Uuid },

    #[error("withdrawal {id} already records transaction {existing}, not prepared transaction {prepared}")]
    ExistingTransactionMismatch {
        id: Uuid,
        existing: String,
        prepared: String,
    },

    #[error("withdrawal {id} already records fee {existing}, not prepared fee {prepared}")]
    ExistingFeeMismatch {
        id: Uuid,
        existing: Money,
        prepared: Money,
    },

    #[error("Esplora accepted transaction {txid}, but its withdrawal record could not be saved: {reason}")]
    BroadcastRecordFailed { txid: String, reason: String },

    #[error("withdrawal persistence failed: {0}")]
    WithdrawalStore(String),
}

/// A Bitcoin UTXO available for spending.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Utxo {
    /// Transaction ID containing this output.
    pub txid: Txid,
    /// Output index (vout).
    pub vout: u32,
    /// Value in satoshis.
    pub value_sats: u64,
    /// Confirmation count.
    pub confirmations: u32,
}

/// A Bitcoin withdrawal request from the ledger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WithdrawalRequest {
    /// Destination address (P2PKH, P2WPKH, P2SH, or bech32).
    pub destination: String,
    /// Amount to send in satoshis (excluding fee).
    pub amount_sats: u64,
    /// Optional memo for record-keeping (not included in transaction).
    pub memo: Option<String>,
}

impl WithdrawalRequest {
    /// Creates a new withdrawal request.
    pub fn new(destination: String, amount: Money) -> Result<Self, BitcoinSenderError> {
        if amount.asset != Asset::Btc {
            return Err(BitcoinSenderError::BuildFailed(
                "withdrawal asset must be BTC".to_owned(),
            ));
        }

        // Money stores BTC in satoshis (minor units).
        let amount_sats = u64::try_from(amount.minor)
            .map_err(|_| BitcoinSenderError::BuildFailed("amount out of range".to_owned()))?;

        if amount_sats == 0 {
            return Err(BitcoinSenderError::BuildFailed(
                "amount must be positive".to_owned(),
            ));
        }

        Ok(Self {
            destination,
            amount_sats,
            memo: None,
        })
    }

    /// Attaches a memo to the withdrawal request.
    pub fn with_memo(mut self, memo: String) -> Self {
        self.memo = Some(memo);
        self
    }
}

/// A prepared (signed) Bitcoin transaction ready for broadcast.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedTransaction {
    /// The transaction hash (TXID).
    pub txid: Txid,
    /// Raw transaction bytes (serialized, signed).
    pub raw_tx: Vec<u8>,
    /// Fee paid in satoshis.
    pub fee_sats: u64,
    /// Inputs used.
    pub inputs: Vec<Utxo>,
    /// Change amount in satoshis (0 if no change output).
    pub change_sats: u64,
}

/// Bitcoin network type for signer validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BitcoinNetwork {
    Mainnet,
    Testnet,
    Regtest,
}

impl BitcoinNetwork {
    fn to_bitcoin(self) -> Network {
        match self {
            BitcoinNetwork::Mainnet => Network::Bitcoin,
            BitcoinNetwork::Testnet => Network::Testnet,
            BitcoinNetwork::Regtest => Network::Regtest,
        }
    }
}

/// Configuration for the descriptor-wallet signer.
///
/// The descriptor is loaded from configuration (e.g. an environment variable or
/// secret store) and must never be hardcoded in source. Private key material is
/// held only in memory and is never logged.
#[derive(Clone)]
pub struct DescriptorSignerConfig {
    /// Network the signer operates on.
    pub network: BitcoinNetwork,
    /// A `wpkh(...)` or `tr(...)` descriptor containing the signing key.
    pub descriptor: String,
    /// Explicit opt-in required to sign mainnet transactions.
    pub allow_mainnet: bool,
}

impl fmt::Debug for DescriptorSignerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Never expose descriptor contents (which may contain private keys).
        f.debug_struct("DescriptorSignerConfig")
            .field("network", &self.network)
            .field("descriptor", &"<redacted>")
            .field("allow_mainnet", &self.allow_mainnet)
            .finish()
    }
}

/// A real signer backed by a single-key `wpkh(...)` or `tr(...)` descriptor.
///
/// Only the signing key is retained; the descriptor string is dropped after
/// parsing so private key material is not kept around in plain text.
pub struct DescriptorSigner {
    network: BitcoinNetwork,
    allow_mainnet: bool,
    secp: Secp256k1<All>,
    secret_key: SecretKey,
    /// Script pubkey of the wallet's own outputs (used for change).
    wallet_script: ScriptBuf,
    /// Whether the descriptor is a taproot (`tr`) descriptor.
    is_taproot: bool,
}

impl fmt::Debug for DescriptorSigner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DescriptorSigner")
            .field("network", &self.network)
            .field("allow_mainnet", &self.allow_mainnet)
            .field("is_taproot", &self.is_taproot)
            .finish()
    }
}

impl DescriptorSigner {
    /// Builds a signer from configuration.
    ///
    /// Accepts a `wpkh(<WIF or hex key>)` or `tr(<WIF or hex key>)` descriptor.
    /// Mainnet is refused unless `allow_mainnet` is explicitly set.
    pub fn from_config(config: DescriptorSignerConfig) -> Result<Self, BitcoinSenderError> {
        if config.network == BitcoinNetwork::Mainnet && !config.allow_mainnet {
            return Err(BitcoinSenderError::MainnetRefused);
        }

        let descriptor = config.descriptor.trim();
        let (is_taproot, inner) = if let Some(rest) = descriptor.strip_prefix("wpkh(") {
            (false, rest)
        } else if let Some(rest) = descriptor.strip_prefix("tr(") {
            (true, rest)
        } else {
            return Err(BitcoinSenderError::BuildFailed(
                "descriptor must be a wpkh(...) or tr(...) descriptor".to_owned(),
            ));
        };

        let key_str = inner
            .strip_suffix(')')
            .ok_or_else(|| BitcoinSenderError::BuildFailed("malformed descriptor".to_owned()))?
            .trim();

        let secret_key = parse_secret_key(key_str, config.network)?;
        let secp = Secp256k1::new();
        let public_key = bitcoin::PublicKey::new(secret_key.public_key(&secp));

        let wallet_script = if is_taproot {
            let internal = bitcoin::key::UntweakedPublicKey::from_keypair(
                &bitcoin::key::Keypair::from_secret_key(&secp, &secret_key),
            );
            let (output_key, _parity) = internal.tap_tweak(&secp, None).into_inner();
            ScriptBuf::new_p2tr(&secp, output_key, None)
        } else {
            ScriptBuf::new_p2wpkh(&public_key.wpubkey_hash().ok_or_else(|| {
                BitcoinSenderError::BuildFailed("invalid public key for wpkh".to_owned())
            })?)
        };

        Ok(Self {
            network: config.network,
            allow_mainnet: config.allow_mainnet,
            secp,
            secret_key,
            wallet_script,
            is_taproot,
        })
    }

    /// Returns the wallet's own script pubkey (used for change outputs).
    pub fn wallet_script(&self) -> &ScriptBuf {
        &self.wallet_script
    }

    /// Signs a transaction spending the given inputs to the given outputs.
    ///
    /// `inputs` must be UTXOs owned by this wallet. Returns the signed
    /// transaction ready for broadcast.
    pub fn sign_transaction(
        &self,
        inputs: &[Utxo],
        outputs: Vec<TxOut>,
    ) -> Result<Transaction, BitcoinSenderError> {
        if self.network == BitcoinNetwork::Mainnet && !self.allow_mainnet {
            return Err(BitcoinSenderError::MainnetRefused);
        }

        let tx_inputs: Vec<TxIn> = inputs
            .iter()
            .map(|u| TxIn {
                previous_output: OutPoint {
                    txid: bitcoin::Txid::from_str(&u.txid.to_string()).map_err(|e| {
                        BitcoinSenderError::BuildFailed(format!("invalid input txid: {e}"))
                    })?,
                    vout: u.vout,
                },
                script_sig: ScriptBuf::new(),
                sequence: Sequence::ENABLE_RBF_NO_LOCKTIME,
                witness: Witness::new(),
            })
            .collect();

        let mut tx = Transaction {
            version: Version::TWO,
            lock_time: LockTime::ZERO,
            input: tx_inputs,
            output: outputs,
        };

        let prevouts: Vec<TxOut> = inputs
            .iter()
            .map(|u| TxOut {
                value: bitcoin::Amount::from_sat(u.value_sats),
                script_pubkey: self.wallet_script.clone(),
            })
            .collect();

        let mut sighash_cache = SighashCache::new(&tx);
        let mut witnesses = Vec::with_capacity(inputs.len());

        for (index, _utxo) in inputs.iter().enumerate() {
            let sighash = if self.is_taproot {
                sighash_cache
                    .taproot_key_spend_signature_hash(
                        index,
                        &bitcoin::sighash::Prevouts::All(&prevouts),
                        bitcoin::TapSighashType::Default,
                    )
                    .map_err(|e| BitcoinSenderError::BuildFailed(format!("sighash: {e}")))?
            } else {
                sighash_cache
                    .p2wpkh_signature_hash(
                        index,
                        &self.wallet_script,
                        bitcoin::Amount::from_sat(inputs[index].value_sats),
                        bitcoin::EcdsaSighashType::All,
                    )
                    .map_err(|e| BitcoinSenderError::BuildFailed(format!("sighash: {e}")))?
            };

            let mut witness = Witness::new();
            if self.is_taproot {
                let keypair = bitcoin::key::Keypair::from_secret_key(&self.secp, &self.secret_key);
                let msg = bitcoin::secp256k1::Message::from_digest(sighash.to_byte_array());
                let sig = self.secp.sign_schnorr_no_aux_rand(&msg, &keypair);
                witness.push(sig.as_ref());
            } else {
                let msg = bitcoin::secp256k1::Message::from_digest(sighash.to_byte_array());
                let sig = self.secp.sign_ecdsa(&msg, &self.secret_key);
                let mut sig_bytes = sig.serialize_der().to_vec();
                sig_bytes.push(bitcoin::EcdsaSighashType::All as u8);
                let pubkey = bitcoin::PublicKey::new(self.secret_key.public_key(&self.secp));
                witness.push(sig_bytes);
                witness.push(pubkey.to_bytes());
            }
            witnesses.push(witness);
        }

        for (input, witness) in tx.input.iter_mut().zip(witnesses) {
            input.witness = witness;
        }

        Ok(tx)
    }
}

/// Parses a secret key from either a WIF string or a 32-byte hex string.
fn parse_secret_key(key_str: &str, network: BitcoinNetwork) -> Result<SecretKey, BitcoinSenderError> {
    if let Ok(wif) = bitcoin::PrivateKey::from_wif(key_str) {
        if wif.network != network.to_bitcoin() {
            return Err(BitcoinSenderError::BuildFailed(
                "descriptor key network does not match configured network".to_owned(),
            ));
        }
        return Ok(wif.inner);
    }

    let bytes = hex::decode(key_str)
        .map_err(|_| BitcoinSenderError::BuildFailed("invalid descriptor key".to_owned()))?;
    SecretKey::from_slice(&bytes)
        .map_err(|_| BitcoinSenderError::BuildFailed("invalid descriptor key".to_owned()))
}

/// Result of coin selection.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct CoinSelection {
    /// UTXOs selected to cover amount + fee.
    selected: Vec<Utxo>,
    /// Total value of selected UTXOs.
    total_value: u64,
    /// Estimated fee in satoshis.
    fee: u64,
    /// Change to return (0 if below dust threshold).
    change: u64,
}

/// Selects UTXOs using largest-first strategy.
///
/// Returns [`CoinSelection`] with the selected UTXOs and calculated fee/change,
/// or an error if funds are insufficient.
fn select_coins(
    mut available: Vec<Utxo>,
    target: u64,
    fee_rate: u64,
) -> Result<CoinSelection, BitcoinSenderError> {
    if available.is_empty() {
        return Err(BitcoinSenderError::NoUtxos);
    }

    // Sort UTXOs largest-first for optimal selection.
    available.sort_by_key(|a| std::cmp::Reverse(a.value_sats));

    let estimated_fee = ESTIMATED_TX_SIZE
        .checked_mul(fee_rate)
        .ok_or_else(|| BitcoinSenderError::BuildFailed("fee overflow".to_owned()))?;
    let total_needed = target
        .checked_add(estimated_fee)
        .ok_or_else(|| BitcoinSenderError::BuildFailed("amount overflow".to_owned()))?;

    let mut selected = Vec::new();
    let mut accumulated = 0u64;

    for utxo in available {
        selected.push(utxo.clone());
        accumulated = accumulated.checked_add(utxo.value_sats).ok_or_else(|| {
            BitcoinSenderError::BuildFailed("accumulated value overflow".to_owned())
        })?;

        if accumulated >= total_needed {
            // Calculate actual change after fee.
            let change_before_dust = accumulated
                .saturating_sub(target)
                .saturating_sub(estimated_fee);

            let (change, fee) = if change_before_dust < DUST_THRESHOLD {
                // Fold dust change into the fee.
                (0, accumulated.saturating_sub(target))
            } else {
                (change_before_dust, estimated_fee)
            };

            return Ok(CoinSelection {
                selected,
                total_value: accumulated,
                fee,
                change,
            });
        }
    }

    Err(BitcoinSenderError::InsufficientFunds {
        needed: total_needed,
        fee: estimated_fee,
        available: accumulated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Test-only key material generated for regtest; never used on mainnet.
    const TEST_WIF: &str = "cMahea7zqjxrtgAbB7LSGbcQUr1uX1ojuat9jZodMN87JcbXMTcA";

    fn test_signer() -> DescriptorSigner {
        DescriptorSigner::from_config(DescriptorSignerConfig {
            network: BitcoinNetwork::Regtest,
            descriptor: format!("wpkh({TEST_WIF})"),
            allow_mainnet: false,
        })
        .expect("valid regtest signer")
    }

    #[test]
    fn refuses_mainnet_without_opt_in() {
        let err = DescriptorSigner::from_config(DescriptorSignerConfig {
            network: BitcoinNetwork::Mainnet,
            descriptor: format!("wpkh({TEST_WIF})"),
            allow_mainnet: false,
        })
        .unwrap_err();
        assert!(matches!(err, BitcoinSenderError::MainnetRefused));
    }

    #[test]
    fn signs_valid_wpkh_transaction() {
        let signer = test_signer();
        let utxo = Utxo {
            txid: Txid::from_str(
                "0000000000000000000000000000000000000000000000000000000000000001",
            )
            .unwrap(),
            vout: 0,
            value_sats: 100_000,
            confirmations: 1,
        };

        let dest = Address::from_str("bcrt1qw508d6qejxtdg4y5r3zarvary0c5xw7kygt080")
            .unwrap()
            .require_network(Network::Regtest)
            .unwrap();

        let outputs = vec![TxOut {
            value: bitcoin::Amount::from_sat(50_000),
            script_pubkey: dest.script_pubkey(),
        }];

        let tx = signer.sign_transaction(&[utxo], outputs).unwrap();
        assert_eq!(tx.input.len(), 1);
        assert!(!tx.input[0].witness.is_empty());

        // Verify the signature against the sighash.
        let prevout = TxOut {
            value: bitcoin::Amount::from_sat(100_000),
            script_pubkey: signer.wallet_script().clone(),
        };
        let mut cache = SighashCache::new(&tx);
        let sighash = cache
            .p2wpkh_signature_hash(0, &prevout.script_pubkey, prevout.value, bitcoin::EcdsaSighashType::All)
            .unwrap();
        let msg = bitcoin::secp256k1::Message::from_digest(sighash.to_byte_array());
        let sig_bytes = tx.input[0].witness.nth(0).unwrap();
        let sig = bitcoin::secp256k1::ecdsa::Signature::from_der(&sig_bytes[..sig_bytes.len() - 1])
            .unwrap();
        let pubkey = bitcoin::PublicKey::from_slice(tx.input[0].witness.nth(1).unwrap()).unwrap();
        signer
            .secp
            .verify_ecdsa(&msg, &sig, &pubkey.inner)
            .expect("signature must verify");
    }
}
