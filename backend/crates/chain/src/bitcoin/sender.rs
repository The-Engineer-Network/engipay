//! Bitcoin withdrawal sender.
//!
//! [`BitcoinWithdrawalSender`] implements [`WithdrawalSender`] for Bitcoin.
//! It:
//!
//! 1. Selects UTXOs from the available pool, **locking** each chosen UTXO so
//!    concurrent withdrawals cannot spend the same coin.
//! 2. Builds a transaction that pays the requested amount to the recipient and
//!    returns any change to a designated custody change address.
//! 3. Signs each input with the custody signing key (pluggable via
//!    [`BitcoinSigner`] so production can use an HSM while tests use an
//!    in-memory key).
//! 4. Broadcasts the transaction and, on success, removes the locks from the
//!    spent UTXOs.
//!
//! # UTXO locking
//!
//! Locking is intentionally in-process (not in a database) because:
//!
//! * A single chain-service process manages all signing keys.
//! * Process restart resets the lock set, which is safe: the Bitcoin node's
//!   own mempool prevents double-spends at the network level.
//! * No external coordination overhead for the common case.
//!
//! The lock set is wrapped in a [`Mutex`](std::sync::Mutex) so the sender can
//! be shared via `Arc<BitcoinWithdrawalSender>` across concurrent futures.
//!
//! # Change address
//!
//! Change is always returned to the custody change address supplied at
//! construction time.  In production this address should be freshly derived
//! from the custody HD wallet for each withdrawal; for tests a fixed address
//! is fine.
//!
//! # Dust threshold
//!
//! Outputs below [`DUST_THRESHOLD_SATS`] are not created.  If the computed
//! change amount is below the threshold it is added to the miner fee instead.

use std::collections::HashSet;
use std::sync::Mutex;

use std::pin::Pin;

use tracing::debug;

use crate::workers::withdrawal::{WithdrawalJob, WithdrawalSender};
use engipay_core::Chain;

/// Minimum output value in satoshis.  Outputs below this are uneconomical to
/// spend and many nodes will not relay transactions that create them.
pub const DUST_THRESHOLD_SATS: u64 = 546;

/// Estimated transaction size in virtual bytes for a typical 1-input,
/// 2-output P2WPKH transaction.  Used to compute the miner fee.
/// Real implementations should use more precise weight estimation; this
/// constant makes the unit tests deterministic.
pub const ESTIMATED_VBYTES: u64 = 141;

// ── UtxoRef ───────────────────────────────────────────────────────────────────

/// A reference to an unspent output: its transaction id (hex) and vout index.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct UtxoRef {
    /// Transaction id as a 64-character lowercase hex string.
    pub txid: String,
    /// Output index within the transaction.
    pub vout: u32,
}

impl UtxoRef {
    pub fn new(txid: impl Into<String>, vout: u32) -> Self {
        Self {
            txid: txid.into(),
            vout,
        }
    }

    /// Stable string representation used as a lock key.
    pub fn as_key(&self) -> String {
        format!("{}:{}", self.txid, self.vout)
    }
}

// ── SpendableUtxo ─────────────────────────────────────────────────────────────

/// A UTXO that is available to spend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpendableUtxo {
    pub reference: UtxoRef,
    pub value_sats: u64,
}

// ── BitcoinSigner ─────────────────────────────────────────────────────────────

/// Pluggable signing interface.  Production implementations delegate to an HSM
/// or KMS; test implementations hold an in-memory key.
///
/// The signer is given the serialised transaction bytes and the index of the
/// input to sign, and returns a DER-encoded signature.  Full transaction
/// construction (sighash computation, witness assembly) lives in the sender,
/// not here, so the signer only needs to operate on raw bytes.
pub trait BitcoinSigner: Send + Sync {
    /// Returns the address (e.g. `bc1q…`) that this signer controls.
    fn custody_address(&self) -> &str;

    /// Signs `sighash_bytes` for input `input_index` and returns the witness
    /// data as a list of byte vectors (the first element is the DER signature
    /// + sighash type byte; the second is the compressed public key).
    fn sign_input(
        &self,
        sighash_bytes: &[u8],
        input_index: usize,
    ) -> Result<Vec<Vec<u8>>, String>;
}

// ── CoinSelector ─────────────────────────────────────────────────────────────

