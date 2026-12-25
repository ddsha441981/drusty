#!/usr/bin/env node
// T-026 ASR shootout: Deepgram Nova-3 (language=hi) vs Sarvam Saaras v4 (codemix).
// Node 22 built-ins only. Run: node --env-file=.env scripts/spikes/t026-asr-shootout.mjs
// Optional args: --limit=N (first N fixtures), --provider=deepgram|sarvam
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(__dirname, '../..');
const FIXTURE_FILE = path.join(__dirname, 't026-fixtures.json');
const PCM_DIR = path.join(ROOT, '.fixtures/benchmarks/t026/audio16k');
const OUT_FILE = path.join(ROOT, 'references/benchmarks/2026-12-24-t026-data.json');

const SAMPLE_RATE = 16000;
const BYTES_PER_MS = (SAMPLE_RATE * 2) / 1000; // s16le mono
const CHUNK_BYTES = 3200; // 100 ms
const CHUNK_MS = 100;
const SILENCE_CHUNKS = 15; // 1.5 s trailing silence to trigger endpointing
const HARD_TIMEOUT_MS = 30000;

const DEEPGRAM_URL =
  'wss://api.deepgram.com/v1/listen?model=nova-3&language=hi&encoding=linear16&sample_rate=16000&channels=1&interim_results=true&endpointing=500';
const SARVAM_URL =
  'wss://api.sarvam.ai/speech-to-text-realtime/ws?language_code=hi-IN&model=saaras:v4&stream_type=fast&endpointing=vad&encoding=linear16&sample_rate=16000&silence_duration_ms=500&mode=codemix';

// List PAYG streaming rates (verified 2026-12-24 in references/verified-facts.md).
const SARVAM_STT_INR_PER_MIN = 0.49;
const DEEPGRAM_STT_USD_PER_MIN = 0.0048; // Nova-3 Monolingual streaming promo; list $0.0077
const INR_PER_USD = 92.913407;

const RAW_NUM_WORDS = [
  'शून्य', 'एक', 'दो', 'तीन', 'चार', 'पाँच', 'पांच', 'छह', 'छः', 'सात', 'आठ', 'नौ', 'दस',
  'ग्यारह', 'बारह', 'तेरह', 'चौदह', 'पंद्रह', 'पन्द्रह', 'सोलह', 'सत्रह', 'अठारह', 'उन्नीस',
  'बीस', 'इक्कीस', 'बाईस', 'तेईस', 'चौबीस', 'पच्चीस', 'छब्बीस', 'सत्ताईस', 'अट्ठाईस', 'उनतीस',
  'तीस', 'इकतीस', 'बत्तीस', 'तैंतीस', 'चौंतीस', 'पैंतीस', 'छत्तीस', 'सैंतीस', 'अड़तीस', 'उनतालीस',
  'चालीस', 'इकतालीस', 'बयालीस', 'तैंतालीस', 'चवालीस', 'पैंतालीस', 'छियालीस', 'सैंतालीस', 'अड़तालीस', 'उनचास',
  'पचास', 'इक्यावन', 'बावन', 'तिरेपन', 'चौवन', 'पचपन', 'छप्पन', 'सत्तावन', 'अट्ठावन', 'उनसठ',
  'साठ', 'इकसठ', 'बासठ', 'तिरेसठ', 'चौंसठ', 'पैंसठ', 'छियासठ', 'सड़सठ', 'अड़सठ', 'उनहत्तर',
  'सत्तर', 'इकहत्तर', 'बहत्तर', 'तिहत्तर', 'चौहत्तर', 'पचहत्तर', 'छिहत्तर', 'सतहत्तर', 'अठहत्तर', 'उन्यासी',
  'अस्सी', 'इक्यासी', 'बयासी', 'तिरासी', 'चौरासी', 'पचासी', 'छियासी', 'सत्तासी', 'अट्ठासी', 'नवासी',
  'नब्बे', 'इक्यानवे', 'बानवे', 'तिरानवे', 'चौरानवे', 'पंचानवे', 'छियानवे', 'सत्तानवे', 'अट्ठानवे', 'निन्यानवे',
  'सौ', 'हज़ार', 'हजार', 'लाख', 'करोड़',
];
const CURRENCY_WORDS = new Set(['रुपए', 'रुपये', 'रुपया']);
const normScript = (w) => w.normalize('NFC').replace(/\u093C/g, '').replace(/\u0901/g, '\u0902');
const DEV_NUM_WORDS = new Set(RAW_NUM_WORDS.map(normScript));

