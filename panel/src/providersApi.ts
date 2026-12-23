/** Typed client for the providers, key-health and route-priority endpoints
 * (T-022 + T-062). Responses only ever carry masked keys (`****last4`). */

export type ApiResult<T> = { ok: true; data: T } | { ok: false; message: string };

export interface MaskedKey {
  id: string;
  tenant_id: string;
  provider_id: string;
  label: string;
  masked: string;
  enabled: boolean;
}

export interface ProviderView {
  id: string;
  name: string;
  base_url: string;
  kind: string;
  priority: number;
  weight: number;
  enabled: boolean;
  status: string;
  keys: MaskedKey[];
}

export interface ProviderInput {
  name: string;
  base_url: string;
  kind: string;
  priority: number;
  weight: number;
  label: string;
  secret?: string;
}

export interface ProviderUpdate {
  name?: string;
  base_url?: string;
  kind?: string;
  priority?: number;
  weight?: number;
  enabled?: boolean;
}

export interface PingResult {
  ok: boolean;
  http_status: number | null;
  latency_ms: number;
  detail: string;
}

export interface KeyHealthEntry extends MaskedKey {
  requests: number;
  errors: number;
  cooldown_until: string | null;
}

export interface RouteRow {
  id: string;
  task: string;
  level: number;
  provider_id: string;
  provider_name: string;
  model: string;
  priority: number;
  weight: number;
  provider_enabled: boolean;
}

type Json = Record<string, unknown>;

export function asObject(value: unknown): Json | null {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
    ? (value as Json)
    : null;
}

export function str(value: unknown): string | null {
  return typeof value === 'string' ? value : null;
}

export function num(value: unknown): number | null {
  return typeof value === 'number' && Number.isFinite(value) ? value : null;
}

export function bool(value: unknown): boolean | null {
  return typeof value === 'boolean' ? value : null;
}

function parseMaskedKey(value: unknown): MaskedKey | null {
  const obj = asObject(value);
  if (obj === null) return null;
  const id = str(obj.id);
  const tenantId = str(obj.tenant_id);
  const providerId = str(obj.provider_id);
  const label = str(obj.label);
  const masked = str(obj.masked);
  const enabled = bool(obj.enabled);
  if (
    id === null ||
    tenantId === null ||
    providerId === null ||
    label === null ||
    masked === null ||
    enabled === null
  ) {
    return null;
  }
  return { id, tenant_id: tenantId, provider_id: providerId, label, masked, enabled };
}

function parseProvider(value: unknown): ProviderView | null {
  const obj = asObject(value);
  if (obj === null) return null;
  const id = str(obj.id);
  const name = str(obj.name);
  const baseUrl = str(obj.base_url);
  const kind = str(obj.kind);
  const priority = num(obj.priority);
  const weight = num(obj.weight);
  const enabled = bool(obj.enabled);
  const status = str(obj.status);
  const rawKeys = obj.keys;
  if (
    id === null ||
    name === null ||
    baseUrl === null ||
    kind === null ||
    priority === null ||
    weight === null ||
    enabled === null ||
    status === null ||
    !Array.isArray(rawKeys)
  ) {
    return null;
  }
  const keys: MaskedKey[] = [];
  for (const raw of rawKeys) {
    const key = parseMaskedKey(raw);
    if (key === null) return null;
    keys.push(key);
  }
  return { id, name, base_url: baseUrl, kind, priority, weight, enabled, status, keys };
}

function parseProviderList(body: unknown): ProviderView[] | null {
  const obj = asObject(body);
  const list = obj?.providers;
  if (!Array.isArray(list)) return null;
  const providers: ProviderView[] = [];
  for (const raw of list) {
    const provider = parseProvider(raw);
    if (provider === null) return null;
    providers.push(provider);
  }
  return providers;
}

function parsePing(body: unknown): PingResult | null {
  const obj = asObject(body);
  if (obj === null) return null;
  const ok = bool(obj.ok);
  const status = obj.http_status === null ? null : num(obj.http_status);
  const latency = num(obj.latency_ms);
  const detail = str(obj.detail);
  if (ok === null || status === undefined || latency === null || detail === null) return null;
  return { ok, http_status: status, latency_ms: latency, detail };
}

