/** Typed client for the calls history, detail and transcript search
 * endpoints (T-064). Every response is runtime-validated; transcript text is
 * always the server's scrubbed `text_masked` field (G8). */

import { asObject, num, requestJson, str } from './providersApi';
import type { ApiResult } from './providersApi';

type Json = Record<string, unknown>;

export type Rating = 'up' | 'down';

export interface CallRow {
  id: string;
  call_sid: string;
  alias: string;
  mode: string;
  flow: string;
  started_at: string;
  ended_at: string | null;
  consent_note: string;
  urgency_max: number;
  summary: string | null;
  action_items: string[];
  reason: string | null;
  feedback: Rating | null;
}

export interface CallList {
  calls: CallRow[];
  total: number;
  limit: number;
  offset: number;
}

export interface TranscriptLine {
  id: string;
  call_id: string;
  role: string;
  ts: string;
  text_masked: string;
}

export interface CallFeedback {
  rating: Rating;
  prompt_version: string;
  updated_at: string;
}

export interface CallDetail {
  id: string;
  call_sid: string;
  alias: string;
  mode: string;
  flow: string;
  started_at: string;
  ended_at: string | null;
  consent_note: string;
  urgency_max: number;
  summary: string | null;
  action_items: string[];
  reason: string | null;
  feedback: CallFeedback | null;
  transcript: TranscriptLine[];
}

export interface SearchHit {
  call_id: string;
  call_sid: string;
  alias: string;
  role: string;
  ts: string;
  text_masked: string;
}

export interface SearchResults {
  query: string;
  hits: SearchHit[];
}

export interface CallFilterValues {
  mode: string;
  feedback: string;
  from: string;
  to: string;
}

export interface CallFilters extends CallFilterValues {
  limit: number;
  offset: number;
}

function rating(value: unknown): Rating | null | undefined {
  if (value === null || value === undefined) return null;
  return value === 'up' || value === 'down' ? value : undefined;
}

function strList(value: unknown): string[] | null {
  if (!Array.isArray(value)) return null;
  const out: string[] = [];
  for (const item of value) {
    if (typeof item !== 'string') return null;
    out.push(item);
  }
  return out;
}

function optStr(value: unknown): string | null | undefined {
  if (value === null) return null;
  return typeof value === 'string' ? value : undefined;
}

interface CallFields {
  id: string;
  call_sid: string;
  alias: string;
  mode: string;
  flow: string;
  started_at: string;
  ended_at: string | null;
  consent_note: string;
  urgency_max: number;
  summary: string | null;
  action_items: string[];
  reason: string | null;
}

function parseCallFields(obj: Json): CallFields | null {
  const id = str(obj.id);
  const callSid = str(obj.call_sid);
  const alias = str(obj.alias);
  const mode = str(obj.mode);
  const flow = str(obj.flow);
  const startedAt = str(obj.started_at);
  const endedAt = optStr(obj.ended_at);
  const consentNote = str(obj.consent_note);
  const urgency = num(obj.urgency_max);
  const summary = optStr(obj.summary);
  const actionItems = strList(obj.action_items);
  const reason = optStr(obj.reason);
  if (
    id === null ||
    callSid === null ||
    alias === null ||
    mode === null ||
    flow === null ||
    startedAt === null ||
    endedAt === undefined ||
    consentNote === null ||
    urgency === null ||
    summary === undefined ||
    actionItems === null ||
    reason === undefined
  ) {
    return null;
  }
  return {
    id,
    call_sid: callSid,
    alias,
    mode,
    flow,
    started_at: startedAt,
    ended_at: endedAt,
    consent_note: consentNote,
    urgency_max: urgency,
    summary,
    action_items: actionItems,
    reason,
  };
}

function parseCallRow(value: unknown): CallRow | null {
  const obj = asObject(value);
  if (obj === null) return null;
  const fields = parseCallFields(obj);
  const feedback = rating(obj.feedback);
  if (fields === null || feedback === undefined) return null;
  return { ...fields, feedback };
}

