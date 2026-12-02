-- Confirmation-attempt counter for destructive storage operations (Tahap 4):
-- too many failed confirmations (wrong token or wrong step-up) fail the
-- operation instead of allowing a brute-force of the TOTP step-up or the
-- one-shot token.
ALTER TABLE storage_operations ADD COLUMN confirm_attempts INTEGER NOT NULL DEFAULT 0;
