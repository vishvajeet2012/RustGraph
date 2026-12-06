-- Vectors computed on the client PC (the server never calls an AI model).
-- One row per item and embedding model. `text_hash` is the hash of the text the server
-- asked the client to embed, so a changed item shows up as pending again.
CREATE TABLE embeddings (
    kind TEXT NOT NULL CHECK (kind IN ('entity', 'fact', 'episode')),
    item_id TEXT NOT NULL CHECK (length(item_id) > 0),
    group_id TEXT NOT NULL REFERENCES groups(id),
    model TEXT NOT NULL CHECK (length(model) > 0 AND length(model) <= 100),
    dims INTEGER NOT NULL CHECK (dims > 0 AND dims <= 4096),
    text_hash TEXT NOT NULL,
    vector BLOB NOT NULL CHECK (length(vector) = dims * 4),
    updated_at TEXT NOT NULL,
    PRIMARY KEY (kind, item_id, model)
) STRICT;

CREATE INDEX idx_embeddings_group_model ON embeddings(group_id, model);
