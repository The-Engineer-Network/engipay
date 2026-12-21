CREATE TABLE withdrawal_signature_nonces (
    nonce        TEXT        PRIMARY KEY,
    user_id      UUID        NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    message_hash BYTEA       NOT NULL CHECK (octet_length(message_hash) = 32),
    created_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
    expires_at   TIMESTAMPTZ NOT NULL,
    consumed_at  TIMESTAMPTZ
);

CREATE INDEX idx_withdrawal_signature_nonces_expires_at
    ON withdrawal_signature_nonces (expires_at);

COMMENT ON TABLE withdrawal_signature_nonces IS
    'Short-lived, single-use approvals bound to the exact withdrawal details and authenticated user.';
