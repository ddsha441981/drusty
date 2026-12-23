ALTER TABLE keys
    DROP COLUMN IF EXISTS error_count,
    DROP COLUMN IF EXISTS request_count;
