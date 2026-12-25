#!/usr/bin/env node
// T-024 Gemini Live S2S baseline spike.
// Node 22 built-ins only. Run: node --env-file=.env scripts/spikes/t024-s2s-shootout.mjs
// Optional args: --categories=hr,family (subset), --model=gemini-live-1
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(__dirname, '../..');
const FIXTURE_FILE = path.join(__dirname, 't024-fixtures.json');
const PCM_DIR = path.join(ROOT, '.fixtures/benchmarks/t026/audio16k');
const OUT_DIR = path.join(ROOT, '.fixtures/benchmarks/t024');
const OUT_FILE = path.join(ROOT, 'references/benchmarks/2026-12-24-t024-data.json');

const SAMPLE_RATE_IN = 16000;
const SAMPLE_RATE_OUT = 24000;
const BYTES_PER_MS_IN = (SAMPLE_RATE_IN * 2) / 1000; // 32
const BYTES_PER_MS_OUT = (SAMPLE_RATE_OUT * 2) / 1000; // 48
const CHUNK_BYTES = 3200; // 100 ms at 16 kHz s16le
const CHUNK_MS = 100;
const SILENCE_AMP_THRESHOLD = 300;
const TURN_TIMEOUT_MS = 20000;
const USAGE_GRACE_MS = 400;

const DEFAULT_MODEL = 'gemini-live-1';
const SYSTEM_PROMPT =
  "You are Drusty, an AI call secretary answering the owner's phone in India. The caller may be HR/recruiter, family, a friend, delivery/service, or spam. Reply in natural Hinglish (Hindi + English code-mix) in 1-2 short spoken sentences. HR/service: confirm and note the details briefly. Family/friends: be warm and say the owner will get back. Spam/scam: politely decline and never share OTP, bank details, or personal info.";

const args = new Map(
  process.argv.slice(2).map((a) => {
    const [k, v] = a.replace(/^--/, '').split('=');
    return [k, v ?? 'true'];
  }),
);
const MODEL = args.get('model') || DEFAULT_MODEL;
const CATEGORY_FILTER = args.get('categories') ? new Set(args.get('categories').split(',')) : null;

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const waitUntil = async (t) => {
  const d = t - performance.now();
  if (d > 0) await sleep(d);
};
const r1 = (x) => (x == null || Number.isNaN(x) ? null : Math.round(x * 10) / 10);

function trimSilence(pcm) {
  const samples = pcm.length / 2;
  let first = -1;
  let last = -1;
  for (let i = 0; i < samples; i++) {
    if (Math.abs(pcm.readInt16LE(i * 2)) > SILENCE_AMP_THRESHOLD) { first = i; break; }
  }
  for (let i = samples - 1; i >= 0; i--) {
    if (Math.abs(pcm.readInt16LE(i * 2)) > SILENCE_AMP_THRESHOLD) { last = i; break; }
  }
  if (first < 0 || last <= first) return { pcm, leadTrimMs: 0, trailTrimMs: 0 };
  const startByte = first * 2;
  const endByte = (last + 1) * 2;
  return {
    pcm: pcm.subarray(startByte, endByte),
    leadTrimMs: r1(startByte / BYTES_PER_MS_IN),
    trailTrimMs: r1((pcm.length - endByte) / BYTES_PER_MS_IN),
  };
}

function pcmToWav(pcm, sampleRate) {
  const hdr = Buffer.alloc(44);
  hdr.write('RIFF', 0);
  hdr.writeUInt32LE(36 + pcm.length, 4);
  hdr.write('WAVE', 8);
  hdr.write('fmt ', 12);
  hdr.writeUInt32LE(16, 16);
  hdr.writeUInt16LE(1, 20);
  hdr.writeUInt16LE(1, 22);
  hdr.writeUInt32LE(sampleRate, 24);
  hdr.writeUInt32LE(sampleRate * 2, 28);
  hdr.writeUInt16LE(2, 32);
  hdr.writeUInt16LE(16, 34);
  hdr.write('data', 36);
  hdr.writeUInt32LE(pcm.length, 40);
  return Buffer.concat([hdr, pcm]);
}