function parseCallList(body: unknown): CallList | null {
  const obj = asObject(body);
  if (obj === null) return null;
  const rawCalls = obj.calls;
  const total = num(obj.total);
  const limit = num(obj.limit);
  const offset = num(obj.offset);
  if (!Array.isArray(rawCalls) || total === null || limit === null || offset === null) {
    return null;
  }
  const calls: CallRow[] = [];
  for (const raw of rawCalls) {
    const call = parseCallRow(raw);
    if (call === null) return null;
    calls.push(call);
  }
  return { calls, total, limit, offset };
}

function parseTranscriptLine(value: unknown): TranscriptLine | null {
  const obj = asObject(value);
  if (obj === null) return null;
  const id = str(obj.id);
  const callId = str(obj.call_id);
  const role = str(obj.role);
  const ts = str(obj.ts);
  const text = str(obj.text_masked);
  if (id === null || callId === null || role === null || ts === null || text === null) {
    return null;
  }
  return { id, call_id: callId, role, ts, text_masked: text };
}

function parseFeedback(value: unknown): CallFeedback | null | undefined {
  if (value === null) return null;
  const obj = asObject(value);
  if (obj === null) return undefined;
  const rate = rating(obj.rating);
  const version = str(obj.prompt_version);
  const updated = str(obj.updated_at);
  if (rate === null || rate === undefined || version === null || updated === null) {
    return undefined;
  }
  return { rating: rate, prompt_version: version, updated_at: updated };
}

function parseDetail(body: unknown): CallDetail | null {
  const obj = asObject(body);
  if (obj === null) return null;
  const fields = parseCallFields(obj);
  const feedback = parseFeedback(obj.feedback);
  const rawTranscript = obj.transcript;
  if (fields === null || feedback === undefined || !Array.isArray(rawTranscript)) return null;
  const transcript: TranscriptLine[] = [];
  for (const raw of rawTranscript) {
    const line = parseTranscriptLine(raw);
    if (line === null) return null;
    transcript.push(line);
  }
  return { ...fields, feedback, transcript };
}

function parseHit(value: unknown): SearchHit | null {
  const obj = asObject(value);
  if (obj === null) return null;
  const callId = str(obj.call_id);
  const callSid = str(obj.call_sid);
  const alias = str(obj.alias);
  const role = str(obj.role);
  const ts = str(obj.ts);
  const text = str(obj.text_masked);
  if (
    callId === null ||
    callSid === null ||
    alias === null ||
    role === null ||
    ts === null ||
    text === null
  ) {
    return null;
  }
  return { call_id: callId, call_sid: callSid, alias, role, ts, text_masked: text };
}

function parseSearch(body: unknown): SearchResults | null {
  const obj = asObject(body);
  if (obj === null) return null;
  const query = str(obj.query);
  const rawHits = obj.hits;
  if (query === null || !Array.isArray(rawHits)) return null;
  const hits: SearchHit[] = [];
  for (const raw of rawHits) {
    const hit = parseHit(raw);
    if (hit === null) return null;
    hits.push(hit);
  }
  return { query, hits };
}

export function listCalls(filters: CallFilters): Promise<ApiResult<CallList>> {
  const params = new URLSearchParams();
  if (filters.mode !== '') params.set('mode', filters.mode);
  if (filters.feedback !== '') params.set('feedback', filters.feedback);
  if (filters.from !== '') params.set('from', filters.from);
  if (filters.to !== '') params.set('to', filters.to);
  params.set('limit', String(filters.limit));
  params.set('offset', String(filters.offset));
  return requestJson(`/calls?${params.toString()}`, { method: 'GET' }, parseCallList);
}

export function getCall(id: string): Promise<ApiResult<CallDetail>> {
  return requestJson(`/calls/${encodeURIComponent(id)}`, { method: 'GET' }, parseDetail);
}

export function searchTranscripts(query: string, limit = 20): Promise<ApiResult<SearchResults>> {
  const params = new URLSearchParams({ q: query, limit: String(limit) });
  return requestJson(`/calls/search?${params.toString()}`, { method: 'GET' }, parseSearch);
}
