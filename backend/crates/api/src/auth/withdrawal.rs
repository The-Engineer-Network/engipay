use ed25519_dalek::Verifier;
use engipay_core::{Asset, Chain};
use sha2::{Digest, Sha256};
use stellar_xdr::{
    ManageDataOp, Memo, MuxedAccount, Operation, OperationBody, Preconditions, ReadXdr,
    SequenceNumber, TimeBounds, TimePoint, Transaction, TransactionEnvelope, TransactionExt,
    Uint256, WriteXdr,
};

use super::stellar::validate_challenge;

pub const CHALLENGE_LIFETIME_SECONDS: u64 = 5 * 60;
pub const STELLAR_NETWORK_PASSPHRASE: &str = "Test SDF Network ; September 2015";

pub fn chain_name(chain: Chain) -> &'static str {
    match chain {
        Chain::Base => "base",
        Chain::Bitcoin => "bitcoin",
        Chain::Stellar => "stellar",
    }
}

pub fn requires_wallet_signature(
    amount_minor: i64,
    asset: Asset,
    threshold_whole_units: i128,
) -> Option<bool> {
    let scale = 10_i128.checked_pow(asset.decimals())?;
    let amount_minor = i128::from(amount_minor);
    let whole_units = amount_minor / scale;
    Some(
        whole_units > threshold_whole_units
            || (whole_units == threshold_whole_units && amount_minor % scale > 0),
    )
}

pub fn withdrawal_message(
    wallet: &str,
    asset: Asset,
    chain: Chain,
    amount: i64,
    estimated_network_fee: i64,
    destination: &str,
    nonce: &str,
) -> String {
    format!(
        "EngiPay withdrawal confirmation\nWallet: {wallet}\nAsset: {}\nChain: {}\nAmount (minor units): {amount}\nEstimated network fee (minor units): {estimated_network_fee}\nDestination: {destination}\nNonce: {nonce}",
        asset.symbol(),
        chain_name(chain)
    )
}

pub fn message_hash(message: &str) -> [u8; 32] {
    Sha256::digest(message.as_bytes()).into()
}

pub fn verify_evm_signature(wallet: &str, message: &str, signature: &str) -> bool {
    crate::routes::auth::siwe::recover_address(message, signature)
        .is_some_and(|recovered| recovered.eq_ignore_ascii_case(wallet))
}

pub fn build_stellar_challenge(
    wallet: &str,
    signed_message_hash: [u8; 32],
    now: u64,
) -> Option<String> {
    let public_key = stellar_strkey::ed25519::PublicKey::from_string(wallet).ok()?;
    let max_time = now.checked_add(CHALLENGE_LIFETIME_SECONDS)?;
    let manage_data = Operation {
        source_account: None,
        body: OperationBody::ManageData(ManageDataOp {
            data_name: "engipay-withdrawal".into(),
            data_value: Some(signed_message_hash.to_vec().into()),
        }),
    };
    let transaction = Transaction {
        source_account: MuxedAccount::Ed25519(Uint256(public_key.0)),
        fee: 100,
        seq_num: SequenceNumber(0),
        cond: Preconditions::Time(TimeBounds {
            min_time: TimePoint(now),
            max_time: TimePoint(max_time),
        }),
        memo: Memo::Hash(Uint256(signed_message_hash)),
        operations: vec![manage_data].try_into().ok()?,
        ext: TransactionExt::V0,
    };
    TransactionEnvelope::Tx(transaction).to_xdr().ok()
}

pub fn verify_stellar_challenge(
    wallet: &str,
    signed_message_hash: [u8; 32],
    signed_transaction: &str,
    now: u64,
) -> bool {
    let Ok(envelope) = TransactionEnvelope::from_xdr(signed_transaction) else {
        return false;
    };
    let TransactionEnvelope::TxV1(signed_envelope) = envelope else {
        return false;
    };
    let transaction = &signed_envelope.tx;

    if validate_challenge(transaction, now).is_err()
        || transaction.operations.len() != 1
        || transaction.ext != TransactionExt::V0
        || !matches!(&transaction.memo, Memo::Hash(hash) if hash.0 == signed_message_hash)
    {
        return false;
    }
    let OperationBody::ManageData(manage_data) = &transaction.operations[0].body else {
        return false;
    };
    if manage_data.data_name.to_string() != "engipay-withdrawal"
        || !manage_data
            .data_value
            .as_ref()
            .is_some_and(|value| value.iter().copied().eq(signed_message_hash))
    {
        return false;
    }

    let MuxedAccount::Ed25519(source_key) = &transaction.source_account else {
        return false;
    };
    let Ok(claimed_key) = stellar_strkey::ed25519::PublicKey::from_string(wallet) else {
        return false;
    };
    if source_key.0 != claimed_key.0 {
        return false;
    }

    let Some(transaction_hash) = stellar_transaction_hash(&signed_envelope.tx) else {
        return false;
    };
    let Ok(verifying_key) = ed25519_dalek::VerifyingKey::from_bytes(&claimed_key.0) else {
        return false;
    };

    signed_envelope.signatures.iter().any(|decorated| {
        ed25519_dalek::Signature::try_from(&decorated.signature.0[..])
            .is_ok_and(|signature| verifying_key.verify(&transaction_hash, &signature).is_ok())
    })
}

