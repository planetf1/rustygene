-- Staging proposals can now propose a whole new entity (tree import from
-- connectors) instead of a field change on an existing entity.
-- proposal_kind: 'field' (default, existing behaviour) | 'new_entity'
ALTER TABLE staging_queue ADD COLUMN proposal_kind TEXT NOT NULL DEFAULT 'field';
