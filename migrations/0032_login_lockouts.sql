-- Sign-in lockout per account name and address (src/auth/lockout.rs).
-- Wrong passwords for a name from one address lock that name from that
-- address only, so failures from elsewhere never lock the owner out.
-- `username` is the lower-cased name as typed, whether or not an account
-- has it, so the answers are the same for every name.
-- users.failed_attempts and users.locked_until are no longer read.
CREATE TABLE login_lockouts (
    username     TEXT    NOT NULL,
    ip           TEXT    NOT NULL,
    failures     INTEGER NOT NULL DEFAULT 0,
    locked_until INTEGER NOT NULL DEFAULT 0,
    updated_at   INTEGER NOT NULL,
    PRIMARY KEY (username, ip)
);
CREATE INDEX idx_login_lockouts_updated ON login_lockouts(updated_at);
