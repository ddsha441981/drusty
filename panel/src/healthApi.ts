/** Typed client for the Health snapshot endpoint (T-066). Every response is
 * runtime-validated so a malformed gateway/API payload never crashes a chart
 * or event log. */

import { asObject, bool, num, requestJson, str } from './providersApi';
import type { ApiResult } from './providersApi';

export interface LatencyStage {
  stage: string;
  p50_ms: number;
  p95_ms: number;
  samples: number;
}

export interface LatencyView {
  window_hours: number;
  stages: LatencyStage[];
}

export interface BreakerStatus {
  provider_id: string;
  provider: string;
  state: string;
  consecutive_failures: number;
  probe_in_flight: boolean;
  retry_in_ms: number | null;
}

export interface BreakerEvent {
  provider_id: string;
  provider: string;
  kind: string;
  age_ms: number;
}

export interface BreakersView {
  statuses: BreakerStatus[];
  events: BreakerEvent[];
}

export interface RetentionView {
  last_run_at: string;
  calls_deleted: number;
  transcripts_deleted: number;
  history_deleted: number;
  outbox_deleted: number;
}

export interface WatchdogEvent {
  kind: string;
  p95_ms: number;
  budget_ms: number;
  at_ms: number;
}

export interface WatchdogView {
  state: string;
  p95_ms: number | null;
  samples: number;
  budget_ms: number;
  window: number;
  sustain_ms: number;
  events: WatchdogEvent[];
}

export interface UsageDay {
  day: string;
  cost_usd: number;
  events: number;
}

export interface UsageView {
  window_days: number;
  days: UsageDay[];
}

export interface HealthView {
  status: string;
  generated_at: string;
  retention: RetentionView | null;
  watchdog: WatchdogView | null;
  latency: LatencyView;
  breakers: BreakersView;
  usage: UsageView;
}

function optNum(value: unknown): number | null | undefined {
  if (value === null) return null;
  const parsed = num(value);
  return parsed === null ? undefined : parsed;
}

function parseRetention(value: unknown): RetentionView | null | undefined {
  if (value === null) return null;
  const obj = asObject(value);
  if (obj === null) return undefined;
  const lastRunAt = str(obj.last_run_at);
  const calls = num(obj.calls_deleted);
  const transcripts = num(obj.transcripts_deleted);
  const history = num(obj.history_deleted);
  const outbox = num(obj.outbox_deleted);
  if (
    lastRunAt === null ||
    calls === null ||
    transcripts === null ||
    history === null ||
    outbox === null
  ) {
    return undefined;
  }
  return {
    last_run_at: lastRunAt,
    calls_deleted: calls,
    transcripts_deleted: transcripts,
    history_deleted: history,
    outbox_deleted: outbox,
  };
}

function parseWatchdogEvent(value: unknown): WatchdogEvent | null {
  const obj = asObject(value);
  if (obj === null) return null;
  const kind = str(obj.kind);
  const p95 = num(obj.p95_ms);
  const budget = num(obj.budget_ms);
  const at = num(obj.at_ms);
  if (kind === null || p95 === null || budget === null || at === null) return null;
  return { kind, p95_ms: p95, budget_ms: budget, at_ms: at };
}

function parseWatchdog(value: unknown): WatchdogView | null | undefined {
  if (value === null) return null;
  const obj = asObject(value);
  if (obj === null) return undefined;
  const state = str(obj.state);
  const p95 = optNum(obj.p95_ms);
  const samples = num(obj.samples);
  const budget = num(obj.budget_ms);
  const windowSize = num(obj.window);
  const sustain = num(obj.sustain_ms);
  if (
    state === null ||
    p95 === undefined ||
    samples === null ||
    budget === null ||
    windowSize === null ||
    sustain === null ||
    !Array.isArray(obj.events)
  ) {
    return undefined;
  }
  const events: WatchdogEvent[] = [];
  for (const raw of obj.events) {
    const event = parseWatchdogEvent(raw);
    if (event === null) return undefined;
    events.push(event);
  }
  return {
    state,
    p95_ms: p95,
    samples,
    budget_ms: budget,
    window: windowSize,
    sustain_ms: sustain,
    events,
  };
}