function stats(arr) {
  if (arr.length === 0) return null;
  const sorted = [...arr].sort((a, b) => a - b);
  const sum = arr.reduce((a, b) => a + b, 0);
  const pct = (q) => sorted[Math.min(sorted.length - 1, Math.max(0, Math.ceil(q * sorted.length) - 1))];
  return {
    n: arr.length,
    min: r1(sorted[0]),
    p50: r1(pct(0.5)),
    p95: r1(pct(0.95)),
    max: r1(sorted[sorted.length - 1]),
    mean: r1(sum / arr.length),
  };
}

function runSession({ category, fixtures, key }) {
  return new Promise((resolve) => {
    const url = `wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent?key=${key}`;
    const tConnect = performance.now();
    const ws = new WebSocket(url);
    const result = {
      model: MODEL,
      category,
      wsOpenMs: null,
      setupMs: null,
      turns: [],
      error: null,
      closeCode: null,
      closeReason: null,
      quotaError: false,
    };
    let setupResolve;
    let setupReject;
    const setupPromise = new Promise((res, rej) => { setupResolve = res; setupReject = rej; });
    let activeTurn = null;
    let sessionDone = false;
    const setupMessage = {
      setup: {
        model: `models/${MODEL}`,
        generationConfig: { responseModalities: ['AUDIO'] },
        outputAudioTranscription: {},
        inputAudioTranscription: {},
        systemInstruction: { parts: [{ text: SYSTEM_PROMPT }] },
      },
    };
    const finishTurn = (turn, extra = {}) => {
      if (!turn || turn.done) return;
      turn.done = true;
      if (turn.graceTimer) clearTimeout(turn.graceTimer);
      if (turn.timeoutTimer) clearTimeout(turn.timeoutTimer);
      const out = {
        model: MODEL,
        category: turn.category,
        id: turn.id,
        turnIndex: turn.turnIndex,
        speechMs: turn.speechMs,
        leadTrimMs: turn.leadTrimMs,
        trailTrimMs: turn.trailTrimMs,
        ttfaMs: turn.firstAudioAt != null && turn.tEnd != null ? r1(turn.firstAudioAt - turn.tEnd) : null,
        firstOutputTranscriptionMs: turn.firstOutputTransAt != null && turn.tEnd != null ? r1(turn.firstOutputTransAt - turn.tEnd) : null,
        firstInputTranscriptionMs: turn.firstInputTransAt != null && turn.tEnd != null ? r1(turn.firstInputTransAt - turn.tEnd) : null,
        turnCompleteMs: turn.turnCompleteAt != null && turn.tEnd != null ? r1(turn.turnCompleteAt - turn.tEnd) : null,
        inputTranscript: turn.inputTranscript.replace(/\s+/g, ' ').trim(),
        outputTranscript: turn.outputTranscript.replace(/\s+/g, ' ').trim(),
        audioBytes: turn.audioBytes,
        audioMs: r1(turn.audioBytes / BYTES_PER_MS_OUT),
        audioChunks: turn.audioChunksCount,
        usage: turn.usage || null,
        interrupted: !!turn.interrupted,
        error: turn.error || extra.error || null,
        ...extra,
      };
      out.timedOut = !!extra.timedOut;
      if (turn.audioChunks.length > 0) {
        const pcm = Buffer.concat(turn.audioChunks);
        const wavPath = path.join(OUT_DIR, MODEL, `${String(turn.id).padStart(2, '0')}-${turn.category}.wav`);
        fs.mkdirSync(path.dirname(wavPath), { recursive: true });
        fs.writeFileSync(wavPath, pcmToWav(pcm, SAMPLE_RATE_OUT));
        out.wav = path.relative(ROOT, wavPath);
      }
      result.turns.push(out);
      if (turn._resolve) turn._resolve(out);
    };
    const finishSession = () => {
      if (sessionDone) return;
      sessionDone = true;
      if (activeTurn && !activeTurn.done) finishTurn(activeTurn, { error: result.error || 'session closed' });
      try { ws.close(); } catch {}
      resolve(result);
    };
    ws.onopen = () => {
      result.wsOpenMs = r1(performance.now() - tConnect);
      try { ws.send(JSON.stringify(setupMessage)); } catch (e) { result.error = `send setup failed: ${e?.message || e}`; setupReject(new Error(result.error)); }
    };
    ws.onerror = (e) => {
      result.error = e?.message || 'ws error';
      if (!result.setupMs) setupReject(new Error(result.error));
      if (activeTurn && !activeTurn.done) finishTurn(activeTurn, { error: result.error });
    };
    ws.onclose = (e) => {
      result.closeCode = e.code;
      result.closeReason = e.reason;
      if (!result.setupMs) setupReject(new Error(`closed before setup: ${e.code} ${e.reason}`));
      finishSession();
    };
    ws.onmessage = async (ev) => {
      const now = performance.now();
      let m;
      try {
        const raw = typeof ev.data === 'string' ? ev.data : await ev.data.text();
        m = JSON.parse(raw);
      } catch { return; }
      if (m.setupComplete) {
        result.setupMs = r1(now - tConnect);
        setupResolve();
        return;
      }
      if (m.error) {
        const code = m.error.code;
        const status = m.error.status || '';
        const msg = `${code ?? ''} ${status} ${m.error.message || ''}`.trim();
        result.error = msg;
        if (code === 429 || /RESOURCE_EXHAUSTED|quota|rate limit/i.test(msg)) result.quotaError = true;
        if (activeTurn && !activeTurn.done) activeTurn.error = msg;
        return;
      }
      if (m.usageMetadata && activeTurn) activeTurn.usage = m.usageMetadata;
      const sc = m.serverContent;
      if (!sc || !activeTurn) return;
      const t = activeTurn;
      if (sc.inputTranscription?.text) {
        if (t.firstInputTransAt == null) t.firstInputTransAt = now;
        t.inputTranscript += sc.inputTranscription.text;
      }
      if (sc.outputTranscription?.text) {
        if (t.firstOutputTransAt == null) t.firstOutputTransAt = now;
        t.outputTranscript += sc.outputTranscription.text;
      }
      if (sc.interrupted) t.interrupted = true;
      if (sc.modelTurn?.parts) {
        for (const p of sc.modelTurn.parts) {
          if (p.inlineData?.data) {
            if (t.firstAudioAt == null) t.firstAudioAt = now;
            const buf = Buffer.from(p.inlineData.data, 'base64');
            t.audioChunks.push(buf);
            t.audioBytes += buf.length;
            t.audioChunksCount += 1;
          }
        }
      }
      if (sc.turnComplete && t.turnCompleteAt == null) {
        t.turnCompleteAt = now;
        t.graceTimer = setTimeout(() => finishTurn(t), USAGE_GRACE_MS);
      }
    };
    (async () => {
      try {
        await setupPromise;
      } catch {
        finishSession();
        return;
      }
      for (let idx = 0; idx < fixtures.length; idx++) {
        if (sessionDone || result.quotaError) break;
        const fx = fixtures[idx];
        const clip = path.join(PCM_DIR, `${String(fx.id).padStart(2, '0')}-${fx.category}.pcm`);
        if (!fs.existsSync(clip)) throw new Error(`missing audio clip ${clip}`);
        const rawPcm = fs.readFileSync(clip);
        const { pcm, leadTrimMs, trailTrimMs } = trimSilence(rawPcm);
        const nChunks = Math.ceil(pcm.length / CHUNK_BYTES);
        const lastChunkBytes = pcm.length - (nChunks - 1) * CHUNK_BYTES;
        const lastChunkMs = lastChunkBytes / BYTES_PER_MS_IN;
        const turn = {
          id: fx.id,
          category: fx.category,
          turnIndex: idx,
          speechMs: r1(pcm.length / BYTES_PER_MS_IN),
          leadTrimMs,
          trailTrimMs,
          audioChunks: [],
          audioBytes: 0,
          audioChunksCount: 0,
          inputTranscript: '',
          outputTranscript: '',
          tEnd: null,
          firstAudioAt: null,
          firstOutputTransAt: null,
          firstInputTransAt: null,
          turnCompleteAt: null,
          usage: null,
          error: null,
          interrupted: false,
          done: false,
        };
        activeTurn = turn;
        const turnPromise = new Promise((res) => { turn._resolve = res; });
        turn.timeoutTimer = setTimeout(() => finishTurn(turn, { timedOut: true }), TURN_TIMEOUT_MS);
        const base = performance.now() + 50;
        for (let i = 0; i < nChunks; i++) {
          await waitUntil(base + i * CHUNK_MS);
          if (sessionDone) break;
          const c = pcm.subarray(i * CHUNK_BYTES, Math.min(pcm.length, (i + 1) * CHUNK_BYTES));
          ws.send(JSON.stringify({ realtimeInput: { audio: { data: c.toString('base64'), mimeType: 'audio/pcm;rate=16000' } } }));
        }
        const speechEndAt = base + (nChunks - 1) * CHUNK_MS + lastChunkMs;
        await waitUntil(speechEndAt);
        if (!sessionDone) {
          turn.tEnd = performance.now();
          ws.send(JSON.stringify({ realtimeInput: { audioStreamEnd: true } }));
          await turnPromise;
        }
        activeTurn = null;
        // brief settle between turns (history + output playback is measured separately)
        await sleep(200);
      }
      if (!result.quotaError) {
        try { ws.close(1000, 'done'); } catch {}
        setTimeout(finishSession, 1000);
      } else {
        finishSession();
      }
    })();
  });
}

