-- Migration: Add transaction categories and tagging system
-- Issue: #880
-- Description: Create categories table and tagging system for organizing transactions

-- Create transaction_categories table
CREATE TABLE IF NOT EXISTS transaction_categories (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name VARCHAR(100) NOT NULL,
    color VARCHAR(7) NOT NULL, -- Hex color code
    icon VARCHAR(50), -- Icon identifier
    is_default BOOLEAN DEFAULT false,
    created_at TIMESTAMP WITH TIME ZONE DEFAULT CURRENT_TIMESTAMP,
    updated_at TIMESTAMP WITH TIME ZONE DEFAULT CURRENT_TIMESTAMP,
    CONSTRAINT unique_user_category_name UNIQUE(user_id, name)
);

-- Create transaction_tags junction table
CREATE TABLE IF NOT EXISTS transaction_tags (
    transaction_id UUID NOT NULL REFERENCES transactions(id) ON DELETE CASCADE,
    category_id UUID NOT NULL REFERENCES transaction_categories(id) ON DELETE CASCADE,
    tagged_at TIMESTAMP WITH TIME ZONE DEFAULT CURRENT_TIMESTAMP,
    PRIMARY KEY (transaction_id, category_id)
);

-- Create indexes
CREATE INDEX idx_transaction_categories_user ON transaction_categories(user_id);
CREATE INDEX idx_transaction_categories_default ON transaction_categories(user_id, is_default);
CREATE INDEX idx_transaction_tags_transaction ON transaction_tags(transaction_id);
CREATE INDEX idx_transaction_tags_category ON transaction_tags(category_id);

-- Add comments
COMMENT ON TABLE transaction_categories IS 'User-defined categories for organizing transactions';
COMMENT ON TABLE transaction_tags IS 'Junction table linking transactions to categories (many-to-many)';
COMMENT ON COLUMN transaction_categories.is_default IS 'Whether this is a system-provided default category';
COMMENT ON COLUMN transaction_categories.color IS 'Hex color code for UI display';
COMMENT ON COLUMN transaction_categories.icon IS 'Icon identifier for UI display';

-- Insert default categories for all existing users
INSERT INTO transaction_categories (user_id, name, color, icon, is_default)
SELECT 
    u.id,
    category.name,
    category.color,
    category.icon,
    true
FROM users u
CROSS JOIN (
    VALUES 
        ('Food & Dining', '#FF6B6B', 'utensils'),
        ('Transportation', '#4ECDC4', 'car'),
        ('Shopping', '#45B7D1', 'shopping-bag'),
        ('Bills & Utilities', '#FFA07A', 'file-text'),
        ('Entertainment', '#98D8C8', 'film'),
        ('Healthcare', '#F7DC6F', 'heart'),
        ('Education', '#BB8FCE', 'book'),
        ('Travel', '#85C1E2', 'plane'),
        ('Personal Care', '#F8B739', 'user'),
        ('Salary & Income', '#52C41A', 'dollar-sign'),
        ('Investments', '#1890FF', 'trending-up'),
        ('Transfers', '#722ED1', 'arrow-right-left'),
        ('Other', '#95A5A6', 'more-horizontal')
) AS category(name, color, icon)
ON CONFLICT (user_id, name) DO NOTHING;

-- Create function to create default categories for new users
CREATE OR REPLACE FUNCTION create_default_categories_for_user()
RETURNS TRIGGER AS $$
BEGIN
    INSERT INTO transaction_categories (user_id, name, color, icon, is_default)
    VALUES 
        (NEW.id, 'Food & Dining', '#FF6B6B', 'utensils', true),
        (NEW.id, 'Transportation', '#4ECDC4', 'car', true),
        (NEW.id, 'Shopping', '#45B7D1', 'shopping-bag', true),
        (NEW.id, 'Bills & Utilities', '#FFA07A', 'file-text', true),
        (NEW.id, 'Entertainment', '#98D8C8', 'film', true),
        (NEW.id, 'Healthcare', '#F7DC6F', 'heart', true),
        (NEW.id, 'Education', '#BB8FCE', 'book', true),
        (NEW.id, 'Travel', '#85C1E2', 'plane', true),
        (NEW.id, 'Personal Care', '#F8B739', 'user', true),
        (NEW.id, 'Salary & Income', '#52C41A', 'dollar-sign', true),
        (NEW.id, 'Investments', '#1890FF', 'trending-up', true),
        (NEW.id, 'Transfers', '#722ED1', 'arrow-right-left', true),
        (NEW.id, 'Other', '#95A5A6', 'more-horizontal', true)
    ON CONFLICT (user_id, name) DO NOTHING;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

-- Create trigger to auto-create categories for new users
CREATE TRIGGER trigger_create_default_categories
    AFTER INSERT ON users
    FOR EACH ROW
    EXECUTE FUNCTION create_default_categories_for_user();

-- Create view for categories with transaction counts
CREATE OR REPLACE VIEW categories_with_counts AS
SELECT 
    tc.id,
    tc.user_id,
    tc.name,
    tc.color,
    tc.icon,
    tc.is_default,
    tc.created_at,
    tc.updated_at,
    COUNT(tt.transaction_id) AS transaction_count
FROM transaction_categories tc
LEFT JOIN transaction_tags tt ON tc.id = tt.category_id
GROUP BY tc.id, tc.user_id, tc.name, tc.color, tc.icon, tc.is_default, tc.created_at, tc.updated_at;

COMMENT ON VIEW categories_with_counts IS 'Categories with count of associated transactions';

-- Create view for transactions with their categories
CREATE OR REPLACE VIEW transactions_with_categories AS
SELECT 
    t.*,
    COALESCE(
        json_agg(
            json_build_object(
                'id', tc.id,
                'name', tc.name,
                'color', tc.color,
                'icon', tc.icon,
                'is_default', tc.is_default
            )
            ORDER BY tc.name
        ) FILTER (WHERE tc.id IS NOT NULL),
        '[]'::json
    ) AS categories
FROM transactions t
LEFT JOIN transaction_tags tt ON t.id = tt.transaction_id
LEFT JOIN transaction_categories tc ON tt.category_id = tc.id
GROUP BY t.id;

COMMENT ON VIEW transactions_with_categories IS 'Transactions with their associated categories as JSON array';

-- Create function to get spending by category
CREATE OR REPLACE FUNCTION get_spending_by_category(
    p_user_id UUID,
    p_start_date TIMESTAMP WITH TIME ZONE,
    p_end_date TIMESTAMP WITH TIME ZONE
)
RETURNS TABLE (
    category_id UUID,
    category_name VARCHAR,
    category_color VARCHAR,
    total_amount DECIMAL,
    transaction_count BIGINT
) AS $$
BEGIN
    RETURN QUERY
    SELECT 
        tc.id AS category_id,
        tc.name AS category_name,
        tc.color AS category_color,
        COALESCE(SUM(t.amount), 0) AS total_amount,
        COUNT(t.id) AS transaction_count
    FROM transaction_categories tc
    LEFT JOIN transaction_tags tt ON tc.id = tt.category_id
    LEFT JOIN transactions t ON tt.transaction_id = t.id 
        AND t.user_id = p_user_id
        AND t.created_at BETWEEN p_start_date AND p_end_date
        AND t.amount < 0 -- Only expenses
    WHERE tc.user_id = p_user_id
    GROUP BY tc.id, tc.name, tc.color
    ORDER BY total_amount DESC;
END;
$$ LANGUAGE plpgsql;

COMMENT ON FUNCTION get_spending_by_category IS 'Get spending breakdown by category for a date range';
