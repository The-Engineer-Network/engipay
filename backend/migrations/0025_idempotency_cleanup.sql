-- Migration: Add index for idempotency key cleanup
-- Issue: #881
-- Description: Add indexes to support efficient cleanup of expired idempotency keys

-- Add index for cleanup query (finds expired keys efficiently)
CREATE INDEX IF NOT EXISTS idx_idempotency_keys_completed_at 
ON idempotency_keys(completed_at) 
WHERE completed_at IS NOT NULL;

-- Add index for in-progress detection (WHERE completed_at IS NULL)
CREATE INDEX IF NOT EXISTS idx_idempotency_keys_created_at_incomplete 
ON idempotency_keys(created_at) 
WHERE completed_at IS NULL;

-- Add comment documenting retention policy
COMMENT ON TABLE idempotency_keys IS 
'Stores idempotency keys for POST requests. Keys are retained for 24 hours after completion, then deleted by background cleanup job.';

COMMENT ON COLUMN idempotency_keys.completed_at IS 
'Timestamp when the request completed. NULL means in-progress. Cleanup only deletes keys older than 24 hours with non-NULL completed_at.';

COMMENT ON COLUMN idempotency_keys.created_at IS 
'Timestamp when the idempotency key was first seen. Used to detect stuck in-progress requests.';