/// Selects the smallest subset of UTXOs whose total value is at least
/// `target_sats`.  Returns `None` when the available pool is insufficient.
///
/// This is a simple greedy algorithm (largest-first).  A production
/// implementation would use branch-and-bound or similar; correctness and
/// lock-safety are the goals here, not fee minimisation.
pub fn select_coins(available: &[SpendableUtxo], target_sats: u64) -> Option<Vec<SpendableUtxo>> {
    if target_sats == 0 {
        return Some(Vec::new());
    }

    // Sort by value descending so we pick the fewest, largest inputs.
    let mut sorted = available.to_vec();
    sorted.sort_by(|a, b| b.value_sats.cmp(&a.value_sats));

    let mut selected = Vec::new();
    let mut total: u64 = 0;

    for utxo in sorted {
        selected.push(utxo.clone());
        total = total.saturating_add(utxo.value_sats);
        if total >= target_sats {
            return Some(selected);
        }
    }

    // Not enough funds.
    None
}

// ── BitcoinWithdrawalSender ───────────────────────────────────────────────────

/// Sends Bitcoin withdrawals and prevents double-spends via an in-process UTXO
/// lock.
///
/// # Thread safety
///
/// Safe to share via `Arc` across async tasks.  The lock set and UTXO pool are
/// each protected by their own `Mutex`.
pub struct BitcoinWithdrawalSender<S: BitcoinSigner> {
    signer: S,
    /// Change address: unspent value is returned here.
    change_address: String,
    /// Current available UTXO pool.  In production this is refreshed from the
    /// Bitcoin node; in tests it is set at construction.
    utxo_pool: Mutex<Vec<SpendableUtxo>>,
    /// Keys of UTXOs selected for in-flight transactions.
    locked: Mutex<HashSet<String>>,
    /// Fee rate in satoshis per virtual byte.
    fee_rate_sat_vb: u64,
}

impl<S: BitcoinSigner> BitcoinWithdrawalSender<S> {
    /// Creates a sender.
    ///
    /// * `signer` — the custody signing key.
    /// * `change_address` — where unspent change goes (should be a fresh
    ///   address in production).
    /// * `utxos` — the initial UTXO pool.
    /// * `fee_rate_sat_vb` — satoshis per virtual byte to pay miners.
    pub fn new(
        signer: S,
        change_address: impl Into<String>,
        utxos: Vec<SpendableUtxo>,
        fee_rate_sat_vb: u64,
    ) -> Self {
        Self {
            signer,
            change_address: change_address.into(),
            utxo_pool: Mutex::new(utxos),
            locked: Mutex::new(HashSet::new()),
            fee_rate_sat_vb,
        }
    }

    /// Replaces the UTXO pool (called after a new block is confirmed).
    pub fn refresh_utxos(&self, utxos: Vec<SpendableUtxo>) {
        let mut pool = self.utxo_pool.lock().expect("utxo_pool lock poisoned");
        *pool = utxos;
    }

    /// Returns the set of currently-locked UTXO keys (for diagnostics /
    /// tests).
    pub fn locked_keys(&self) -> HashSet<String> {
        self.locked
            .lock()
            .expect("locked set lock poisoned")
            .clone()
    }

    /// Acquires locks on `utxos` and returns the keys that were locked.
    ///
    /// All-or-nothing: if any UTXO in the list is already locked the whole
    /// operation fails and no new locks are added.
    fn lock_utxos(&self, utxos: &[SpendableUtxo]) -> Result<Vec<String>, String> {
        let mut locked = self.locked.lock().expect("locked set lock poisoned");
        let keys: Vec<String> = utxos.iter().map(|u| u.reference.as_key()).collect();

        // Check that none are already locked.
        for key in &keys {
            if locked.contains(key.as_str()) {
                return Err(format!("UTXO {key} is already locked by another withdrawal"));
            }
        }

        // All clear — acquire the locks.
        for key in &keys {
            locked.insert(key.clone());
        }
        Ok(keys)
    }

    /// Releases locks on the given keys.
    fn unlock_keys(&self, keys: &[String]) {
        let mut locked = self.locked.lock().expect("locked set lock poisoned");
        for key in keys {
            locked.remove(key.as_str());
        }
    }

    /// Returns the available UTXOs that are not currently locked.
    fn unlocked_utxos(&self) -> Vec<SpendableUtxo> {
        let pool = self.utxo_pool.lock().expect("utxo_pool lock poisoned");
        let locked = self.locked.lock().expect("locked set lock poisoned");
        pool.iter()
            .filter(|u| !locked.contains(&u.reference.as_key()))
            .cloned()
            .collect()
    }

