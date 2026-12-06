CREATE TABLE groups (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(id) > 0),
    name TEXT NOT NULL,
    created_at TEXT NOT NULL
) STRICT;

CREATE TABLE episodes (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(id) > 0),
    group_id TEXT NOT NULL REFERENCES groups(id),
    source_type TEXT NOT NULL,
    content TEXT NOT NULL,
    content_hash BLOB NOT NULL CHECK (length(content_hash) = 32),
    reference_time TEXT NOT NULL,
    created_at TEXT NOT NULL,
    deleted_at TEXT,
    extraction_status TEXT NOT NULL CHECK (
        extraction_status IN ('pending', 'completed', 'partial', 'failed', 'skipped')
    ),
    extraction_error TEXT,
    metadata_json TEXT
) STRICT;

CREATE UNIQUE INDEX idx_episodes_content_hash ON episodes(content_hash);

CREATE TABLE entities (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(id) > 0),
    group_id TEXT NOT NULL REFERENCES groups(id),
    name TEXT NOT NULL,
    normalized_name TEXT NOT NULL,
    entity_type TEXT NOT NULL,
    summary TEXT,
    status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'merged')),
    merged_into TEXT REFERENCES entities(id),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    CHECK (
        (status = 'active' AND merged_into IS NULL)
        OR (status = 'merged' AND merged_into IS NOT NULL AND merged_into <> id)
    )
) STRICT;

CREATE TABLE entity_aliases (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(id) > 0),
    entity_id TEXT NOT NULL REFERENCES entities(id),
    alias TEXT NOT NULL,
    alias_normalized TEXT NOT NULL,
    source TEXT NOT NULL,
    created_at TEXT NOT NULL
) STRICT;

CREATE TABLE edges (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(id) > 0),
    group_id TEXT NOT NULL REFERENCES groups(id),
    source_id TEXT NOT NULL REFERENCES entities(id),
    target_id TEXT NOT NULL REFERENCES entities(id),
    relation_type TEXT NOT NULL,
    fact TEXT NOT NULL,
    valid_at TEXT,
    invalid_at TEXT,
    created_at TEXT NOT NULL,
    expired_at TEXT,
    episode_id TEXT REFERENCES episodes(id),
    confidence REAL CHECK (confidence IS NULL OR (confidence >= 0 AND confidence <= 1)),
    status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'needs_review'))
) STRICT;

CREATE TABLE communities (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(id) > 0),
    group_id TEXT NOT NULL REFERENCES groups(id),
    name TEXT NOT NULL,
    summary TEXT,
    created_at TEXT NOT NULL
) STRICT;

CREATE TABLE community_members (
    community_id TEXT NOT NULL REFERENCES communities(id),
    entity_id TEXT NOT NULL REFERENCES entities(id),
    PRIMARY KEY (community_id, entity_id)
) STRICT;

CREATE TABLE sagas (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(id) > 0),
    group_id TEXT NOT NULL REFERENCES groups(id),
    name TEXT NOT NULL,
    summary TEXT,
    created_at TEXT NOT NULL
) STRICT;

CREATE TABLE saga_episodes (
    saga_id TEXT NOT NULL REFERENCES sagas(id),
    episode_id TEXT NOT NULL REFERENCES episodes(id),
    sequence INTEGER NOT NULL,
    PRIMARY KEY (saga_id, episode_id)
) STRICT;

CREATE TABLE merge_log (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(id) > 0),
    group_id TEXT NOT NULL REFERENCES groups(id),
    winner_id TEXT NOT NULL REFERENCES entities(id),
    loser_id TEXT NOT NULL REFERENCES entities(id),
    merged_at TEXT NOT NULL,
    snapshot_json TEXT NOT NULL
) STRICT;

CREATE TABLE audit_log (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(id) > 0),
    group_id TEXT NOT NULL REFERENCES groups(id),
    action TEXT NOT NULL,
    actor TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    created_at TEXT NOT NULL
) STRICT;

CREATE INDEX idx_edges_source_id ON edges(source_id);
CREATE INDEX idx_edges_target_id ON edges(target_id);
CREATE INDEX idx_edges_group_relation ON edges(group_id, relation_type);
CREATE INDEX idx_edges_valid_window ON edges(valid_at, invalid_at);
CREATE INDEX idx_edges_system_window ON edges(created_at, expired_at);
CREATE INDEX idx_entities_group_type ON entities(group_id, entity_type);
CREATE INDEX idx_entities_normalized_name ON entities(normalized_name);
CREATE INDEX idx_entity_aliases_alias_normalized ON entity_aliases(alias_normalized);
CREATE INDEX idx_episodes_group_reference_time ON episodes(group_id, reference_time);
