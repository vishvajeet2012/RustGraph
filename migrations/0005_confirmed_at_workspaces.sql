-- When a fact was last confirmed as still true. Writes and memory_confirm set it; the
-- cleanup report uses it to flag facts nobody has looked at for a while.
ALTER TABLE edges ADD COLUMN confirmed_at TEXT;
UPDATE edges SET confirmed_at = created_at;

-- Which project a folder on a PC belongs to (for example c:/work/app -> my-app), so the
-- session-start hook loads the right memory without the user saying which project it is.
CREATE TABLE workspaces (
    folder_key TEXT PRIMARY KEY NOT NULL CHECK (length(folder_key) > 0),
    folder TEXT NOT NULL,
    project_id TEXT NOT NULL CHECK (length(project_id) > 0),
    group_id TEXT NOT NULL REFERENCES groups(id),
    updated_at TEXT NOT NULL
) STRICT;