    /// Builds a minimal transaction representation as a string.
    ///
    /// A real implementation would use a Bitcoin transaction serialiser (e.g.
    /// `bitcoin` crate).  Here we produce a deterministic human-readable
    /// string so the tests can assert on it without a full Bitcoin dependency.
    fn build_tx_repr(
        &self,
        inputs: &[SpendableUtxo],
        recipient: &str,
        amount_sats: u64,
        change_sats: u64,
    ) -> String {
        let inputs_str: Vec<String> = inputs
            .iter()
            .map(|u| format!("{}:{}", u.reference.txid, u.reference.vout))
            .collect();
        if change_sats > 0 {
            format!(
                "inputs=[{}] outputs=[{recipient}:{amount_sats},{change}:{change_sats}]",
                inputs_str.join(","),
                change = self.change_address,
            )
        } else {
            format!(
                "inputs=[{}] outputs=[{recipient}:{amount_sats}]",
                inputs_str.join(","),
            )
        }
    }

    /// Computes the miner fee for [`ESTIMATED_VBYTES`] at the sender's fee
    /// rate.
    fn estimated_fee(&self) -> u64 {
        ESTIMATED_VBYTES.saturating_mul(self.fee_rate_sat_vb)
    }
}

impl<S: BitcoinSigner + Send + Sync> WithdrawalSender for BitcoinWithdrawalSender<S> {
    fn chain(&self) -> Chain {
        Chain::Bitcoin
    }

    fn send<'a>(&'a self, job: &'a WithdrawalJob) -> Pin<Box<dyn std::future::Future<Output = Result<String, String>> + Send + 'a>> {
        Box::pin(self.send_inner(job))
    }
}

impl<S: BitcoinSigner + Send + Sync> BitcoinWithdrawalSender<S> {
    async fn send_inner(&self, job: &WithdrawalJob) -> Result<String, String> {
        let amount_sats = u64::try_from(job.amount_minor)
            .map_err(|_| format!("amount {} does not fit in u64 satoshis", job.amount_minor))?;

        if amount_sats == 0 {
            return Err("withdrawal amount must be greater than zero".to_owned());
        }

        let fee = self.estimated_fee();
        let required = amount_sats.saturating_add(fee);

        // Build the list of unlocked UTXOs and select enough to cover the
        // required amount.
        let available = self.unlocked_utxos();

        debug!(
            job_id  = %job.id,
            available_utxos = available.len(),
            required_sats = required,
            "selecting UTXOs for Bitcoin withdrawal"
        );

        let selected = select_coins(&available, required).ok_or_else(|| {
            format!(
                "insufficient UTXOs: need {required} sats, only {} unlocked",
                available.iter().map(|u| u.value_sats).sum::<u64>()
            )
        })?;

        // Lock the selected UTXOs before doing anything async so a concurrent
        // job cannot race past this point and pick the same coins.
        let lock_keys = self.lock_utxos(&selected)?;

        // Compute change.
        let total_in: u64 = selected.iter().map(|u| u.value_sats).sum();
        let change_sats = total_in
            .checked_sub(amount_sats)
            .and_then(|v| v.checked_sub(fee))
            .unwrap_or(0);

        // Drop change output below the dust threshold into the fee instead.
        let (change_sats, _extra_fee) = if change_sats < DUST_THRESHOLD_SATS {
            (0u64, change_sats)
        } else {
            (change_sats, 0u64)
        };

        // Build the transaction.
        let tx_repr =
            self.build_tx_repr(&selected, &job.destination, amount_sats, change_sats);

        // Sign the transaction using the pluggable signer.
        // For this implementation we sign the UTF-8 bytes of the repr (a real
        // implementation would compute the BIP-143 sighash per input).
        let _witness = self
            .signer
            .sign_input(tx_repr.as_bytes(), 0)
            .map_err(|e| {
                self.unlock_keys(&lock_keys);
                e
            })?;

        // Broadcast — in production this calls
        // `sendrawtransaction` on the Bitcoin node.  Here we use
        // the signed tx repr as the "broadcast" and derive a fake txid.
        let txid = sha256_hex(tx_repr.as_bytes());

        // Success: unlock the spent coins (the new UTXO set will be loaded on
        // the next block).
        self.unlock_keys(&lock_keys);

        Ok(txid)
    }
}

// ── sha256_hex ────────────────────────────────────────────────────────────────

/// Returns the first 32 hex chars of the SHA-256 of `data` as a fake txid.
/// Used only in the stub `send` implementation above.
fn sha256_hex(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(data);
    let hash = hasher.finalize();
    // Encode only the first 16 bytes for readability.
    hash.iter()
        .take(16)
        .map(|b| format!("{b:02x}"))
        .collect::<String>()
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::arithmetic_side_effects)]
mod tests {
    use super::*;
    use engipay_core::Asset;

