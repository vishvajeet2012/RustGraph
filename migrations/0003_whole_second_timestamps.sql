-- Normalize stored timestamps to UTC whole seconds (YYYY-MM-DDTHH:MM:SSZ) so they
-- compare correctly as text. Earlier server code wrote nanoseconds for system times.
-- episodes.reference_time is not touched: it is part of the episode content hash.

UPDATE groups SET created_at = substr(created_at, 1, 19) || 'Z' WHERE created_at GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]T[0-9][0-9]:[0-9][0-9]:[0-9][0-9].*Z';
UPDATE episodes SET created_at = substr(created_at, 1, 19) || 'Z' WHERE created_at GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]T[0-9][0-9]:[0-9][0-9]:[0-9][0-9].*Z';
UPDATE episodes SET deleted_at = substr(deleted_at, 1, 19) || 'Z' WHERE deleted_at GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]T[0-9][0-9]:[0-9][0-9]:[0-9][0-9].*Z';
UPDATE entities SET created_at = substr(created_at, 1, 19) || 'Z' WHERE created_at GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]T[0-9][0-9]:[0-9][0-9]:[0-9][0-9].*Z';
UPDATE entities SET updated_at = substr(updated_at, 1, 19) || 'Z' WHERE updated_at GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]T[0-9][0-9]:[0-9][0-9]:[0-9][0-9].*Z';
UPDATE entity_aliases SET created_at = substr(created_at, 1, 19) || 'Z' WHERE created_at GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]T[0-9][0-9]:[0-9][0-9]:[0-9][0-9].*Z';
UPDATE edges SET valid_at = substr(valid_at, 1, 19) || 'Z' WHERE valid_at GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]T[0-9][0-9]:[0-9][0-9]:[0-9][0-9].*Z';
UPDATE edges SET invalid_at = substr(invalid_at, 1, 19) || 'Z' WHERE invalid_at GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]T[0-9][0-9]:[0-9][0-9]:[0-9][0-9].*Z';
UPDATE edges SET created_at = substr(created_at, 1, 19) || 'Z' WHERE created_at GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]T[0-9][0-9]:[0-9][0-9]:[0-9][0-9].*Z';
UPDATE edges SET expired_at = substr(expired_at, 1, 19) || 'Z' WHERE expired_at GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]T[0-9][0-9]:[0-9][0-9]:[0-9][0-9].*Z';
UPDATE communities SET created_at = substr(created_at, 1, 19) || 'Z' WHERE created_at GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]T[0-9][0-9]:[0-9][0-9]:[0-9][0-9].*Z';
UPDATE sagas SET created_at = substr(created_at, 1, 19) || 'Z' WHERE created_at GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]T[0-9][0-9]:[0-9][0-9]:[0-9][0-9].*Z';
UPDATE merge_log SET merged_at = substr(merged_at, 1, 19) || 'Z' WHERE merged_at GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]T[0-9][0-9]:[0-9][0-9]:[0-9][0-9].*Z';
UPDATE audit_log SET created_at = substr(created_at, 1, 19) || 'Z' WHERE created_at GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]T[0-9][0-9]:[0-9][0-9]:[0-9][0-9].*Z';
