-- Bumped on password change; session tokens carry the epoch they were issued under.
ALTER TABLE users ADD COLUMN session_epoch INTEGER NOT NULL DEFAULT 0;
