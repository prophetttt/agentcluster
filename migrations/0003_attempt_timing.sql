ALTER TABLE llm_attempts ADD COLUMN first_byte_ms INTEGER CHECK (first_byte_ms >= 0);
ALTER TABLE llm_attempts ADD COLUMN duration_ms INTEGER CHECK (duration_ms >= 0);