const args = new Map(
  process.argv.slice(2).map((a) => {
    const [k, v] = a.replace(/^--/, '').split('=');
    return [k, v ?? 'true'];
  }),
);
const LIMIT = args.has('limit') ? Number(args.get('limit')) : null;
const ONLY = args.get('provider') || null;

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const waitUntil = async (t) => {
  const d = t - performance.now();
  if (d > 0) await sleep(d);
};
const round1 = (x) => (x == null || Number.isNaN(x) ? null : Math.round(x * 10) / 10);

const SILENCE_AMP_THRESHOLD = 300;

function trimSilence(pcm) {
  // Trim TTS leading/trailing silence so t0 is speech onset and tSpeechEnd is true speech end.
  const samples = pcm.length / 2;
  let first = -1;
  let last = -1;
  for (let i = 0; i < samples; i++) {
    if (Math.abs(pcm.readInt16LE(i * 2)) > SILENCE_AMP_THRESHOLD) {
      first = i;
      break;
    }
  }
  for (let i = samples - 1; i >= 0; i--) {
    if (Math.abs(pcm.readInt16LE(i * 2)) > SILENCE_AMP_THRESHOLD) {
      last = i;
      break;
    }
  }
  if (first < 0 || last <= first) return { pcm, leadTrimMs: 0, trailTrimMs: 0 };
  const startByte = first * 2;
  const endByte = (last + 1) * 2;
  return {
    pcm: pcm.subarray(startByte, endByte),
    leadTrimMs: round1(startByte / BYTES_PER_MS),
    trailTrimMs: round1((pcm.length - endByte) / BYTES_PER_MS),
  };
}

function normalizeTokens(text) {
  let s = text.normalize('NFC').toLowerCase();
  s = s
    .replace(/[\u200B-\u200D\uFEFF]/g, ' ')
    .replace(/[।॥]/g, ' ')
    .replace(/\u093C/g, '')
    .replace(/\u0901/g, '\u0902');
  const re = /\d+(?:[.,:]\d+)*|[a-z]+|[\u0900-\u0963\u0966-\u097F]+/g;
  const out = [];
  let m;
  let numRun = false;
  while ((m = re.exec(s)) !== null) {
    const tok = m[0];
    const isNum = /^\d/.test(tok) || DEV_NUM_WORDS.has(tok) || CURRENCY_WORDS.has(tok);
    if (isNum) {
      if (!numRun) out.push('<num>');
      numRun = true;
    } else {
      out.push(tok);
      numRun = false;
    }
  }
  return out;
}

function wordErrors(ref, hyp) {
  const n = ref.length;
  const m = hyp.length;
  let prev = Array.from({ length: m + 1 }, (_, j) => j);
  for (let i = 1; i <= n; i++) {
    const cur = Array(m + 1).fill(0);
    cur[0] = i;
    for (let j = 1; j <= m; j++) {
      const cost = ref[i - 1] === hyp[j - 1] ? 0 : 1;
      cur[j] = Math.min(prev[j] + 1, cur[j - 1] + 1, prev[j - 1] + cost);
    }
    prev = cur;
  }
  return prev[m];
}