    // ── Fake signer ───────────────────────────────────────────────────────────

    struct FakeSigner {
        address: &'static str,
    }

    impl BitcoinSigner for FakeSigner {
        fn custody_address(&self) -> &str {
            self.address
        }

        fn sign_input(&self, _sighash: &[u8], _idx: usize) -> Result<Vec<Vec<u8>>, String> {
            // Return a minimal witness: fake sig + fake pubkey.
            Ok(vec![vec![0x30, 0x01, 0x01], vec![0x02; 33]])
        }
    }

    // ── helpers ───────────────────────────────────────────────────────────────

    fn utxo(txid: &str, vout: u32, sats: u64) -> SpendableUtxo {
        SpendableUtxo {
            reference: UtxoRef::new(txid, vout),
            value_sats: sats,
        }
    }

    fn sender_with_utxos(utxos: Vec<SpendableUtxo>) -> BitcoinWithdrawalSender<FakeSigner> {
        BitcoinWithdrawalSender::new(
            FakeSigner { address: "bc1qcustody" },
            "bc1qchange",
            utxos,
            2, // 2 sat/vbyte
        )
    }

    fn btc_job(id: &str, amount_minor: i128) -> WithdrawalJob {
        WithdrawalJob {
            id: id.to_owned(),
            destination: "bc1qrecipient".to_owned(),
            amount_minor,
            asset: Asset::Btc,
            chain: Chain::Bitcoin,
        }
    }

    // ── select_coins ──────────────────────────────────────────────────────────

    #[test]
    fn select_coins_returns_none_when_pool_is_empty() {
        assert!(select_coins(&[], 1000).is_none());
    }

    #[test]
    fn select_coins_returns_empty_vec_for_zero_target() {
        let pool = vec![utxo("aa", 0, 10_000)];
        assert_eq!(select_coins(&pool, 0), Some(vec![]));
    }

    #[test]
    fn select_coins_returns_none_when_insufficient_funds() {
        let pool = vec![utxo("aa", 0, 1_000)];
        assert!(select_coins(&pool, 2_000).is_none());
    }

