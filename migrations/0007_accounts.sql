-- One bearer token per account. The token is stored only as blake3 hex.
-- Groups belong to the account that created them.
ALTER TABLE users ADD COLUMN email TEXT;
ALTER TABLE users ADD COLUMN email_normalized TEXT;
ALTER TABLE users ADD COLUMN token_blake3 TEXT;
ALTER TABLE users ADD COLUMN is_admin INTEGER NOT NULL DEFAULT 0 CHECK (is_admin IN (0, 1));

CREATE UNIQUE INDEX idx_users_email ON users(email_normalized) WHERE email_normalized IS NOT NULL;
CREATE UNIQUE INDEX idx_users_token ON users(token_blake3) WHERE token_blake3 IS NOT NULL;

ALTER TABLE groups ADD COLUMN owner_user_id TEXT REFERENCES users(id);
CREATE INDEX idx_groups_owner ON groups(owner_user_id);