fn stellar_transaction_hash(transaction: &Transaction) -> Option<[u8; 32]> {
    let mut hasher = Sha256::new();
    hasher.update(Sha256::digest(STELLAR_NETWORK_PASSPHRASE.as_bytes()));
    hasher.update(2_u32.to_be_bytes());
    hasher.update(transaction.to_xdr().ok()?);
    Some(hasher.finalize().into())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use ed25519_dalek::Signer;
    use k256::ecdsa::SigningKey;
    use stellar_xdr::{DecoratedSignature, Signature, SignatureHint, TransactionV1Envelope};

    fn evm_sign(message: &str, key: &SigningKey) -> String {
        let (signature, recovery_id) = key
            .sign_prehash_recoverable(&crate::routes::auth::siwe::eip191_digest(message))
            .unwrap();
        let mut bytes = signature.to_bytes().to_vec();
        bytes.push(recovery_id.to_byte() + 27);
        format!("0x{}", hex::encode(bytes))
    }

    fn stellar_key() -> ([u8; 32], String) {
        let secret = [3_u8; 32];
        let signing_key = ed25519_dalek::SigningKey::from_bytes(&secret);
        let address =
            stellar_strkey::ed25519::PublicKey(signing_key.verifying_key().to_bytes()).to_string();
        (secret, address)
    }

    fn sign_stellar_challenge(xdr: &str, secret: &[u8; 32]) -> String {
        let TransactionEnvelope::Tx(transaction) = TransactionEnvelope::from_xdr(xdr).unwrap()
        else {
            panic!("expected an unsigned transaction");
        };
        let transaction_hash = stellar_transaction_hash(&transaction).unwrap();
        let signature = ed25519_dalek::SigningKey::from_bytes(secret).sign(&transaction_hash);
        TransactionEnvelope::TxV1(TransactionV1Envelope {
            tx: transaction,
            signatures: vec![DecoratedSignature {
                hint: SignatureHint([0; 4]),
                signature: Signature(signature.to_bytes().to_vec().into()),
            }]
            .try_into()
            .unwrap(),
        })
        .to_xdr()
        .unwrap()
    }

    #[test]
    fn threshold_uses_each_assets_whole_units() {
        assert_eq!(
            requires_wallet_signature(1_000_000_001, Asset::Usdc, 100),
            Some(true)
        );
        assert_eq!(
            requires_wallet_signature(1_000_000_000, Asset::Usdc, 100),
            Some(false)
        );
        assert_eq!(
            requires_wallet_signature(1_010_000_000, Asset::Xlm, 100),
            Some(true)
        );
    }

    #[test]
    fn evm_signature_for_different_withdrawal_details_is_rejected() {
        let key = SigningKey::from_slice(&[7_u8; 32]).unwrap();
        let wallet = crate::routes::auth::siwe::address_of(key.verifying_key());
        let signed = withdrawal_message(
            &wallet,
            Asset::Usdc,
            Chain::Base,
            1_000_000_001,
            25,
            "0x1111111111111111111111111111111111111111",
            "abc123",
        );
        let signature = evm_sign(&signed, &key);

        assert!(verify_evm_signature(&wallet, &signed, &signature));
        assert!(!verify_evm_signature(
            &wallet,
            &withdrawal_message(
                &wallet,
                Asset::Usdc,
                Chain::Base,
                1_000_000_002,
                25,
                "0x1111111111111111111111111111111111111111",
                "abc123",
            ),
            &signature,
        ));
    }

    #[test]
    fn stellar_signature_for_different_withdrawal_details_is_rejected() {
        let (secret, wallet) = stellar_key();
        let message = withdrawal_message(
            &wallet,
            Asset::Usdc,
            Chain::Stellar,
            1_000_000_001,
            25,
            "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF",
            "abc123",
        );
        let xdr = build_stellar_challenge(&wallet, message_hash(&message), 100).unwrap();
        let signed = sign_stellar_challenge(&xdr, &secret);

        assert!(verify_stellar_challenge(
            &wallet,
            message_hash(&message),
            &signed,
            101
        ));
        assert!(!verify_stellar_challenge(
            &wallet,
            message_hash(&message),
            &signed,
            401
        ));
        assert!(!verify_stellar_challenge(
            &wallet,
            message_hash(&withdrawal_message(
                &wallet,
                Asset::Usdc,
                Chain::Stellar,
                1_000_000_002,
                25,
                "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF",
                "abc123",
            )),
            &signed,
            101,
        ));
    }
}
