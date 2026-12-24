#!/usr/bin/env node
// T-025 TTS shootout harness: Sarvam Bulbul v4 Flash vs ElevenLabs Flash v2.5 on Hinglish fixtures.
// Usage: node --env-file=.env scripts/spikes/t025-tts-shootout.mjs
// Outputs: matched WAV samples under .fixtures/benchmarks/t025/ and timings JSON under references/benchmarks/.
import fs from 'node:fs';
import path from 'node:path';

const ROOT = path.resolve(import.meta.dirname, '..', '..');
const FIXTURES = JSON.parse(fs.readFileSync(path.join(ROOT, 'scripts/spikes/t025-fixtures.json'), 'utf8'));
const SAMPLE_RATE = 22050;
const SARVAM_MODEL = 'bulbul:v4-flash';
const SARVAM_SPEAKER = 'shubh_enhi_ads';
const SARVAM_LANG = 'hi-IN';
const SARVAM_PRICE_INR_PER_1K_CHARS = 2.0;
const ELEVEN_MODEL = 'eleven_flash_v2_5';
const ELEVEN_VOICE = 'pNInz6obpgDQGcFmaJgB'; // Adam (premade voice usable on free plan)
const ELEVEN_LANG = 'hi';
const ELEVEN_PRICE_USD_PER_1K_CHARS = 0.04;

const SARVAM_KEY = process.env.SARVAM_API_KEY;
const ELEVEN_KEY = process.env.ELEVENLABS_API_KEY;
if (!SARVAM_KEY || !ELEVEN_KEY) {
  console.error('missing SARVAM_API_KEY or ELEVENLABS_API_KEY');
  process.exit(1);
}

function pcmToWav(pcm, sampleRate = SAMPLE_RATE) {
  const h = Buffer.alloc(44);
  h.write('RIFF', 0);
  h.writeUInt32LE(36 + pcm.length, 4);
  h.write('WAVE', 8);
  h.write('fmt ', 12);
  h.writeUInt32LE(16, 16);
  h.writeUInt16LE(1, 20);
  h.writeUInt16LE(1, 22);
  h.writeUInt32LE(sampleRate, 24);
  h.writeUInt32LE(sampleRate * 2, 28);
  h.writeUInt16LE(2, 32);
  h.writeUInt16LE(16, 34);
  h.write('data', 36);
  h.writeUInt32LE(pcm.length, 40);
  return Buffer.concat([h, pcm]);
}

function codePoints(s) { return [...s].length; }

function stats(xs) {
  const a = [...xs].sort((x, y) => x - y);
  if (!a.length) return null;
  const q = (p) => {
    const idx = Math.min(a.length - 1, Math.max(0, Math.ceil((p / 100) * a.length) - 1));
    return a[idx];
  };
  const mean = a.reduce((s, v) => s + v, 0) / a.length;
  return { n: a.length, min: +a[0].toFixed(1), p50: +q(50).toFixed(1), p95: +q(95).toFixed(1), max: +a[a.length - 1].toFixed(1), mean: +mean.toFixed(1) };
}

async function sarvamConnection() {
  const url = `wss://api.sarvam.ai/text-to-speech/ws?model=${encodeURIComponent(SARVAM_MODEL)}&send_completion_event=true`;
  const ws = new WebSocket(url, [`api-subscription-key.${SARVAM_KEY}`]);
  let pending = null;
  let opened = false;
  await new Promise((resolve, reject) => {
    const t = setTimeout(() => reject(new Error('sarvam ws open timeout')), 15000);
    ws.onopen = () => {
      clearTimeout(t);
      opened = true;
      ws.send(JSON.stringify({
        type: 'config',
        data: {
          language_code: SARVAM_LANG,
          speaker: SARVAM_SPEAKER,
          output_audio_codec: 'linear16',
          speech_sample_rate: SAMPLE_RATE,
          pace: 1.0,
          temperature: 0.6,
        },
      }));
      resolve();
    };
    ws.onerror = (e) => { clearTimeout(t); reject(new Error('sarvam ws error: ' + (e.message || 'unknown'))); };
    ws.onclose = (e) => { clearTimeout(t); if (!opened) reject(new Error(`sarvam ws closed ${e.code}: ${e.reason || ''}`)); else if (pending) { pending.reject(new Error(`sarvam ws closed ${e.code}`)); pending = null; } };
  });

  ws.onmessage = async (ev) => {
    const raw = typeof ev.data === 'string' ? ev.data : Buffer.from(await ev.data.arrayBuffer()).toString('utf8');
    let msg;
    try { msg = JSON.parse(raw); } catch { return; }
    if (!pending) return;
    if (msg.type === 'audio') {
      const now = performance.now();
      if (pending.firstByteMs === null) pending.firstByteMs = now - pending.t0;
      pending.chunks.push(Buffer.from(msg.data.audio, 'base64'));
    } else if (msg.type === 'event' && msg.data?.event_type === 'final') {
      pending.resolve({ firstByteMs: pending.firstByteMs, totalMs: performance.now() - pending.t0, pcm: Buffer.concat(pending.chunks) });
      pending = null;
    } else if (msg.type === 'error') {
      pending.reject(new Error('sarvam error: ' + raw.slice(0, 300)));
      pending = null;
    }
  };

  return {
    async synth(text) {
      if (pending) throw new Error('sarvam synth already in flight');
      return new Promise((resolve, reject) => {
        const timer = setTimeout(() => { pending = null; reject(new Error('sarvam synth timeout')); }, 20000);
        pending = {
          t0: 0, firstByteMs: null, chunks: [],
          resolve: (v) => { clearTimeout(timer); resolve(v); },
          reject: (e) => { clearTimeout(timer); reject(e); },
        };
        pending.t0 = performance.now();
        ws.send(JSON.stringify({ type: 'text', data: { text } }));
        ws.send(JSON.stringify({ type: 'flush' }));
      });
    },
    async close() {
      try { ws.send(JSON.stringify({ type: 'ping' })); } catch { /* ignore */ }
      ws.close(1000, 'done');
    },
  };
}

