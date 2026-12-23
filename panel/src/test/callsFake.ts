import { vi } from 'vitest';

export interface WireRequest {
  method: string;
  url: string;
}

interface FakeTranscript {
  role: string;
  ts: string;
  text_masked: string;
}

interface FakeFeedback {
  rating: 'up' | 'down';
  prompt_version: string;
  updated_at: string;
}

export interface FakeCall {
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
  feedback: FakeFeedback | null;
  transcript: FakeTranscript[];
}

export interface CallsFake {
  requests: WireRequest[];
  calls: FakeCall[];
}

export interface CallsFakeOptions {
  calls?: FakeCall[];
  failList?: boolean;
}

export function seedCalls(): FakeCall[] {
  return [
    {
      id: 'call-1111',
      call_sid: 'CA-T064-1',
      alias: 'CALLER-A',
      mode: 'interview',
      flow: 'message',
      started_at: '2026-12-20T09:00:00Z',
      ended_at: '2026-12-20T09:02:00Z',
      consent_note: 'recording_consent_granted',
      urgency_max: 2,
      summary: 'HR called about the DevOps role.',
      action_items: ['Call back HR', 'Share slot'],
      reason: 'Job interview follow-up',
      feedback: {
        rating: 'up',
        prompt_version: 'prompt-v1-11111111',
        updated_at: '2026-12-20T10:00:00Z',
      },
      transcript: [
        {
          role: 'caller',
          ts: '2026-12-20T09:00:05Z',
          text_masked: 'I wanted to check the payment status for the invoice.',
        },
        {
          role: 'assistant',
          ts: '2026-12-20T09:00:09Z',
          text_masked: 'Sure, I can note that for the owner. Caller number 98xxxx3210 is masked.',
        },
      ],
    },
    {
      id: 'call-2222',
      call_sid: 'CA-T064-2',
      alias: 'CALLER-B',
      mode: 'family',
      flow: 'callback',
      started_at: '2026-12-22T15:30:00Z',
      ended_at: null,
      consent_note: 'recording_consent_declined',
      urgency_max: 4,
      summary: null,
      action_items: [],
      reason: 'Pending payment reminder',
      feedback: {
        rating: 'down',
        prompt_version: 'prompt-v1-22222222',
        updated_at: '2026-12-22T16:00:00Z',
      },
      transcript: [],
    },
    {
      id: 'call-3333',
      call_sid: 'CA-T064-3',
      alias: 'CALLER-C',
      mode: 'interview',
      flow: 'message',
      started_at: '2026-12-23T11:15:00Z',
      ended_at: '2026-12-23T11:16:00Z',
      consent_note: 'recording_consent_granted',
      urgency_max: 1,
      summary: 'Recruiter confirmed the interview slot.',
      action_items: ['Confirm slot'],
      reason: null,
      feedback: null,
      transcript: [
        {
          role: 'caller',
          ts: '2026-12-23T11:15:10Z',
          text_masked: 'The interview slot works for me.',
        },
      ],
    },
  ];
}

export function manyCalls(count: number): FakeCall[] {
  const calls: FakeCall[] = [];
  for (let index = 0; index < count; index += 1) {
    const day = String((index % 28) + 1).padStart(2, '0');
    const number = String(index + 1).padStart(2, '0');
    calls.push({
      id: `bulk-${number}`,
      call_sid: `CA-BULK-${number}`,
      alias: `CALLER-${number}`,
      mode: 'normal',
      flow: 'message',
      started_at: `2026-11-${day}T08:00:00Z`,
      ended_at: null,
      consent_note: 'recording_consent_granted',
      urgency_max: 0,
      summary: `Call number ${number}`,
      action_items: [],
      reason: null,
      feedback: null,
      transcript: [],
    });
  }
  return calls;
}

function jsonResponse(body: unknown, status: number): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'Content-Type': 'application/json' },
  });
}

function listRow(call: FakeCall): Record<string, unknown> {
  const { transcript: _transcript, feedback, ...rest } = call;
  void _transcript;
  return { ...rest, feedback: feedback?.rating ?? null };
}

function detailBody(call: FakeCall): Record<string, unknown> {
  return {
    ...call,
    transcript: call.transcript.map((line, index) => ({
      id: `${call.id}-line-${index}`,
      call_id: call.id,
      role: line.role,
      ts: line.ts,
      text_masked: line.text_masked,
    })),
  };
}

function matchFilters(call: FakeCall, params: URLSearchParams): boolean {
  const mode = params.get('mode');
  const feedback = params.get('feedback');
  const from = params.get('from');
  const to = params.get('to');
  if (mode !== null && call.mode !== mode) return false;
  if (feedback === 'none' && call.feedback !== null) return false;
  if (feedback === 'up' && call.feedback?.rating !== 'up') return false;
  if (feedback === 'down' && call.feedback?.rating !== 'down') return false;
  const day = call.started_at.slice(0, 10);
  if (from !== null && day < from) return false;
  if (to !== null && day > to) return false;
  return true;
}

function parseQuery(url: string): { path: string; params: URLSearchParams } {
  const index = url.indexOf('?');
  if (index === -1) return { path: url, params: new URLSearchParams() };
  return { path: url.slice(0, index), params: new URLSearchParams(url.slice(index + 1)) };
}

export function installCallsFake(options: CallsFakeOptions = {}): CallsFake {
  const fake: CallsFake = {
    requests: [],
    calls: options.calls ?? seedCalls(),
  };
  const fetchMock = vi.fn(async (input: string | URL | Request): Promise<Response> => {
    const raw = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
    const { path, params } = parseQuery(raw);
    fake.requests.push({ method: 'GET', url: raw });
    if (path === '/calls') {
      if (options.failList === true) {
        return jsonResponse({ error: 'database unavailable' }, 500);
      }
      const limit = Number(params.get('limit') ?? '20');
      const offset = Number(params.get('offset') ?? '0');
      const matched = fake.calls
        .filter((call) => matchFilters(call, params))
        .sort((a, b) => (a.started_at < b.started_at ? 1 : a.started_at > b.started_at ? -1 : 0));
      const page = matched.slice(offset, offset + limit);
      return jsonResponse({ calls: page.map(listRow), total: matched.length, limit, offset }, 200);
    }
    if (path === '/calls/search') {
      const query = (params.get('q') ?? '').trim();
      if (query === '') return jsonResponse({ error: 'query is required' }, 400);
      if (/\d{7,}/.test(query)) {
        return jsonResponse({ error: 'query must not contain a phone number' }, 400);
      }
      if (query.length > 128) {
        return jsonResponse({ error: 'query must be at most 128 characters' }, 400);
      }
      const limit = Number(params.get('limit') ?? '20');
      const needle = query.toLowerCase();
      const hits: Record<string, unknown>[] = [];
      for (const call of fake.calls) {
        for (const line of call.transcript) {
          if (!line.text_masked.toLowerCase().includes(needle)) continue;
          hits.push({
            call_id: call.id,
            call_sid: call.call_sid,
            alias: call.alias,
            role: line.role,
            ts: line.ts,
            text_masked: line.text_masked,
          });
          if (hits.length >= limit) break;
        }
      }
      return jsonResponse({ query, hits }, 200);
    }
    if (path.startsWith('/calls/')) {
      const id = decodeURIComponent(path.slice('/calls/'.length));
      const call = fake.calls.find((item) => item.id === id);
      if (call === undefined) return jsonResponse({ error: 'call not found' }, 404);
      return jsonResponse(detailBody(call), 200);
    }
    return new Response('not found', { status: 404 });
  });
  vi.stubGlobal('fetch', fetchMock);
  return fake;
}
