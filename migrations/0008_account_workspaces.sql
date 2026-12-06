-- Folder links belong to an account: two people can link the same folder path to
-- different projects, and nobody resolves another account's link. user_id is '' for the
-- single legacy token. Links made before this go to the owner of their group.
CREATE TABLE workspaces_new (
    user_id TEXT NOT NULL DEFAULT '',
    folder_key TEXT NOT NULL CHECK (length(folder_key) > 0),
    folder TEXT NOT NULL,
    project_id TEXT NOT NULL CHECK (length(project_id) > 0),
    group_id TEXT NOT NULL REFERENCES groups(id),
    updated_at TEXT NOT NULL,
    PRIMARY KEY (user_id, folder_key)
) STRICT;
INSERT INTO workspaces_new (user_id, folder_key, folder, project_id, group_id, updated_at)
SELECT coalesce((SELECT owner_user_id FROM groups WHERE groups.id = workspaces.group_id), ''),
       folder_key, folder, project_id, group_id, updated_at
FROM workspaces;
DROP TABLE workspaces;
ALTER TABLE workspaces_new RENAME TO workspaces;

-- The same text in two groups is two episodes. The hash already covers the group; the
-- index now says so too, and lookups ask by group.
DROP INDEX idx_episodes_content_hash;
CREATE UNIQUE INDEX idx_episodes_group_content_hash ON episodes(group_id, content_hash);