function parseLatencyStage(value: unknown): LatencyStage | null {
  const obj = asObject(value);
  if (obj === null) return null;
  const stage = str(obj.stage);
  const p50 = num(obj.p50_ms);
  const p95 = num(obj.p95_ms);
  const samples = num(obj.samples);
  if (stage === null || p50 === null || p95 === null || samples === null) return null;
  return { stage, p50_ms: p50, p95_ms: p95, samples };
}

function parseLatency(value: unknown): LatencyView | null {
  const obj = asObject(value);
  if (obj === null) return null;
  const windowHours = num(obj.window_hours);
  if (windowHours === null || !Array.isArray(obj.stages)) return null;
  const stages: LatencyStage[] = [];
  for (const raw of obj.stages) {
    const stage = parseLatencyStage(raw);
    if (stage === null) return null;
    stages.push(stage);
  }
  return { window_hours: windowHours, stages };
}

function parseBreakerStatus(value: unknown): BreakerStatus | null {
  const obj = asObject(value);
  if (obj === null) return null;
  const providerId = str(obj.provider_id);
  const provider = str(obj.provider);
  const state = str(obj.state);
  const failures = num(obj.consecutive_failures);
  const probeInFlight = bool(obj.probe_in_flight);
  const retryIn = optNum(obj.retry_in_ms);
  if (
    providerId === null ||
    provider === null ||
    state === null ||
    failures === null ||
    probeInFlight === null ||
    retryIn === undefined
  ) {
    return null;
  }
  return {
    provider_id: providerId,
    provider,
    state,
    consecutive_failures: failures,
    probe_in_flight: probeInFlight,
    retry_in_ms: retryIn,
  };
}

function parseBreakerEvent(value: unknown): BreakerEvent | null {
  const obj = asObject(value);
  if (obj === null) return null;
  const providerId = str(obj.provider_id);
  const provider = str(obj.provider);
  const kind = str(obj.kind);
  const ageMs = num(obj.age_ms);
  if (providerId === null || provider === null || kind === null || ageMs === null) return null;
  return { provider_id: providerId, provider, kind, age_ms: ageMs };
}

function parseBreakers(value: unknown): BreakersView | null {
  const obj = asObject(value);
  if (obj === null) return null;
  if (!Array.isArray(obj.statuses) || !Array.isArray(obj.events)) return null;
  const statuses: BreakerStatus[] = [];
  for (const raw of obj.statuses) {
    const status = parseBreakerStatus(raw);
    if (status === null) return null;
    statuses.push(status);
  }
  const events: BreakerEvent[] = [];
  for (const raw of obj.events) {
    const event = parseBreakerEvent(raw);
    if (event === null) return null;
    events.push(event);
  }
  return { statuses, events };
}

function parseUsageDay(value: unknown): UsageDay | null {
  const obj = asObject(value);
  if (obj === null) return null;
  const day = str(obj.day);
  const cost = num(obj.cost_usd);
  const events = num(obj.events);
  if (day === null || cost === null || events === null) return null;
  return { day, cost_usd: cost, events };
}

function parseUsage(value: unknown): UsageView | null {
  const obj = asObject(value);
  if (obj === null) return null;
  const windowDays = num(obj.window_days);
  if (windowDays === null || !Array.isArray(obj.days)) return null;
  const days: UsageDay[] = [];
  for (const raw of obj.days) {
    const day = parseUsageDay(raw);
    if (day === null) return null;
    days.push(day);
  }
  return { window_days: windowDays, days };
}

function parseHealth(value: unknown): HealthView | null {
  const obj = asObject(value);
  if (obj === null) return null;
  const status = str(obj.status);
  const generatedAt = str(obj.generated_at);
  const retention = parseRetention(obj.retention);
  const watchdog = parseWatchdog(obj.watchdog);
  const latency = parseLatency(obj.latency);
  const breakers = parseBreakers(obj.breakers);
  const usage = parseUsage(obj.usage);
  if (
    status === null ||
    generatedAt === null ||
    retention === undefined ||
    watchdog === undefined ||
    latency === null ||
    breakers === null ||
    usage === null
  ) {
    return null;
  }
  return { status, generated_at: generatedAt, retention, watchdog, latency, breakers, usage };
}

export function getHealth(): Promise<ApiResult<HealthView>> {
  return requestJson('/health', { method: 'GET' }, parseHealth);
}
