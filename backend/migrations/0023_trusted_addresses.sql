-- Migration: Add trusted addresses feature
-- Issue: #879
-- Description: Create trusted addresses table for whitelisting frequently used recipients

-- Create trusted_addresses table
CREATE TABLE IF NOT EXISTS trusted_addresses (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    address VARCHAR(56) NOT NULL,
    label VARCHAR(100) NOT NULL,
    network VARCHAR(20) NOT NULL DEFAULT 'stellar', -- 'stellar', 'ethereum', etc.
    added_at TIMESTAMP WITH TIME ZONE DEFAULT CURRENT_TIMESTAMP,
    last_used_at TIMESTAMP WITH TIME ZONE,
    usage_count INTEGER DEFAULT 0,
    notes TEXT,
    is_active BOOLEAN DEFAULT true,
    CONSTRAINT unique_user_address UNIQUE(user_id, address, network)
);

-- Create indexes
CREATE INDEX idx_trusted_addresses_user ON trusted_addresses(user_id);
CREATE INDEX idx_trusted_addresses_address ON trusted_addresses(address);
CREATE INDEX idx_trusted_addresses_active ON trusted_addresses(user_id, is_active) WHERE is_active = true;
CREATE INDEX idx_trusted_addresses_usage ON trusted_addresses(user_id, usage_count DESC);

-- Add comments
COMMENT ON TABLE trusted_addresses IS 'User-defined trusted addresses for quick and secure transactions';
COMMENT ON COLUMN trusted_addresses.address IS 'Blockchain address (e.g., Stellar public key)';
COMMENT ON COLUMN trusted_addresses.label IS 'User-friendly name for the address';
COMMENT ON COLUMN trusted_addresses.network IS 'Blockchain network (stellar, ethereum, etc.)';
COMMENT ON COLUMN trusted_addresses.usage_count IS 'Number of times this address has been used';
COMMENT ON COLUMN trusted_addresses.last_used_at IS 'Last time a transaction was sent to this address';

-- Create function to validate Stellar address format
CREATE OR REPLACE FUNCTION validate_stellar_address(address VARCHAR)
RETURNS BOOLEAN AS $$
BEGIN
    -- Stellar public keys start with 'G' and are 56 characters
    RETURN address ~ '^G[A-Z2-7]{55}$';
END;
$$ LANGUAGE plpgsql IMMUTABLE;

-- Create function to increment usage counter
CREATE OR REPLACE FUNCTION increment_trusted_address_usage()
RETURNS TRIGGER AS $$
BEGIN
    -- Update trusted address usage if the recipient is in trusted addresses
    UPDATE trusted_addresses
    SET 
        usage_count = usage_count + 1,
        last_used_at = CURRENT_TIMESTAMP
    WHERE user_id = NEW.user_id
    AND address = NEW.recipient_address
    AND is_active = true;
    
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

-- Create trigger to update usage when transactions are created
-- Note: This assumes transactions table has user_id and recipient_address columns
-- Adjust column names based on actual schema
CREATE TRIGGER trigger_update_trusted_address_usage
    AFTER INSERT ON transactions
    FOR EACH ROW
    WHEN (NEW.recipient_address IS NOT NULL)
    EXECUTE FUNCTION increment_trusted_address_usage();

-- Create table for trusted address groups (optional feature for organizing addresses)
CREATE TABLE IF NOT EXISTS trusted_address_groups (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name VARCHAR(100) NOT NULL,
    color VARCHAR(7), -- Hex color code
    created_at TIMESTAMP WITH TIME ZONE DEFAULT CURRENT_TIMESTAMP,
    CONSTRAINT unique_user_group_name UNIQUE(user_id, name)
);

-- Create junction table for many-to-many relationship
CREATE TABLE IF NOT EXISTS trusted_address_group_members (
    trusted_address_id UUID NOT NULL REFERENCES trusted_addresses(id) ON DELETE CASCADE,
    group_id UUID NOT NULL REFERENCES trusted_address_groups(id) ON DELETE CASCADE,
    added_at TIMESTAMP WITH TIME ZONE DEFAULT CURRENT_TIMESTAMP,
    PRIMARY KEY (trusted_address_id, group_id)
);

-- Create indexes for group functionality
CREATE INDEX idx_trusted_address_groups_user ON trusted_address_groups(user_id);
CREATE INDEX idx_group_members_address ON trusted_address_group_members(trusted_address_id);
CREATE INDEX idx_group_members_group ON trusted_address_group_members(group_id);

-- Add comments
COMMENT ON TABLE trusted_address_groups IS 'User-defined groups for organizing trusted addresses';
COMMENT ON TABLE trusted_address_group_members IS 'Junction table linking addresses to groups';

-- Create view for addresses with group information
CREATE OR REPLACE VIEW trusted_addresses_with_groups AS
SELECT 
    ta.id,
    ta.user_id,
    ta.address,
    ta.label,
    ta.network,
    ta.added_at,
    ta.last_used_at,
    ta.usage_count,
    ta.notes,
    ta.is_active,
    COALESCE(
        json_agg(
            json_build_object(
                'id', tag.id,
                'name', tag.name,
                'color', tag.color
            )
        ) FILTER (WHERE tag.id IS NOT NULL),
        '[]'::json
    ) AS groups
FROM trusted_addresses ta
LEFT JOIN trusted_address_group_members tagm ON ta.id = tagm.trusted_address_id
LEFT JOIN trusted_address_groups tag ON tagm.group_id = tag.id
GROUP BY ta.id, ta.user_id, ta.address, ta.label, ta.network, 
         ta.added_at, ta.last_used_at, ta.usage_count, ta.notes, ta.is_active;

COMMENT ON VIEW trusted_addresses_with_groups IS 'Trusted addresses with their associated groups';
