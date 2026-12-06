-- Accounts for the coming multi-user vault. Login is still the single bearer token.
-- A later change will check this table. Existing rows stay unowned until then.
CREATE TABLE users (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(id) > 0),
    name TEXT NOT NULL CHECK (length(trim(name)) > 0),
    name_normalized TEXT NOT NULL CHECK (length(name_normalized) > 0),
    password_hash TEXT NOT NULL CHECK (length(password_hash) > 0),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    disabled_at TEXT,
    UNIQUE (name_normalized)
) STRICT;