function runDeepgram(pcm, key, meta) {
  return new Promise((resolve) => {
    const tWsStart = performance.now();
    const ws = new WebSocket(DEEPGRAM_URL, ['token', key]);
    let openMs = null, base = null, t0 = null, tSpeechEnd = null;
    let firstPartialMs = null, partialCount = 0, finals = [], lastFinalAt = null, tFinal = null;
    let finalReceived = false, settled = false, closeCode = null, closeReason = null;
    const timers = [];
    const finish = (extra = {}) => {
      if (settled) return;
      settled = true;
      timers.forEach(clearTimeout);
      try { ws.close(); } catch {}
      resolve({
        ...meta,
        transcript: finals.map((f) => f.text).join(' ').replace(/\s+/g, ' ').trim(),
        firstPartialMs: round1(firstPartialMs),
        finalAfterSpeechMs: round1(tFinal != null && tSpeechEnd != null ? tFinal - tSpeechEnd : null),
        finalAbsMs: round1(tFinal != null && t0 != null ? tFinal - t0 : null),
        wsOpenMs: round1(openMs),
        speechMs: round1(pcm.length / BYTES_PER_MS),
        partialCount,
        finalSegments: finals.length,
        closeCode,
        closeReason,
        ...extra,
      });
    };
    timers.push(setTimeout(() => finish({ timedOut: true }), HARD_TIMEOUT_MS));
    ws.onerror = (e) => finish({ error: e?.message || 'ws error' });
    ws.onclose = (e) => {
      closeCode = e.code;
      closeReason = e.reason;
      if (!settled) finish({ closedEarly: true });
    };
    ws.onmessage = (ev) => {
      const now = performance.now();
      let m;
      try { m = JSON.parse(ev.data); } catch { return; }
      if (m.type !== 'Results') return;
      const alt = m.channel?.alternatives?.[0];
      const text = (alt?.transcript || '').trim();
      if (!text) return;
      if (m.is_final) {
        finals.push({ text, at: now });
        lastFinalAt = now;
        if (tSpeechEnd != null && !finalReceived) {
          tFinal = now;
          finalReceived = true;
        }
      } else {
        partialCount += 1;
        if (firstPartialMs == null && t0 != null) firstPartialMs = now - t0;
      }
    };
    ws.onopen = async () => {
      openMs = performance.now() - tWsStart;
      const nSpeech = Math.ceil(pcm.length / CHUNK_BYTES);
      base = performance.now() + 20;
      for (let i = 0; i < nSpeech; i++) {
        await waitUntil(base + i * CHUNK_MS);
        if (settled) return;
        const c = pcm.subarray(i * CHUNK_BYTES, Math.min(pcm.length, (i + 1) * CHUNK_BYTES));
        const now = performance.now();
        if (t0 == null) t0 = now;
        ws.send(c);
      }
      const zero = Buffer.alloc(CHUNK_BYTES);
      for (let i = 0; i < SILENCE_CHUNKS && !finalReceived && !settled; i++) {
        await waitUntil(base + (nSpeech + i) * CHUNK_MS);
        if (settled) return;
        if (tSpeechEnd == null) tSpeechEnd = performance.now();
        ws.send(zero);
        await sleep(CHUNK_MS);
      }
      if (!finalReceived && !settled) {
        if (finals.length > 0 && lastFinalAt != null) {
          tFinal = lastFinalAt;
          finalReceived = true;
        }
      }
      if (!finalReceived && !settled) {
        try { ws.send(JSON.stringify({ type: 'CloseStream' })); } catch {}
        const deadline = performance.now() + 3000;
        while (!finalReceived && !settled && performance.now() < deadline) await sleep(25);
        if (!finalReceived && finals.length > 0 && lastFinalAt != null) {
          tFinal = lastFinalAt;
          finalReceived = true;
        }
      }
      if (!finalReceived && t0 != null && tSpeechEnd != null) {
        // Keep timings coherent in timeout case.
        firstPartialMs = firstPartialMs;
      }
      if (!settled) finish({ timedOut: !finalReceived });
    };
  });
}