function parseKeyHealthList(body: unknown): KeyHealthEntry[] | null {
  const obj = asObject(body);
  const list = obj?.keys;
  if (!Array.isArray(list)) return null;
  const entries: KeyHealthEntry[] = [];
  for (const raw of list) {
    const key = parseMaskedKey(raw);
    const row = asObject(raw);
    if (key === null || row === null) return null;
    const requests = num(row.requests);
    const errors = num(row.errors);
    const cooldown = row.cooldown_until === null ? null : str(row.cooldown_until);
    if (requests === null || errors === null || cooldown === undefined) return null;
    entries.push({ ...key, requests, errors, cooldown_until: cooldown });
  }
  return entries;
}

function parseRoute(value: unknown): RouteRow | null {
  const obj = asObject(value);
  if (obj === null) return null;
  const id = str(obj.id);
  const task = str(obj.task);
  const level = num(obj.level);
  const providerId = str(obj.provider_id);
  const providerName = str(obj.provider_name);
  const model = str(obj.model);
  const priority = num(obj.priority);
  const weight = num(obj.weight);
  const providerEnabled = bool(obj.provider_enabled);
  if (
    id === null ||
    task === null ||
    level === null ||
    providerId === null ||
    providerName === null ||
    model === null ||
    priority === null ||
    weight === null ||
    providerEnabled === null
  ) {
    return null;
  }
  return {
    id,
    task,
    level,
    provider_id: providerId,
    provider_name: providerName,
    model,
    priority,
    weight,
    provider_enabled: providerEnabled,
  };
}

function parseRouteList(body: unknown): RouteRow[] | null {
  const obj = asObject(body);
  const list = obj?.routes;
  if (!Array.isArray(list)) return null;
  const routes: RouteRow[] = [];
  for (const raw of list) {
    const route = parseRoute(raw);
    if (route === null) return null;
    routes.push(route);
  }
  return routes;
}

export async function requestJson<T>(
  url: string,
  init: RequestInit,
  parse: (body: unknown) => T | null,
): Promise<ApiResult<T>> {
  try {
    const response = await fetch(url, { credentials: 'same-origin', ...init });
    if (response.status === 401) {
      return { ok: false, message: 'Session expired. Sign in again.' };
    }
    const body: unknown = await response.json().catch(() => null);
    if (!response.ok) {
      const error = str(asObject(body)?.error ?? null);
      return { ok: false, message: error ?? 'Request failed. Try again.' };
    }
    const parsed = parse(body);
    if (parsed === null) {
      return { ok: false, message: 'Unexpected response from server.' };
    }
    return { ok: true, data: parsed };
  } catch {
    return { ok: false, message: 'Request failed. Check the connection.' };
  }
}

export function jsonPost(method: string, payload?: unknown): RequestInit {
  if (payload === undefined) {
    return { method };
  }
  return {
    method,
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(payload),
  };
}

export function listProviders(): Promise<ApiResult<ProviderView[]>> {
  return requestJson('/providers', { method: 'GET' }, parseProviderList);
}

export function addProvider(input: ProviderInput): Promise<ApiResult<ProviderView>> {
  return requestJson('/providers', jsonPost('POST', input), parseProvider);
}

export function updateProvider(
  id: string,
  update: ProviderUpdate,
): Promise<ApiResult<ProviderView>> {
  return requestJson(
    `/providers/${encodeURIComponent(id)}`,
    jsonPost('PUT', update),
    parseProvider,
  );
}

export function rotateProviderKey(
  id: string,
  secret: string,
  label: string,
): Promise<ApiResult<MaskedKey>> {
  return requestJson(
    `/providers/${encodeURIComponent(id)}/rotate`,
    jsonPost('POST', { secret, label }),
    parseMaskedKey,
  );
}

export function disableProvider(id: string): Promise<ApiResult<ProviderView>> {
  return requestJson(
    `/providers/${encodeURIComponent(id)}/disable`,
    jsonPost('POST'),
    parseProvider,
  );
}

export function pingProvider(id: string): Promise<ApiResult<PingResult>> {
  return requestJson(`/providers/${encodeURIComponent(id)}/ping`, jsonPost('POST'), parsePing);
}

export function listKeyHealth(): Promise<ApiResult<KeyHealthEntry[]>> {
  return requestJson('/keys/health', { method: 'GET' }, parseKeyHealthList);
}

export function listRoutes(): Promise<ApiResult<RouteRow[]>> {
  return requestJson('/routes', { method: 'GET' }, parseRouteList);
}

export function reorderRoutes(task: string, routeIds: string[]): Promise<ApiResult<RouteRow[]>> {
  return requestJson(
    `/routes/${encodeURIComponent(task)}/order`,
    jsonPost('PUT', { route_ids: routeIds }),
    parseRouteList,
  );
}
