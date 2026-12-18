-- Sessions table for multi-device session management
-- Records every token issued and allows users to revoke specific sessions

CREATE TABLE IF NOT EXISTS sessions (
  id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
  user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  
  -- Device and location metadata
  device_label TEXT,
  user_agent TEXT,
  ip_address INET,
  ip_country CHAR(2), -- ISO 3166-1 alpha-2 country code
  
  -- Session lifecycle
  created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
  last_used_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
  expires_at TIMESTAMPTZ NOT NULL,
  revoked_at TIMESTAMPTZ,
  
  -- Token identifiers (JTI from JWT)
  access_token_jti UUID NOT NULL UNIQUE,
  refresh_token_jti UUID UNIQUE,
  
  CONSTRAINT sessions_user_id_idx FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE
);

-- Index for fast session lookup by user
CREATE INDEX sessions_user_id_idx ON sessions(user_id);

-- Index for token-based lookups
CREATE INDEX sessions_access_token_jti_idx ON sessions(access_token_jti);
CREATE INDEX sessions_refresh_token_jti_idx ON sessions(refresh_token_jti) WHERE refresh_token_jti IS NOT NULL;

-- Index for cleanup of expired sessions
CREATE INDEX sessions_expires_at_idx ON sessions(expires_at) WHERE revoked_at IS NULL;

-- Prevent indexing revoked sessions in active queries
CREATE INDEX sessions_active_idx ON sessions(user_id, created_at DESC) 
  WHERE revoked_at IS NULL AND expires_at > NOW();

COMMENT ON TABLE sessions IS 'Active and revoked user sessions for multi-device management';
COMMENT ON COLUMN sessions.device_label IS 'User-friendly device label (e.g., "iPhone 14", "Chrome on Windows")';
COMMENT ON COLUMN sessions.user_agent IS 'Raw User-Agent header for device fingerprinting';
COMMENT ON COLUMN sessions.ip_address IS 'IP address from which the session was created';
COMMENT ON COLUMN sessions.ip_country IS 'Two-letter country code derived from IP address';
COMMENT ON COLUMN sessions.access_token_jti IS 'JWT ID (jti) of the access token for revocation checks';
COMMENT ON COLUMN sessions.refresh_token_jti IS 'JWT ID (jti) of the refresh token (nullable for sessions without refresh)';
COMMENT ON COLUMN sessions.last_used_at IS 'Last time this session made a request (updated on token refresh)';
COMMENT ON COLUMN sessions.revoked_at IS 'When the session was explicitly revoked (NULL = active)';
