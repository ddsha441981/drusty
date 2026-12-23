import type {
  DetailSharing,
  LanguageMix,
  ModePolicy,
  ModeRow,
  ModeUpdate,
  TransferMode,
} from '../../modesApi';

export interface ModeDraft {
  persona_name: string;
  system_prompt: string;
  voice: string;
  rate: string;
  language_mix: LanguageMix;
  detail_sharing: DetailSharing;
  transfer: TransferMode;
  take_message: boolean;
  schedule_callback: boolean;
  caller_memory_depth: string;
  context_card: string;
}

export type FieldErrors = Partial<Record<keyof ModeDraft, string>>;

const MAX_PERSONA = 64;
const MAX_PROMPT = 16000;
const MAX_VOICE = 128;
const MAX_CARD = 4000;

export function draftFromMode(mode: ModeRow): ModeDraft {
  return {
    persona_name: mode.persona_name,
    system_prompt: mode.system_prompt,
    voice: mode.voice,
    rate: String(mode.rate),
    language_mix: mode.language_mix,
    detail_sharing: mode.policy.detail_sharing,
    transfer: mode.policy.transfer,
    take_message: mode.policy.take_message,
    schedule_callback: mode.policy.schedule_callback,
    caller_memory_depth: String(mode.policy.caller_memory_depth),
    context_card: mode.context_card,
  };
}

function requiredText(value: string, label: string, max: number): string | undefined {
  const trimmed = value.trim();
  if (trimmed === '') return `${label} is required.`;
  if (trimmed.length > max) return `${label} must be at most ${max} characters.`;
  return undefined;
}

function parseNumber(text: string): number {
  return text.trim() === '' ? Number.NaN : Number(text);
}

export function buildUpdate(draft: ModeDraft): { update: ModeUpdate | null; errors: FieldErrors } {
  const errors: FieldErrors = {};
  const personaError = requiredText(draft.persona_name, 'Persona name', MAX_PERSONA);
  if (personaError !== undefined) errors.persona_name = personaError;
  const promptError = requiredText(draft.system_prompt, 'System prompt', MAX_PROMPT);
  if (promptError !== undefined) errors.system_prompt = promptError;
  const voiceError = requiredText(draft.voice, 'Voice', MAX_VOICE);
  if (voiceError !== undefined) errors.voice = voiceError;
  const cardError = requiredText(draft.context_card, 'Context card', MAX_CARD);
  if (cardError !== undefined) errors.context_card = cardError;
  const rate = parseNumber(draft.rate);
  if (!Number.isFinite(rate) || rate < 0.5 || rate > 2.0) {
    errors.rate = 'Rate must be a number from 0.5 to 2.0.';
  }
  const depth = parseNumber(draft.caller_memory_depth);
  if (!Number.isInteger(depth) || depth < 0 || depth > 5) {
    errors.caller_memory_depth = 'Caller memory depth must be a whole number from 0 to 5.';
  }
  if (Object.keys(errors).length > 0) return { update: null, errors };
  const policy: ModePolicy = {
    detail_sharing: draft.detail_sharing,
    transfer: draft.transfer,
    take_message: draft.take_message,
    schedule_callback: draft.schedule_callback,
    caller_memory_depth: depth,
  };
  const update: ModeUpdate = {
    persona_name: draft.persona_name.trim(),
    system_prompt: draft.system_prompt,
    voice: draft.voice.trim(),
    rate,
    language_mix: draft.language_mix,
    policy,
    context_card: draft.context_card,
  };
  return { update, errors };
}
