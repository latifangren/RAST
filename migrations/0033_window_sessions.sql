-- Scoped app window sessions (host API 8, src/auth/window.rs).
-- A window session belongs to one app's window (`window_app`), opened by one
-- calling app (`window_caller`, RAST AI is `agent`) for an account whose role
-- was `window_role` then. It reaches only that app's routes, for 12 hours.
ALTER TABLE sessions ADD COLUMN window_app TEXT;
ALTER TABLE sessions ADD COLUMN window_caller TEXT;
ALTER TABLE sessions ADD COLUMN window_role TEXT;

-- Window sessions opened before this were full sessions of their account:
-- they end now (the calling app opens a scoped one when it needs one).
DELETE FROM sessions WHERE user_agent = 'RAST app window on the server';

-- What an account allowed: `caller` may open `app_id` windows as it. Given
-- from the account's own signed-in session with its password (and its 2FA
-- code when 2FA is on); withdrawing it ends those windows.
CREATE TABLE window_consents (
    user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    caller     TEXT    NOT NULL,
    app_id     TEXT    NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (user_id, caller, app_id)
);
