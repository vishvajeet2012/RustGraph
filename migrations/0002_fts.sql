CREATE VIRTUAL TABLE episode_fts USING fts5(
    content,
    content = 'episodes',
    content_rowid = 'rowid',
    tokenize = 'porter unicode61'
);

CREATE VIRTUAL TABLE entity_fts USING fts5(
    name,
    summary,
    content = 'entities',
    content_rowid = 'rowid',
    tokenize = 'porter unicode61'
);

CREATE VIRTUAL TABLE edge_fts USING fts5(
    fact,
    content = 'edges',
    content_rowid = 'rowid',
    tokenize = 'porter unicode61'
);

CREATE TRIGGER episodes_ai AFTER INSERT ON episodes BEGIN
    INSERT INTO episode_fts(rowid, content) VALUES (new.rowid, new.content);
END;

CREATE TRIGGER episodes_ad AFTER DELETE ON episodes BEGIN
    INSERT INTO episode_fts(episode_fts, rowid, content) VALUES ('delete', old.rowid, old.content);
END;

CREATE TRIGGER episodes_au AFTER UPDATE ON episodes BEGIN
    INSERT INTO episode_fts(episode_fts, rowid, content) VALUES ('delete', old.rowid, old.content);
    INSERT INTO episode_fts(rowid, content)
    SELECT new.rowid, new.content WHERE new.deleted_at IS NULL;
END;

CREATE TRIGGER entities_ai AFTER INSERT ON entities BEGIN
    INSERT INTO entity_fts(rowid, name, summary) VALUES (new.rowid, new.name, new.summary);
END;

CREATE TRIGGER entities_ad AFTER DELETE ON entities BEGIN
    INSERT INTO entity_fts(entity_fts, rowid, name, summary) VALUES ('delete', old.rowid, old.name, old.summary);
END;

CREATE TRIGGER entities_au AFTER UPDATE ON entities BEGIN
    INSERT INTO entity_fts(entity_fts, rowid, name, summary) VALUES ('delete', old.rowid, old.name, old.summary);
    INSERT INTO entity_fts(rowid, name, summary) VALUES (new.rowid, new.name, new.summary);
END;

CREATE TRIGGER edges_ai AFTER INSERT ON edges BEGIN
    INSERT INTO edge_fts(rowid, fact) VALUES (new.rowid, new.fact);
END;

CREATE TRIGGER edges_ad AFTER DELETE ON edges BEGIN
    INSERT INTO edge_fts(edge_fts, rowid, fact) VALUES ('delete', old.rowid, old.fact);
END;

CREATE TRIGGER edges_au AFTER UPDATE ON edges BEGIN
    INSERT INTO edge_fts(edge_fts, rowid, fact) VALUES ('delete', old.rowid, old.fact);
    INSERT INTO edge_fts(rowid, fact) VALUES (new.rowid, new.fact);
END;
