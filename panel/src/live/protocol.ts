/** Frozen v1 live WS contract types and pure state reducer (T-061). */

export type TranscriptRole = 'caller' | 'assistant' | 'agent';

export interface TranscriptLine {
  role: TranscriptRole;
  text: string;
  ts: string;
}

export interface LiveCall {
  call_id: string;
  call_sid: string;
  alias: string;
  label: string | null;
  masked: string;
  mode: string | null;
  state: string;
  started_at: string;
  transcript: TranscriptLine[];
  total_cost_usd: number;
}

export type LiveMessage =
  | { type: 'snapshot'; calls: LiveCall[] }
  | { type: 'call_started'; call: LiveCall }
  | { type: 'state_changed'; call_id: string; state: string; ts: string }
  | { type: 'transcript'; call_id: string; role: TranscriptRole; text: string; ts: string }
  | {
      type: 'usage';
      call_id: string;
      task: string;
      model: string;
      input_tokens: number;
      output_tokens: number;
      cost_usd: number;
      total_cost_usd: number;
      ts: string;
    }
  | { type: 'call_ended'; call_id: string; ts: string };

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null;
}

function str(record: Record<string, unknown>, key: string): string | null {
  const value = record[key];
  return typeof value === 'string' ? value : null;
}

function num(record: Record<string, unknown>, key: string): number | null {
  const value = record[key];
  return typeof value === 'number' && Number.isFinite(value) ? value : null;
}

function optionalStr(record: Record<string, unknown>, key: string): string | null {
  const value = record[key];
  return typeof value === 'string' ? value : null;
}

function parseRole(value: unknown): TranscriptRole | null {
  return value === 'caller' || value === 'assistant' || value === 'agent' ? value : null;
}

function parseLine(value: unknown): TranscriptLine | null {
  if (!isRecord(value)) {
    return null;
  }
  const role = parseRole(value.role);
  const text = str(value, 'text');
  const ts = str(value, 'ts');
  return role !== null && text !== null && ts !== null ? { role, text, ts } : null;
}

function parseCall(value: unknown): LiveCall | null {
  if (!isRecord(value)) {
    return null;
  }
  const call_id = str(value, 'call_id');
  const call_sid = str(value, 'call_sid');
  const alias = str(value, 'alias');
  const masked = str(value, 'masked');
  const state = str(value, 'state');
  const started_at = str(value, 'started_at');
  const total_cost_usd = num(value, 'total_cost_usd');
  if (
    call_id === null ||
    call_sid === null ||
    alias === null ||
    masked === null ||
    state === null ||
    started_at === null ||
    total_cost_usd === null ||
    !Array.isArray(value.transcript)
  ) {
    return null;
  }
  const transcript: TranscriptLine[] = [];
  for (const raw of value.transcript) {
    const line = parseLine(raw);
    if (line === null) {
      return null;
    }
    transcript.push(line);
  }
  return {
    call_id,
    call_sid,
    alias,
    label: optionalStr(value, 'label'),
    masked,
    mode: optionalStr(value, 'mode'),
    state,
    started_at,
    transcript,
    total_cost_usd,
  };
}

/** Parses one server frame; returns `null` for malformed/unknown frames. */
export function parseLiveMessage(raw: string): LiveMessage | null {
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return null;
  }
  if (!isRecord(parsed)) {
    return null;
  }
  const type = parsed.type;
  if (type === 'snapshot') {
    if (!Array.isArray(parsed.calls)) {
      return null;
    }
    const calls: LiveCall[] = [];
    for (const item of parsed.calls) {
      const call = parseCall(item);
      if (call === null) {
        return null;
      }
      calls.push(call);
    }
    return { type: 'snapshot', calls };
  }
  if (type === 'call_started') {
    const call = parseCall(parsed.call);
    return call === null ? null : { type: 'call_started', call };
  }
  if (type === 'state_changed') {
    const call_id = str(parsed, 'call_id');
    const state = str(parsed, 'state');
    const ts = str(parsed, 'ts');
    return call_id !== null && state !== null && ts !== null
      ? { type: 'state_changed', call_id, state, ts }
      : null;
  }
  if (type === 'transcript') {
    const call_id = str(parsed, 'call_id');
    const role = parseRole(parsed.role);
    const text = str(parsed, 'text');
    const ts = str(parsed, 'ts');
    return call_id !== null && role !== null && text !== null && ts !== null
      ? { type: 'transcript', call_id, role, text, ts }
      : null;
  }
  if (type === 'usage') {
    const call_id = str(parsed, 'call_id');
    const task = str(parsed, 'task');
    const model = str(parsed, 'model');
    const input_tokens = num(parsed, 'input_tokens');
    const output_tokens = num(parsed, 'output_tokens');
    const cost_usd = num(parsed, 'cost_usd');
    const total_cost_usd = num(parsed, 'total_cost_usd');
    const ts = str(parsed, 'ts');
    return call_id !== null &&
      task !== null &&
      model !== null &&
      input_tokens !== null &&
      output_tokens !== null &&
      cost_usd !== null &&
      total_cost_usd !== null &&
      ts !== null
      ? {
          type: 'usage',
          call_id,
          task,
          model,
          input_tokens,
          output_tokens,
          cost_usd,
          total_cost_usd,
          ts,
        }
      : null;
  }
  if (type === 'call_ended') {
    const call_id = str(parsed, 'call_id');
    const ts = str(parsed, 'ts');
    return call_id !== null && ts !== null ? { type: 'call_ended', call_id, ts } : null;
  }
  return null;
}

const MAX_CLIENT_LINES = 200;

/** Applies one validated frame to the active-call list. */
export function applyLiveMessage(calls: LiveCall[], message: LiveMessage): LiveCall[] {
  switch (message.type) {
    case 'snapshot':
      return [...message.calls];
    case 'call_started':
      if (calls.some((call) => call.call_id === message.call.call_id)) {
        return calls.map((call) => (call.call_id === message.call.call_id ? message.call : call));
      }
      return [...calls, message.call];
    case 'state_changed':
      return calls.map((call) =>
        call.call_id === message.call_id ? { ...call, state: message.state } : call,
      );
    case 'transcript':
      return calls.map((call) =>
        call.call_id === message.call_id
          ? {
              ...call,
              transcript: [
                ...call.transcript,
                { role: message.role, text: message.text, ts: message.ts },
              ].slice(-MAX_CLIENT_LINES),
            }
          : call,
      );
    case 'usage':
      return calls.map((call) =>
        call.call_id === message.call_id
          ? { ...call, total_cost_usd: message.total_cost_usd }
          : call,
      );
    case 'call_ended':
      return calls.filter((call) => call.call_id !== message.call_id);
  }
}