async function elevenSynth(text) {
  const url = `https://api.elevenlabs.io/v1/text-to-speech/${ELEVEN_VOICE}/stream?output_format=pcm_22050`;
  const t0 = performance.now();
  const res = await fetch(url, {
    method: 'POST',
    headers: { 'xi-api-key': ELEVEN_KEY, 'Content-Type': 'application/json' },
    body: JSON.stringify({ text, model_id: ELEVEN_MODEL, language_code: ELEVEN_LANG }),
  });
  if (!res.ok) {
    const body = await res.text().catch(() => '');
    throw new Error(`elevenlabs HTTP ${res.status}: ${body.slice(0, 300)}`);
  }
  const reader = res.body.getReader();
  let firstByteMs = null;
  const chunks = [];
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    if (!value || !value.length) continue;
    const now = performance.now();
    if (firstByteMs === null) firstByteMs = now - t0;
    chunks.push(Buffer.from(value));
  }
  return { firstByteMs, totalMs: performance.now() - t0, pcm: Buffer.concat(chunks) };
}

function summarize(provider, rows, pricePer1k, currency) {
  const totalChars = rows.reduce((s, r) => s + codePoints(r.text), 0);
  const totalAudioSec = rows.reduce((s, r) => s + r.audioMs / 1000, 0);
  const totalSynthMs = rows.reduce((s, r) => s + r.totalMs, 0);
  const charsPerMin = totalChars / (totalAudioSec / 60);
  const runCost = (totalChars / 1000) * pricePer1k;
  const costPerMin = (charsPerMin / 1000) * pricePer1k;
  return {
    provider,
    sentences: rows.length,
    totalChars,
    totalAudioSec: +totalAudioSec.toFixed(2),
    charsPerMin: +charsPerMin.toFixed(1),
    firstByteMs: stats(rows.map((r) => r.firstByteMs)),
    totalMs: stats(rows.map((r) => r.totalMs)),
    runCost: +runCost.toFixed(4),
    costPerMin: +costPerMin.toFixed(4),
    currency,
  };
}

const outRoot = path.join(ROOT, '.fixtures/benchmarks/t025');
fs.mkdirSync(path.join(outRoot, 'sarvam'), { recursive: true });
fs.mkdirSync(path.join(outRoot, 'elevenlabs'), { recursive: true });
fs.mkdirSync(path.join(ROOT, 'references/benchmarks'), { recursive: true });

const sarvam = await sarvamConnection();
// Warm-up (not measured): discard audio so both providers have a warm connection.
await sarvam.synth('नमस्ते।');
const sarRows = [];
for (const f of FIXTURES) {
  const r = await sarvam.synth(f.text);
  const audioMs = (r.pcm.length / (SAMPLE_RATE * 2)) * 1000;
  sarRows.push({ id: f.id, category: f.category, text: f.text, firstByteMs: +r.firstByteMs.toFixed(1), totalMs: +r.totalMs.toFixed(1), audioMs: +audioMs.toFixed(1), bytes: r.pcm.length });
  fs.writeFileSync(path.join(outRoot, 'sarvam', `${String(f.id).padStart(2, '0')}-${f.category}.wav`), pcmToWav(r.pcm));
  await new Promise((res) => setTimeout(res, 250));
}
await sarvam.close();

// ElevenLabs warm-up (not measured).
await elevenSynth('नमस्ते।');
const elRows = [];
for (const f of FIXTURES) {
  const r = await elevenSynth(f.text);
  const audioMs = (r.pcm.length / (SAMPLE_RATE * 2)) * 1000;
  elRows.push({ id: f.id, category: f.category, text: f.text, firstByteMs: +r.firstByteMs.toFixed(1), totalMs: +r.totalMs.toFixed(1), audioMs: +audioMs.toFixed(1), bytes: r.pcm.length });
  fs.writeFileSync(path.join(outRoot, 'elevenlabs', `${String(f.id).padStart(2, '0')}-${f.category}.wav`), pcmToWav(r.pcm));
  await new Promise((res) => setTimeout(res, 250));
}

const report = {
  date: '2026-12-24',
  ticket: 'T-025',
  fixtures: FIXTURES.length,
  sarvam: { model: SARVAM_MODEL, speaker: SARVAM_SPEAKER, language: SARVAM_LANG, output: 'linear16 22050 Hz mono', summary: summarize('sarvam', sarRows, SARVAM_PRICE_INR_PER_1K_CHARS, 'INR'), rows: sarRows },
  elevenlabs: { model: ELEVEN_MODEL, voice: ELEVEN_VOICE, language: ELEVEN_LANG, output: 'pcm_22050 mono', summary: summarize('elevenlabs', elRows, ELEVEN_PRICE_USD_PER_1K_CHARS, 'USD'), rows: elRows },
};
const outJson = path.join(ROOT, 'references/benchmarks/2026-12-24-t025-data.json');
fs.writeFileSync(outJson, JSON.stringify(report, null, 2) + '\n');
console.log(JSON.stringify({ sarvam: report.sarvam.summary, elevenlabs: report.elevenlabs.summary }, null, 2));
console.log('wrote', outJson);