function runSarvam(pcm, key, meta) {
  return new Promise((resolve) => {
    const tWsStart = performance.now();
    const ws = new WebSocket(SARVAM_URL, [`api-subscription-key.${key}`]);
    let openMs = null, base = null, t0 = null, tSpeechEnd = null;
    let firstPartialMs = null, partialCount = 0, finals = [], lastFinalAt = null, tFinal = null;
    let finalReceived = false, settled = false, closeCode = null, closeReason = null;
    let sessionAudioS = null, totalUtterances = null;
    const timers = [];
    const finish = (extra = {}) => {
      if (settled) return;
      settled = true;
      timers.forEach(clearTimeout);
      try { ws.close(); } catch {}
      resolve({
        ...meta,
        transcript: finals.map((f) => f.text).join(' ').replace(/\s+/g, ' ').trim(),
        firstPartialMs: round1(firstPartialMs),
        finalAfterSpeechMs: round1(tFinal != null && tSpeechEnd != null ? tFinal - tSpeechEnd : null),
        finalAbsMs: round1(tFinal != null && t0 != null ? tFinal - t0 : null),
        wsOpenMs: round1(openMs),
        speechMs: round1(pcm.length / BYTES_PER_MS),
        partialCount,
        finalSegments: finals.length,
        sessionAudioS,
        totalUtterances,
        closeCode,
        closeReason,
        ...extra,
      });
    };
    timers.push(setTimeout(() => finish({ timedOut: true }), HARD_TIMEOUT_MS));
    ws.onerror = (e) => finish({ error: e?.message || 'ws error' });
    ws.onclose = (e) => {
      closeCode = e.code;
      closeReason = e.reason;
      if (!settled) {
        if (tFinal == null && finals.length > 0 && lastFinalAt != null) tFinal = lastFinalAt;
        finish({ closedEarly: !finalReceived });
      }
    };
    ws.onmessage = (ev) => {
      const now = performance.now();
      let m;
      try { m = JSON.parse(ev.data); } catch { return; }
      const evType = m.event || m.type;
      if (evType === 'transcript.partial') {
        const text = (m.text || '').trim();
        if (text) {
          partialCount += 1;
          if (firstPartialMs == null && t0 != null) firstPartialMs = now - t0;
        }
      } else if (evType === 'transcript.final') {
        const text = (m.text || '').trim();
        if (text) {
          finals.push({ text, at: now });
          lastFinalAt = now;
          if (tSpeechEnd != null && !finalReceived) {
            tFinal = now;
            finalReceived = true;
          }
        }
      } else if (evType === 'session.end') {
        if (m.audio_duration_s != null) sessionAudioS = m.audio_duration_s;
        if (m.total_utterances != null) totalUtterances = m.total_utterances;
        if (!settled && finalReceived) finish();
      }
    };
    ws.onopen = async () => {
      openMs = performance.now() - tWsStart;
      const nSpeech = Math.ceil(pcm.length / CHUNK_BYTES);
      base = performance.now() + 20;
      const audioMsg = (buf) =>
        JSON.stringify({ event: 'audio_input', audio: buf.toString('base64'), sample_rate: SAMPLE_RATE, encoding: 'linear16' });
      for (let i = 0; i < nSpeech; i++) {
        await waitUntil(base + i * CHUNK_MS);
        if (settled) return;
        const c = pcm.subarray(i * CHUNK_BYTES, Math.min(pcm.length, (i + 1) * CHUNK_BYTES));
        const now = performance.now();
        if (t0 == null) t0 = now;
        ws.send(audioMsg(c));
      }
      const zero = Buffer.alloc(CHUNK_BYTES);
      for (let i = 0; i < SILENCE_CHUNKS && !finalReceived && !settled; i++) {
        await waitUntil(base + (nSpeech + i) * CHUNK_MS);
        if (settled) return;
        if (tSpeechEnd == null) tSpeechEnd = performance.now();
        ws.send(audioMsg(zero));
        await sleep(CHUNK_MS);
      }
      if (!finalReceived && !settled) {
        try { ws.send(JSON.stringify({ event: 'end' })); } catch {}
        const deadline = performance.now() + 3000;
        while (!finalReceived && !settled && performance.now() < deadline) await sleep(25);
        if (!finalReceived && finals.length > 0 && lastFinalAt != null) {
          tFinal = lastFinalAt;
          finalReceived = true;
        }
        if (!settled) {
          try { ws.send(JSON.stringify({ event: 'end' })); } catch {}
          finish({ timedOut: !finalReceived });
          return;
        }
      }
      if (!settled) {
        try { ws.send(JSON.stringify({ event: 'end' })); } catch {}
        await sleep(250);
        if (!settled) finish({ timedOut: !finalReceived });
      }
    };
  });
}

