/** Typed client for the modes editor and feedback stats endpoints (T-063).
 * Every response is runtime-validated so strict TS never trusts wire data. */

import { asObject, bool, jsonPost, num, requestJson, str } from './providersApi';
import type { ApiResult } from './providersApi';

export type LanguageMix = 'hinglish' | 'hindi' | 'english';
export type DetailSharing = 'none' | 'availability_only' | 'full';
export type TransferMode = 'owner_approval' | 'never';

export const LANGUAGE_MIXES: readonly LanguageMix[] = ['hinglish', 'hindi', 'english'];
export const DETAIL_SHARINGS: readonly DetailSharing[] = ['none', 'availability_only', 'full'];
export const TRANSFER_MODES: readonly TransferMode[] = ['owner_approval', 'never'];

export interface ModePolicy {
  detail_sharing: DetailSharing;
  transfer: TransferMode;
  take_message: boolean;
  schedule_callback: boolean;
  caller_memory_depth: number;
}

export interface ModeRow {
  name: string;
  persona_name: string;
  system_prompt: string;
  voice: string;
  rate: number;
  language_mix: LanguageMix;
  policy: ModePolicy;
  context_card: string;
  enabled: boolean;
  prompt_version: string;
  updated_at: string;
}

export interface ModeUpdate {
  persona_name?: string;
  system_prompt?: string;
  voice?: string;
  rate?: number;
  language_mix?: LanguageMix;
  policy?: ModePolicy;
  context_card?: string;
  enabled?: boolean;
}

export interface ModeOutcome {
  mode: string;
  prompt_version: string;
  up: number;
  down: number;
  total: number;
  up_rate_bps: number;
}

function oneOf<T extends string>(value: unknown, allowed: readonly T[]): T | null {
  return typeof value === 'string' && (allowed as readonly string[]).includes(value)
    ? (value as T)
    : null;
}

function parsePolicy(value: unknown): ModePolicy | null {
  const obj = asObject(value);
  if (obj === null) return null;
  const detail = oneOf(obj.detail_sharing, DETAIL_SHARINGS);
  const transfer = oneOf(obj.transfer, TRANSFER_MODES);
  const takeMessage = bool(obj.take_message);
  const scheduleCallback = bool(obj.schedule_callback);
  const depth = num(obj.caller_memory_depth);
  if (
    detail === null ||
    transfer === null ||
    takeMessage === null ||
    scheduleCallback === null ||
    depth === null
  ) {
    return null;
  }
  return {
    detail_sharing: detail,
    transfer,
    take_message: takeMessage,
    schedule_callback: scheduleCallback,
    caller_memory_depth: depth,
  };
}

function parseMode(value: unknown): ModeRow | null {
  const obj = asObject(value);
  if (obj === null) return null;
  const name = str(obj.name);
  const personaName = str(obj.persona_name);
  const systemPrompt = str(obj.system_prompt);
  const voice = str(obj.voice);
  const rate = num(obj.rate);
  const languageMix = oneOf(obj.language_mix, LANGUAGE_MIXES);
  const policy = parsePolicy(obj.policy);
  const contextCard = str(obj.context_card);
  const enabled = bool(obj.enabled);
  const promptVersion = str(obj.prompt_version);
  const updatedAt = str(obj.updated_at);
  if (
    name === null ||
    personaName === null ||
    systemPrompt === null ||
    voice === null ||
    rate === null ||
    languageMix === null ||
    policy === null ||
    contextCard === null ||
    enabled === null ||
    promptVersion === null ||
    updatedAt === null
  ) {
    return null;
  }
  return {
    name,
    persona_name: personaName,
    system_prompt: systemPrompt,
    voice,
    rate,
    language_mix: languageMix,
    policy,
    context_card: contextCard,
    enabled,
    prompt_version: promptVersion,
    updated_at: updatedAt,
  };
}

function parseModeList(body: unknown): ModeRow[] | null {
  const obj = asObject(body);
  const list = obj?.modes;
  if (!Array.isArray(list)) return null;
  const modes: ModeRow[] = [];
  for (const raw of list) {
    const mode = parseMode(raw);
    if (mode === null) return null;
    modes.push(mode);
  }
  return modes;
}

function parseOutcome(value: unknown): ModeOutcome | null {
  const obj = asObject(value);
  if (obj === null) return null;
  const mode = str(obj.mode);
  const version = str(obj.prompt_version);
  const up = num(obj.up);
  const down = num(obj.down);
  const total = num(obj.total);
  const upRate = num(obj.up_rate_bps);
  if (
    mode === null ||
    version === null ||
    up === null ||
    down === null ||
    total === null ||
    upRate === null
  ) {
    return null;
  }
  return { mode, prompt_version: version, up, down, total, up_rate_bps: upRate };
}

function parseStats(body: unknown): ModeOutcome[] | null {
  const obj = asObject(body);
  const list = obj?.modes;
  if (!Array.isArray(list)) return null;
  const outcomes: ModeOutcome[] = [];
  for (const raw of list) {
    const outcome = parseOutcome(raw);
    if (outcome === null) return null;
    outcomes.push(outcome);
  }
  return outcomes;
}

export function listModes(): Promise<ApiResult<ModeRow[]>> {
  return requestJson('/modes', { method: 'GET' }, parseModeList);
}

export function updateMode(name: string, update: ModeUpdate): Promise<ApiResult<ModeRow>> {
  return requestJson(`/modes/${encodeURIComponent(name)}`, jsonPost('PUT', update), parseMode);
}

export function fetchFeedbackStats(): Promise<ApiResult<ModeOutcome[]>> {
  return requestJson('/feedback/stats', { method: 'GET' }, parseStats);
}
