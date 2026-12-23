-- Seed/dev contact labels for the personal tenant (T-042; ADR-015).
-- Aliases only: `CALLER-n` tokens are resolved by the vault; never put raw
-- phone numbers in this file or in `contact_labels`.
INSERT INTO contact_labels (tenant_id, alias, label, pinned_mode)
VALUES
    ('00000000-0000-0000-0000-000000000001', 'CALLER-1', 'Family', NULL),
    ('00000000-0000-0000-0000-000000000001', 'CALLER-2', 'Friend', NULL),
    ('00000000-0000-0000-0000-000000000001', 'CALLER-3', 'HR', NULL),
    ('00000000-0000-0000-0000-000000000001', 'CALLER-4', 'Family', 'friend')
ON CONFLICT (tenant_id, alias) DO UPDATE
    SET label = EXCLUDED.label,
        pinned_mode = EXCLUDED.pinned_mode;
