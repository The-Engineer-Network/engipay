ALTER TABLE user_profiles
    ADD COLUMN email_notifications_enabled BOOLEAN NOT NULL DEFAULT true;