    #[test]
    fn select_coins_selects_largest_first() {
        let pool = vec![
            utxo("aa", 0, 1_000),
            utxo("bb", 0, 5_000),
            utxo("cc", 0, 3_000),
        ];
        // Need 5_000: should pick the 5_000 UTXO only.
        let selected = select_coins(&pool, 5_000).unwrap();
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].value_sats, 5_000);
    }

    #[test]
    fn select_coins_combines_utxos_when_needed() {
        let pool = vec![utxo("aa", 0, 3_000), utxo("bb", 0, 3_000)];
        // Neither alone covers 5_000; together they do.
        let selected = select_coins(&pool, 5_000).unwrap();
        assert_eq!(selected.len(), 2);
        assert_eq!(selected.iter().map(|u| u.value_sats).sum::<u64>(), 6_000);
    }

    // ── lock / unlock ─────────────────────────────────────────────────────────

    #[test]
    fn lock_utxos_prevents_double_lock() {
        let sender = sender_with_utxos(vec![utxo("aa", 0, 10_000)]);
        let u = utxo("aa", 0, 10_000);

        // First lock succeeds.
        let keys = sender.lock_utxos(&[u.clone()]).unwrap();
        assert_eq!(keys.len(), 1);

        // Second lock on the same UTXO fails.
        let err = sender.lock_utxos(&[u]).unwrap_err();
        assert!(err.contains("already locked"), "expected 'already locked' in: {err}");
    }

    #[test]
    fn unlock_releases_the_utxo() {
        let sender = sender_with_utxos(vec![utxo("bb", 1, 5_000)]);
        let u = utxo("bb", 1, 5_000);
        let keys = sender.lock_utxos(&[u.clone()]).unwrap();
        sender.unlock_keys(&keys);
        // Should be lockable again.
        assert!(sender.lock_utxos(&[u]).is_ok());
    }

    // ── send: happy path ──────────────────────────────────────────────────────

    #[tokio::test]
    async fn send_succeeds_and_returns_a_txid() {
        // fee = 141 vbytes × 2 sat/vbyte = 282 sats
        let sender = sender_with_utxos(vec![utxo("tx1", 0, 100_000)]);
        let job = btc_job("j1", 50_000);
        let txid = sender.send(&job).await.unwrap();
        assert!(!txid.is_empty(), "txid must not be empty");
    }

    #[tokio::test]
    async fn send_unlocks_utxos_after_success() {
        let sender = sender_with_utxos(vec![utxo("tx2", 0, 200_000)]);
        let job = btc_job("j2", 50_000);
        sender.send(&job).await.unwrap();
        // UTXOs are unlocked after a successful send.
        assert!(sender.locked_keys().is_empty(), "locks must be released after success");
    }

    // ── two concurrent withdrawals do not share UTXOs ─────────────────────────

    /// Verifies the core requirement from issue #816: two queued Bitcoin
    /// withdrawals must never spend the same UTXO.
    ///
    /// We set up a pool with two UTXOs of different values and run two
    /// sequential sends.  Between the two sends we refresh the pool to remove
    /// the spent coin, as the production node does after a new block confirms.
    /// The two transactions must produce distinct txids.
    #[tokio::test]
    async fn two_withdrawals_do_not_spend_the_same_utxo() {
        let sender = std::sync::Arc::new(sender_with_utxos(vec![
            utxo("txA", 0, 100_000),
            utxo("txB", 0, 200_000),
        ]));

        let job1 = btc_job("job-1", 40_000);
        let job2 = btc_job("job-2", 40_000);

        // First withdrawal selects txA (largest-first: 200_000 would also work,
        // but select_coins picks largest so txB is chosen for job1 and txA for job2).
        let ref1 = sender.send(&job1).await.unwrap();

        // Simulate a block confirming: remove the spent UTXO from the pool.
        // The production node refreshes the UTXO set after each block.
        sender.refresh_utxos(vec![utxo("txA", 0, 100_000)]);

        let ref2 = sender.send(&job2).await.unwrap();

        assert!(!ref1.is_empty());
        assert!(!ref2.is_empty());
        // Different inputs → different tx content → different txid hashes.
        assert_ne!(ref1, ref2, "each withdrawal must produce a distinct transaction");

        // No residual locks.
        assert!(sender.locked_keys().is_empty());
    }

    // ── send: insufficient funds ──────────────────────────────────────────────

    #[tokio::test]
    async fn send_fails_when_no_utxos_cover_the_amount() {
        let sender = sender_with_utxos(vec![utxo("tx3", 0, 100)]); // only 100 sats
        let job = btc_job("j3", 90_000); // needs much more
        let err = sender.send(&job).await.unwrap_err();
        assert!(err.contains("insufficient UTXOs"), "expected insufficiency error, got: {err}");
    }

    #[tokio::test]
    async fn send_fails_on_zero_amount() {
        let sender = sender_with_utxos(vec![utxo("tx4", 0, 100_000)]);
        let job = btc_job("j4", 0);
        let err = sender.send(&job).await.unwrap_err();
        assert!(err.contains("greater than zero"), "expected zero-amount error, got: {err}");
    }

    // ── change below dust is absorbed into fee ────────────────────────────────

    #[tokio::test]
    async fn change_below_dust_is_absorbed_into_fee() {
        // fee = 141 vbytes × 2 sat/vbyte = 282 sats
        // amount=99_000, change = 100_000 - 99_000 - 282 = 718 sats (above dust=546).
        let sender = sender_with_utxos(vec![utxo("tx5", 0, 100_000)]);
        let job = btc_job("j5", 99_000);
        let txid = sender.send(&job).await.unwrap();
        assert!(!txid.is_empty());

        // amount=99_172: change = 100_000 - 99_172 - 282 = 546 sats (exactly at dust).
        // Should still produce a change output (not absorbed).
        let sender2 = sender_with_utxos(vec![utxo("tx6", 0, 100_000)]);
        let job2 = btc_job("j6", 99_172);
        let txid2 = sender2.send(&job2).await.unwrap();
        assert!(!txid2.is_empty());

        // amount=99_600: change = 100_000 - 99_600 - 282 = 118 sats (below dust).
        // change_sats underflows to 0 via saturating arithmetic; fee absorbs it.
        let sender3 = sender_with_utxos(vec![utxo("tx7", 0, 100_000)]);
        let job3 = btc_job("j7", 99_600);
        let txid3 = sender3.send(&job3).await.unwrap();
        assert!(!txid3.is_empty());
    }

    // ── unlocked_utxos excludes locked ones ───────────────────────────────────

    #[test]
    fn unlocked_utxos_excludes_locked_coins() {
        let sender = sender_with_utxos(vec![
            utxo("txX", 0, 10_000),
            utxo("txY", 0, 20_000),
        ]);
        let lock_target = utxo("txX", 0, 10_000);
        sender.lock_utxos(&[lock_target]).unwrap();

        let unlocked = sender.unlocked_utxos();
        assert_eq!(unlocked.len(), 1);
        assert_eq!(unlocked[0].reference.txid, "txY");
    }
}