function summarize(sessions) {
  const turns = sessions.flatMap((s) => s.turns);
  const ok = turns.filter((t) => !t.error && !t.timedOut && t.ttfaMs != null);
  const ttfa = ok.map((t) => t.ttfaMs);
  const turnComplete = ok.map((t) => t.turnCompleteMs).filter((v) => v != null);
  const firstOut = ok.map((t) => t.firstOutputTranscriptionMs).filter((v) => v != null);
  const firstIn = turns.map((t) => t.firstInputTranscriptionMs).filter((v) => v != null);
  const speechMs = ok.map((t) => t.speechMs);
  const audioMs = ok.map((t) => t.audioMs);
  const usageAgg = {
    promptTokens: 0,
    responseTokens: 0,
    thoughtsTokens: 0,
    inputTextTokens: 0,
    inputAudioTokens: 0,
    outputTextTokens: 0,
    outputAudioTokens: 0,
    turnsWithUsage: 0,
  };
  for (const t of ok) {
    const u = t.usage;
    if (!u) continue;
    usageAgg.turnsWithUsage += 1;
    usageAgg.promptTokens += u.promptTokenCount || 0;
    usageAgg.responseTokens += u.responseTokenCount || 0;
    usageAgg.thoughtsTokens += u.thoughtsTokenCount || 0;
    for (const d of u.promptTokensDetails || []) {
      if (d.modality === 'AUDIO') usageAgg.inputAudioTokens += d.tokenCount || 0;
      else usageAgg.inputTextTokens += d.tokenCount || 0;
    }
    for (const d of u.responseTokensDetails || []) {
      if (d.modality === 'AUDIO') usageAgg.outputAudioTokens += d.tokenCount || 0;
      else usageAgg.outputTextTokens += d.tokenCount || 0;
    }
  }
  // Paid-tier estimate (USD; tokens pricing from g-pricing.md):
  // input audio $3/M, input text $0.75/M, output audio $12/M, output/thinking text $4.50/M.
  const usd = {
    inputAudio: (usageAgg.inputAudioTokens / 1e6) * 3.0,
    inputText: (usageAgg.inputTextTokens / 1e6) * 0.75,
    outputAudio: (usageAgg.outputAudioTokens / 1e6) * 12.0,
    outputTextAndThinking: ((usageAgg.outputTextTokens + usageAgg.thoughtsTokens) / 1e6) * 4.5,
  };
  const paidTotalUsd = Object.values(usd).reduce((a, b) => a + b, 0);
  const totalInputAudioMin = usageAgg.inputAudioTokens / 25 / 60; // 25 audio tokens/sec
  const totalOutputAudioMin = usageAgg.outputAudioTokens / 25 / 60;
  const totalSpeechMin = speechMs.reduce((a, b) => a + b, 0) / 60000;
  const totalOutputMin = audioMs.reduce((a, b) => a + b, 0) / 60000;
  const durationOutputRatio = totalSpeechMin > 0 ? totalOutputMin / totalSpeechMin : null;
  const paidCostPerInputMinUsd = totalSpeechMin > 0 ? paidTotalUsd / totalSpeechMin : null;
  const paidCostPerInputMinUsdWithoutThinking = totalSpeechMin > 0 ? (paidTotalUsd - usd.outputTextAndThinking) / totalSpeechMin : null;
  const separateChainPerMinInr = 0.49 + (durationOutputRatio ?? 0) * 2.0986; // ASR ₹0.49/min + Bulbul ₹2.0986/output-min (brain excluded, lower bound)
  const inrPerUsd = 92.913407;
  const separateChainPerMinUsd = separateChainPerMinInr / inrPerUsd;
  const tokensPerSecCheck = {
    note: 'audio token rate = 25 tok/s (1500/min); summed input audio tokens include accumulated session history across turns, so paid estimate is a conservative upper bound',
    outputTokensPerAudioSec: totalOutputAudioMin > 0 ? usageAgg.outputAudioTokens / (totalOutputAudioMin * 60) : null,
  };
  return {
    sessionCount: sessions.length,
    turns: turns.length,
    turnsOk: ok.length,
    turnsTimedOut: turns.filter((t) => t.timedOut).length,
    turnsError: turns.filter((t) => t.error).length,
    sessionsWithError: sessions.filter((s) => s.error).length,
    quotaErrors: sessions.filter((s) => s.quotaError).length + turns.filter((t) => /RESOURCE_EXHAUSTED|quota/i.test(t.error || '')).length,
    ttfaStats: stats(ttfa),
    turnCompleteStats: stats(turnComplete),
    firstOutputTranscriptionStats: stats(firstOut),
    firstInputTranscriptionStats: stats(firstIn),
    speechMsStats: stats(speechMs),
    audioMsStats: stats(audioMs),
    totalSpeechMin: Math.round(totalSpeechMin * 1000) / 1000,
    totalOutputAudioMin: Math.round(totalOutputMin * 1000) / 1000,
    usage: usageAgg,
    pricing: {
      paidTierPer1MUsd: { inputAudio: 3.0, inputText: 0.75, outputAudio: 12.0, outputTextAndThinking: 4.5 },
      paidEstimateUsd: Object.fromEntries(Object.entries(usd).map(([k, v]) => [k, Math.round(v * 1e6) / 1e6])),
      paidTotalUsd: Math.round(paidTotalUsd * 1e6) / 1e6,
      paidCostPerInputMinUsd: paidCostPerInputMinUsd == null ? null : Math.round(paidCostPerInputMinUsd * 1e5) / 1e5,
      paidCostPerInputMinUsdWithoutThinking: paidCostPerInputMinUsdWithoutThinking == null ? null : Math.round(paidCostPerInputMinUsdWithoutThinking * 1e5) / 1e5,
      outputToInputAudioDurationRatio: durationOutputRatio == null ? null : Math.round(durationOutputRatio * 1000) / 1000,
      paidEstimateCaveat: 'summed promptTokenCount includes accumulated session history (audio grows per turn); without implicit-cache discount this over-estimates a fresh per-turn session',
      separateChainLowerBoundPerInputMinInr: Math.round(separateChainPerMinInr * 1000) / 1000,
      separateChainLowerBoundUsd: Math.round(separateChainPerMinUsd * 1e5) / 1e5,
      twoXSeparateChainUsd: Math.round(separateChainPerMinUsd * 2 * 1e5) / 1e5,
      paidToSeparateChainRatio: paidCostPerInputMinUsd == null ? null : Math.round((paidCostPerInputMinUsd / separateChainPerMinUsd) * 1000) / 1000,
      freeTierActualUsd: 0,
      costGate:
        paidCostPerInputMinUsd == null
          ? 'unknown'
          : (paidCostPerMinUsdCheck(paidCostPerInputMinUsd, separateChainPerMinUsd * 2) ? 'pass' : 'borderline') +
            ' — paid upper-bound ' + (Math.round((paidCostPerInputMinUsd / separateChainPerMinUsd) * 1000) / 1000) + 'x separate-chain lower bound (threshold 2x); no implicit-cache discount; brain LLM excluded from separate chain',
      tokenRateCheck: tokensPerSecCheck,
      inrPerUsd,
    },
    sessionDetails: sessions.map((s) => ({ category: s.category, wsOpenMs: s.wsOpenMs, setupMs: s.setupMs, turns: s.turns.length, error: s.error, closeCode: s.closeCode, closeReason: s.closeReason, quotaError: s.quotaError })),
  };
}