function summarize(results) {
  const out = {};
  for (const r of results) {
    const p = (out[r.provider] ||= {
      runs: 0,
      timedOut: 0,
      errors: 0,
      refTokens: 0,
      editDistance: 0,
      errorsBySentence: [],
      firstPartialMs: [],
      finalAfterSpeechMs: [],
      finalAbsMs: [],
      wsOpenMs: [],
      speechMs: [],
      partialCounts: [],
    });
    p.runs += 1;
    if (r.timedOut) p.timedOut += 1;
    if (r.error) p.errors += 1;
    const okTranscript = !r.error && !r.timedOut && typeof r.transcript === 'string' && r.transcript.trim().length > 0;
    if (okTranscript) {
      const ref = normalizeTokens(r.reference);
      const hyp = normalizeTokens(r.transcript);
      const edits = wordErrors(ref, hyp);
      p.refTokens += ref.length;
      p.editDistance += edits;
      p.errorsBySentence.push({
        id: r.id,
        category: r.category,
        edits,
        refTokens: ref.length,
        wer: ref.length ? edits / ref.length : 0,
      });
    }
    const push = (arr, v) => { if (v != null) arr.push(v); };
    push(p.firstPartialMs, r.firstPartialMs);
    push(p.finalAfterSpeechMs, r.finalAfterSpeechMs);
    push(p.finalAbsMs, r.finalAbsMs);
    push(p.wsOpenMs, r.wsOpenMs);
    push(p.speechMs, r.speechMs);
    push(p.partialCounts, r.partialCount);
  }
  const stats = (arr) => {
    if (arr.length === 0) return null;
    const sorted = [...arr].sort((a, b) => a - b);
    const sum = arr.reduce((a, b) => a + b, 0);
    const pct = (q) => sorted[Math.min(sorted.length - 1, Math.max(0, Math.ceil(q * sorted.length) - 1))];
    return {
      n: arr.length,
      min: round1(sorted[0]),
      p50: round1(pct(0.5)),
      p95: round1(pct(0.95)),
      max: round1(sorted[sorted.length - 1]),
      mean: round1(sum / arr.length),
    };
  };
  for (const [name, p] of Object.entries(out)) {
    const totalSpeechMin = p.speechMs.reduce((a, b) => a + b, 0) / 60000;
    const rate = name === 'sarvam' ? SARVAM_STT_INR_PER_MIN : DEEPGRAM_STT_USD_PER_MIN;
    const currency = name === 'sarvam' ? 'INR' : 'USD';
    const runCost = rate * totalSpeechMin;
    out[name] = {
      ...p,
      aggregateWer: p.refTokens ? p.editDistance / p.refTokens : null,
      aggregateWerPct: p.refTokens ? round1((p.editDistance / p.refTokens) * 100) : null,
      sentenceWerPct: p.errorsBySentence.map((e) => ({ ...e, werPct: round1(e.wer * 100) })),
      errorsBySentence: undefined,
      firstPartialStats: stats(p.firstPartialMs),
      finalAfterSpeechStats: stats(p.finalAfterSpeechMs),
      finalAbsStats: stats(p.finalAbsMs),
      wsOpenStats: stats(p.wsOpenMs),
      speechMsStats: stats(p.speechMs),
      partialCountStats: stats(p.partialCounts),
      firstPartialMs: undefined,
      finalAfterSpeechMs: undefined,
      finalAbsMs: undefined,
      wsOpenMs: undefined,
      speechMs: undefined,
      partialCounts: undefined,
      totalSpeechMin: Math.round(totalSpeechMin * 1000) / 1000,
      ratePerMin: { value: rate, currency },
      ratePerMinUsd: name === 'sarvam' ? Math.round((rate / INR_PER_USD) * 10000) / 10000 : rate,
      estimatedRunCost: { value: Math.round(runCost * 10000) / 10000, currency },
      estimatedRunCostInr: name === 'sarvam' ? Math.round(runCost * 100) / 100 : Math.round(runCost * INR_PER_USD * 100) / 100,
    };
  }
  return out;
}

