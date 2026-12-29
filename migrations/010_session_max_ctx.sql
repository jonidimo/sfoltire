-- Per-session resolved context window (S3): the context_length resolved for
-- the session's current upstream+model, persisted so the UI can show the
-- effective window without re-probing. NULL = not resolved yet.
-- Strictly additive migration (IF NOT EXISTS, no DROP, no explicit BEGIN/COMMIT).

ALTER TABLE sessions ADD COLUMN IF NOT EXISTS max_ctx_tokens INTEGER;
