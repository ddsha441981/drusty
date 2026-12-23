import { vi } from 'vitest';
import type { ModeOutcome, ModePolicy, ModeRow } from '../modesApi';

export interface WireRequest {
  method: string;
  url: string;
  body: string | null;
}

export interface ModesFake {
  requests: WireRequest[];
  responses: string[];
  modes: ModeRow[];
  stats: ModeOutcome[];
  failNext: { status: number; error: string } | null;
}

type Json = Record<string, unknown>;

function asObject(value: unknown): Json {
  return typeof value === 'object' && value !== null ? (value as Json) : {};
}

function promptVersion(prompt: string, card: string): string {
  let hash = 2166136261;
  const text = `${prompt}\u001f${card}`;
  for (let index = 0; index < text.length; index += 1) {
    hash ^= text.charCodeAt(index);
    hash = Math.imul(hash, 16777619) >>> 0;
  }
  return hash.toString(16).padStart(8, '0').repeat(2);
}

const DEFAULT_POLICY: ModePolicy = {
  detail_sharing: 'availability_only',
  transfer: 'owner_approval',
  take_message: true,
  schedule_callback: true,
  caller_memory_depth: 2,
};

function seedMode(
  name: string,
  voice: string,
  language: ModeRow['language_mix'],
  prompt: string,
  policy: ModePolicy = DEFAULT_POLICY,
): ModeRow {
  const card = `Owner availability: {{availability}}. (${name} card)`;
  return {
    name,
    persona_name: 'drusty',
    system_prompt: prompt,
    voice,
    rate: 1.0,
    language_mix: language,
    policy,
    context_card: card,
    enabled: true,
    prompt_version: promptVersion(prompt, card),
    updated_at: '2026-12-23T08:00:00Z',
  };
}

const INTERVIEW_PROMPT = 'You are drusty in Interview mode. Speak formal English.';

export function seedModes(): ModeRow[] {
  return [
    seedMode('anonymous', 'hinglish-neutral', 'hinglish', 'Anonymous mode prompt.', {
      ...DEFAULT_POLICY,
      detail_sharing: 'none',
      schedule_callback: false,
    }),
    seedMode('family', 'hinglish-warm', 'hinglish', 'Family mode prompt.'),
    seedMode('friend', 'hinglish-friendly', 'hinglish', 'Friend mode prompt.'),
    seedMode('girlfriend', 'hinglish-warm', 'hinglish', 'Girlfriend placeholder prompt.'),
    seedMode('interview', 'english-formal', 'english', INTERVIEW_PROMPT),
    seedMode('normal', 'hinglish-neutral', 'hinglish', 'Normal mode prompt.'),
    seedMode('other', 'hinglish-neutral', 'hinglish', 'Other fallback prompt.'),
    seedMode('spam', 'hinglish-neutral', 'hinglish', 'Spam handling prompt.', {
      ...DEFAULT_POLICY,
      detail_sharing: 'none',
      transfer: 'never',
      take_message: false,
      schedule_callback: false,
    }),
  ];
}

export function installModesFake(
  overrides: Partial<Pick<ModesFake, 'modes' | 'stats' | 'failNext'>> & {
    disabled?: string[];
  } = {},
): ModesFake {
  const modes = (overrides.modes ?? seedModes()).map((mode) => ({
    ...mode,
    enabled: overrides.disabled?.includes(mode.name) === true ? false : mode.enabled,
  }));
  const interview = modes.find((mode) => mode.name === 'interview');
  const currentVersion = interview?.prompt_version ?? promptVersion(INTERVIEW_PROMPT, '');
  const fake: ModesFake = {
    requests: [],
    responses: [],
    modes,
    stats: overrides.stats ?? [
      {
        mode: 'interview',
        prompt_version: currentVersion,
        up: 3,
        down: 1,
        total: 4,
        up_rate_bps: 7500,
      },
      {
        mode: 'interview',
        prompt_version: '0000000000000000',
        up: 9,
        down: 0,
        total: 9,
        up_rate_bps: 10000,
      },
    ],
    failNext: overrides.failNext ?? null,
  };

  const json = (body: Json, status = 200): Response => {
    const text = JSON.stringify(body);
    fake.responses.push(text);
    return new Response(text, { status, headers: { 'Content-Type': 'application/json' } });
  };

  const applyUpdate = (row: ModeRow, body: Json): ModeRow => {
    const next: ModeRow = { ...row };
    if (typeof body.persona_name === 'string') next.persona_name = body.persona_name;
    if (typeof body.system_prompt === 'string') next.system_prompt = body.system_prompt;
    if (typeof body.voice === 'string') next.voice = body.voice;
    if (typeof body.rate === 'number') next.rate = body.rate;
    if (body.language_mix === 'hinglish' || body.language_mix === 'hindi') {
      next.language_mix = body.language_mix;
    } else if (body.language_mix === 'english') {
      next.language_mix = 'english';
    }
    if (typeof body.context_card === 'string') next.context_card = body.context_card;
    if (typeof body.enabled === 'boolean') next.enabled = body.enabled;
    const policy = asObject(body.policy);
    if (Object.keys(policy).length > 0) next.policy = { ...row.policy, ...policy } as ModePolicy;
    next.prompt_version = promptVersion(next.system_prompt, next.context_card);
    next.updated_at = '2026-12-24T10:00:00Z';
    return next;
  };

  const handle = (method: string, url: string, body: unknown): Response => {
    if (url === '/modes' && method === 'GET') {
      return json({ modes: fake.modes as unknown as Json[] });
    }
    if (url === '/feedback/stats' && method === 'GET') {
      return json({ modes: fake.stats as unknown as Json[], monthly: [] });
    }
    if (url.startsWith('/modes/') && method === 'PUT') {
      if (fake.failNext !== null) {
        const failure = fake.failNext;
        fake.failNext = null;
        return json({ error: failure.error }, failure.status);
      }
      const name = decodeURIComponent(url.slice('/modes/'.length));
      const index = fake.modes.findIndex((mode) => mode.name === name);
      if (index === -1) return json({ error: 'mode not found' }, 404);
      const current = fake.modes[index];
      if (current === undefined) return json({ error: 'mode not found' }, 404);
      const updated = applyUpdate(current, asObject(body));
      fake.modes[index] = updated;
      return json(updated as unknown as Json);
    }
    return json({ error: 'not found' }, 404);
  };

  const fetchMock = vi.fn(
    async (input: string | URL | Request, init?: RequestInit): Promise<Response> => {
      const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
      const method = init?.method ?? 'GET';
      const body = typeof init?.body === 'string' ? init.body : null;
      fake.requests.push({ method, url, body });
      const parsed: unknown = body === null ? undefined : JSON.parse(body);
      return handle(method, url, parsed);
    },
  );
  vi.stubGlobal('fetch', fetchMock);
  return fake;
}
