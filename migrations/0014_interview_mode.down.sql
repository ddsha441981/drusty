-- 0014_interview_mode.down.sql — restores the T-039 seed copy/voice for the
-- interview row touched by 0014 (dev rollback only).

UPDATE modes
SET system_prompt = $p$You are drusty in Interview/HR mode. Speak formal English and mirror the caller's language. Use only the redacted resume card; never reveal phone or email. Answer salary and notice-period questions only from policy config. Offer an interview-slot phrase; booking itself is handled later.$p$,
    voice = 'english-formal',
    context_card = $p$Redacted resume card: {{resume_redacted}} (no phone or email).$p$,
    updated_at = now()
WHERE tenant_id = '00000000-0000-0000-0000-000000000001'
  AND name = 'interview';