function paidCostPerMinUsdCheck(paid, threshold) {
  return paid <= threshold;
}

async function rateLimitProbe(key, n) {
  const url = `wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent?key=${key}`;
  const setup = (ws) =>
    ws.send(
      JSON.stringify({
        setup: {
          model: `models/${MODEL}`,
          generationConfig: { responseModalities: ['AUDIO'] },
          outputAudioTranscription: {},
          inputAudioTranscription: {},
          systemInstruction: { parts: [{ text: SYSTEM_PROMPT }] },
        },
      }),
    );
  const one = (idx) =>
    new Promise((resolve) => {
      const t0 = performance.now();
      const ws = new WebSocket(url);
      let done = false;
      const finish = (r) => {
        if (done) return;
        done = true;
        clearTimeout(timer);
        try { ws.close(); } catch {}
        resolve({ idx, ms: r1(performance.now() - t0), ...r });
      };
      const timer = setTimeout(() => finish({ outcome: 'timeout' }), 10000);
      ws.onopen = () => { try { setup(ws); } catch (e) { finish({ outcome: 'send_error', error: e?.message || String(e) }); } };
      ws.onmessage = async (ev) => {
        let m;
        try { m = JSON.parse(typeof ev.data === 'string' ? ev.data : await ev.data.text()); } catch { return; }
        if (m.setupComplete) finish({ outcome: 'setupComplete' });
        else if (m.error) finish({ outcome: 'error', error: `${m.error.code ?? ''} ${m.error.status || ''} ${m.error.message || ''}`.trim() });
      };
      ws.onerror = (e) => finish({ outcome: 'ws_error', error: e?.message || 'ws error' });
      ws.onclose = (e) => finish({ outcome: 'closed', code: e.code, reason: e.reason });
    });
  const results = await Promise.all(Array.from({ length: n }, (_, i) => one(i + 1)));
  return {
    generatedAt: new Date().toISOString(),
    model: MODEL,
    concurrentAttempts: n,
    concurrentLimitFreeTier: 5,
    rpmLimitFreeTier: 5,
    results,
    ok: results.filter((r) => r.outcome === 'setupComplete').length,
    failed: results.filter((r) => r.outcome !== 'setupComplete').length,
  };
}