async function runWithRetry(runFn, pcm, key, meta, provider, tag) {
  let last = null;
  for (let attempt = 1; attempt <= 4; attempt++) {
    const r = await runFn(pcm, key, meta);
    const ok = !r.error && !r.timedOut && typeof r.transcript === 'string' && r.transcript.trim().length > 0;
    last = { ...r, attempts: attempt };
    if (ok) return last;
    console.error(`${provider} ${tag} attempt ${attempt} failed: ${r.error || (r.timedOut ? 'timeout' : 'empty transcript')}`);
    await sleep(1500 * attempt);
  }
  return { ...last, failedAllAttempts: true };
}

async function main() {
  const dgKey = process.env.DEEPGRAM_API_KEY;
  const sarvamKey = process.env.SARVAM_API_KEY;
  if (!dgKey || !sarvamKey) {
    console.error(`missing keys: DEEPGRAM_API_KEY=${dgKey ? 'set' : 'empty'} SARVAM_API_KEY=${sarvamKey ? 'set' : 'empty'}`);
    process.exit(1);
  }
  const fixtures = JSON.parse(fs.readFileSync(FIXTURE_FILE, 'utf8'));
  const selected = LIMIT ? fixtures.slice(0, LIMIT) : fixtures;
  const results = [];
  for (const fx of selected) {
    const clip = path.join(PCM_DIR, `${String(fx.id).padStart(2, '0')}-${fx.category}.pcm`);
    if (!fs.existsSync(clip)) throw new Error(`missing audio clip ${clip}`);
    const rawPcm = fs.readFileSync(clip);
    const { pcm, leadTrimMs, trailTrimMs } = trimSilence(rawPcm);
    const meta = { id: fx.id, category: fx.category, reference: fx.text, leadTrimMs, trailTrimMs };
    const tag = `${String(fx.id).padStart(2, '0')}-${fx.category}`;
    if (!ONLY || ONLY === 'deepgram') {
      const r = await runWithRetry(runDeepgram, pcm, dgKey, { provider: 'deepgram', ...meta }, 'deepgram', tag);
      results.push(r);
      console.log(`deepgram ${tag} attempts=${r.attempts} partial=${r.firstPartialMs}ms final=${r.finalAfterSpeechMs}ms ok=${!r.error && !r.timedOut && !!r.transcript}`);
      await sleep(300);
    }
    if (!ONLY || ONLY === 'sarvam') {
      const r = await runWithRetry(runSarvam, pcm, sarvamKey, { provider: 'sarvam', ...meta }, 'sarvam', tag);
      results.push(r);
      console.log(`sarvam   ${tag} attempts=${r.attempts} partial=${r.firstPartialMs}ms final=${r.finalAfterSpeechMs}ms ok=${!r.error && !r.timedOut && !!r.transcript}`);
      await sleep(300);
    }
  }
  const summary = summarize(results);
  const payload = {
    generatedAt: new Date().toISOString(),
    protocol: {
      sampleRate: SAMPLE_RATE,
      chunkMs: CHUNK_MS,
      trailingSilenceMs: SILENCE_CHUNKS * CHUNK_MS,
      clipTrim: 'leading/trailing samples with |amp| <= 300 trimmed from TTS clips; t0 = first speech chunk sent, tSpeechEnd = first trailing-silence chunk sent',
      deepgramUrl: DEEPGRAM_URL,
      sarvamUrl: SARVAM_URL,
      normalization: 'NFC, lowercase, punctuation stripped, numeric tokens (digits/formats/Devanagari number words) -> <num>, word-level Levenshtein, aggregate = total edits / total ref tokens',
    },
    rates: {
      sarvamSttInrPerMin: SARVAM_STT_INR_PER_MIN,
      deepgramSttUsdPerMin: DEEPGRAM_STT_USD_PER_MIN,
      deepgramListUsdPerMin: 0.0077,
      inrPerUsd: INR_PER_USD,
      asOf: '2026-12-24',
    },
    summary,
    results,
  };
  fs.mkdirSync(path.dirname(OUT_FILE), { recursive: true });
  fs.writeFileSync(OUT_FILE, JSON.stringify(payload, null, 2) + '\n');
  console.log(JSON.stringify(summary, null, 2));
}

main().catch((e) => {
  console.error('fatal', e?.stack || e);
  process.exit(1);
});
