-- Migration: Add session management
-- Issue: #873
-- Description: Create sessions table for tracking user sessions with device information

-- Create sessions table
CREATE TABLE IF NOT EXISTS sessions (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    token_hash VARCHAR(255) NOT NULL UNIQUE,
    device_name VARCHAR(255),
    device_type VARCHAR(50), -- 'desktop', 'mobile', 'tablet'
    browser VARCHAR(100),
    os VARCHAR(100),
    ip_address INET,
    user_agent TEXT,
    last_activity_at TIMESTAMP WITH TIME ZONE DEFAULT CURRENT_TIMESTAMP,
    created_at TIMESTAMP WITH TIME ZONE DEFAULT CURRENT_TIMESTAMP,
    expires_at TIMESTAMP WITH TIME ZONE NOT NULL,
    is_active BOOLEAN DEFAULT true
);

-- Create indexes for performance
CREATE INDEX idx_sessions_user_id ON sessions(user_id);
CREATE INDEX idx_sessions_token_hash ON sessions(token_hash);
CREATE INDEX idx_sessions_last_activity ON sessions(last_activity_at);
CREATE INDEX idx_sessions_expires_at ON sessions(expires_at);
CREATE INDEX idx_sessions_active ON sessions(user_id, is_active) WHERE is_active = true;

-- Create function to automatically deactivate expired sessions
CREATE OR REPLACE FUNCTION deactivate_expired_sessions()
RETURNS TRIGGER AS $$
BEGIN
    UPDATE sessions
    SET is_active = false
    WHERE expires_at < CURRENT_TIMESTAMP
    AND is_active = true;
    RETURN NULL;
END;
$$ LANGUAGE plpgsql;

-- Create trigger to run periodically (called on session operations)
CREATE TRIGGER trigger_deactivate_expired_sessions
    AFTER INSERT OR UPDATE ON sessions
    FOR EACH STATEMENT
    EXECUTE FUNCTION deactivate_expired_sessions();

-- Add comments for documentation
COMMENT ON TABLE sessions IS 'Tracks active user sessions with device and location information';
COMMENT ON COLUMN sessions.token_hash IS 'SHA-256 hash of the session token for secure lookup';
COMMENT ON COLUMN sessions.device_type IS 'Type of device: desktop, mobile, or tablet';
COMMENT ON COLUMN sessions.last_activity_at IS 'Last time this session was used for any request';
COMMENT ON COLUMN sessions.expires_at IS 'When this session will expire and require re-authentication';
COMMENT ON COLUMN sessions.is_active IS 'Whether this session is currently valid';
