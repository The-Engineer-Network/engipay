//! Bitcoin chain integration.
//!
//! This module hosts the Bitcoin watcher and the persistence layer used to
//! track the last scanned block height so the watcher can resume after a
//! process restart.  It also exports the withdrawal sender, which signs and
//! broadcasts Bitcoin transactions while locking in-flight UTXOs so two
//! concurrent withdrawals can never spend the same coin.

pub mod confirmations;
pub mod cursor;
pub mod sender;
pub mod utxo;

pub use confirmations::{is_bitcoin_confirmed, REQUIRED_CONFIRMATIONS};
pub use cursor::{CursorError, BITCOIN_CHAIN};
pub use sender::{
    BitcoinSigner, BitcoinWithdrawalSender, SpendableUtxo, UtxoRef, DUST_THRESHOLD_SATS,
    ESTIMATED_VBYTES,
};
pub use utxo::{
    ConfirmedTransaction, DetectedUtxo, ScriptPubKey, TxOutput, Txid, UtxoWatchError, UtxoWatcher,
    sats_to_money,
};