async function main() {
  const key = process.env.GEMINI_API_KEY;
  if (!key) {
    console.error('GEMINI_API_KEY empty');
    process.exit(1);
  }
  if (args.has('rate-limit-probe')) {
    const n = Number(args.get('n') || 6);
    const res = await rateLimitProbe(key, n);
    const out = path.join(ROOT, 'references/benchmarks/2026-12-24-t024-rate-limit.json');
    fs.mkdirSync(path.dirname(out), { recursive: true });
    fs.writeFileSync(out, JSON.stringify(res, null, 2) + '\n');
    console.log(JSON.stringify(res, null, 2));
    return;
  }
  const fixtures = JSON.parse(fs.readFileSync(FIXTURE_FILE, 'utf8'));
  const categories = [...new Set(fixtures.map((f) => f.category))].filter((c) => !CATEGORY_FILTER || CATEGORY_FILTER.has(c));
  const sessions = [];
  for (const category of categories) {
    const catFixtures = fixtures.filter((f) => f.category === category);
    console.error(`session ${category}: ${catFixtures.length} turns`);
    const res = await runSession({ category, fixtures: catFixtures, key });
    sessions.push(res);
    for (const t of res.turns) {
      console.log(`${category} ${String(t.id).padStart(2, '0')} ttfa=${t.ttfaMs}ms turnComplete=${t.turnCompleteMs}ms audio=${t.audioMs}ms in="${(t.inputTranscript || '').slice(0, 60)}" out="${(t.outputTranscript || '').slice(0, 60)}"`);
    }
    if (res.error) console.error(`session ${category} error: ${res.error}`);
    if (res.quotaError) {
      console.error('quota/rate-limit error encountered; stopping remaining sessions');
      break;
    }
    await sleep(500);
  }
  let allSessions = sessions;
  if (args.has('merge') && fs.existsSync(OUT_FILE)) {
    try {
      const prev = JSON.parse(fs.readFileSync(OUT_FILE, 'utf8'));
      const doneCats = new Set(sessions.map((s) => s.category));
      const kept = (prev.sessions || []).filter((s) => !doneCats.has(s.category));
      allSessions = [...kept, ...sessions];
      console.error(`merged ${kept.length} prior session(s) + ${sessions.length} new session(s)`);
    } catch (e) {
      console.error(`merge skipped: ${e?.message || e}`);
    }
  }
  const summary = summarize(allSessions);
  const payload = {
    generatedAt: new Date().toISOString(),
    model: MODEL,
    protocol: {
      transport: 'BidiGenerateContent WebSocket',
      inputAudio: '16 kHz mono PCM16, T-025 Sarvam WAVs trimmed to speech bounds (|amp| > 300), streamed in real-time 100 ms chunks',
      endOfTurn: 'hybrid VAD: client-side VAD end trigger -> realtimeInput.audioStreamEnd=true at end of last speech chunk (docs: bypasses server default ~800 ms silence detection); server automatic VAD stays enabled',
      latencyDefinition: 'ttfaMs = first model inlineData audio chunk received - time audioStreamEnd sent at speech end; turnCompleteMs = serverContent.turnComplete - same t0; firstInputTranscriptionMs = first non-empty inputTranscription event - t0 (can be negative if it arrives during speech)',
      outputAudio: '24 kHz PCM16 base64 in serverContent.modelTurn.parts[].inlineData.data, saved as WAV for owner rubric',
      transcripts: 'serverContent.inputTranscription.text / outputTranscription.text pieces concatenated per turn',
      systemPrompt: SYSTEM_PROMPT,
      usagePricing: 'paid-tier estimate from usageMetadata: input audio $3/M, input text $0.75/M, output audio $12/M, output text + thinking $4.5/M; audio token rate 25 tok/s; free tier actual $0',
      separateChainBaseline: 'T-026 Sarvam ASR ₹0.49/min + T-025 Bulbul TTS ₹2.0986 per output audio min x measured output/input ratio; brain LLM cost excluded (lower bound); 2x threshold compared against these; ₹92.913407/USD',
    },
    summary,
    sessions: allSessions,
  };
  fs.mkdirSync(path.dirname(OUT_FILE), { recursive: true });
  fs.writeFileSync(OUT_FILE, JSON.stringify(payload, null, 2) + '\n');
  console.log(JSON.stringify(summary, null, 2));
}

main().catch((e) => {
  console.error('fatal', e?.stack || e);
  process.exit(1);
});
