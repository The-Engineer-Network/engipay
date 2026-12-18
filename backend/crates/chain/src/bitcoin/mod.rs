//! Bitcoin chain integration.
//!
//! This module hosts the Bitcoin watcher and the persistence layer used to
//! track the last scanned block height so the watcher can resume after a
//! process restart.

pub mod confirmations;
pub mod cursor;
pub mod esplora;
pub mod sender;
pub mod utxo;

pub use confirmations::{
    DEFAULT_MEMPOOL_DROP_WINDOW, DEFAULT_POLL_INTERVAL as BITCOIN_FINALITY_POLL_INTERVAL,
    EsploraClient, MIN_BITCOIN_CONFIRMATIONS, TxStatus as BitcoinTxStatus, is_bitcoin_confirmed,
};
pub use cursor::{BITCOIN_CHAIN_ID, BitcoinCursor, BitcoinCursorError};
pub use sender::{
    BitcoinNetwork, BitcoinSenderError, BitcoinSigner, BitcoinWithdrawalSender, LocalTestSigner,
    PreparedTransaction, SenderConfig, Utxo, WithdrawalRequest,
};
pub use esplora::BitcoinEsploraClient;
pub use utxo::{
    ConfirmedTransaction, DetectedUtxo, ScriptPubKey, TxOutput, Txid, UtxoWatchError, UtxoWatcher,
    sats_to_money,
};
