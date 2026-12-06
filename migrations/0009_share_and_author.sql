-- Who wrote a fact, and a grant to read one group without seeing the rest of the vault.
ALTER TABLE edges ADD COLUMN created_by TEXT;

CREATE TABLE group_shares (
    group_id TEXT NOT NULL REFERENCES groups(id),
    user_id TEXT NOT NULL REFERENCES users(id),
    created_at TEXT NOT NULL,
    PRIMARY KEY (group_id, user_id)
);

CREATE INDEX idx_group_shares_user ON group_shares(user_id);
