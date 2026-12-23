import { describe, expect, it } from 'vitest';
import { applyLiveMessage, parseLiveMessage } from '../live/protocol';
import { LIVE_CALL_ID, sampleLiveCall } from './helpers';

describe('live protocol', () => {
  it('parses every frozen v1 frame type', () => {
    const call = sampleLiveCall();
    expect(parseLiveMessage(JSON.stringify({ type: 'snapshot', calls: [call] }))).toEqual({
      type: 'snapshot',
      calls: [call],
    });
    expect(parseLiveMessage(JSON.stringify({ type: 'call_started', call }))).toEqual({
      type: 'call_started',
      call,
    });
    expect(
      parseLiveMessage(
        JSON.stringify({
          type: 'state_changed',
          call_id: LIVE_CALL_ID,
          state: 'conversing',
          ts: 't',
        }),
      ),
    ).toEqual({ type: 'state_changed', call_id: LIVE_CALL_ID, state: 'conversing', ts: 't' });
    expect(
      parseLiveMessage(
        JSON.stringify({
          type: 'transcript',
          call_id: LIVE_CALL_ID,
          role: 'caller',
          text: 'Hello',
          ts: 't',
        }),
      ),
    ).toEqual({
      type: 'transcript',
      call_id: LIVE_CALL_ID,
      role: 'caller',
      text: 'Hello',
      ts: 't',
    });
    expect(
      parseLiveMessage(
        JSON.stringify({
          type: 'usage',
          call_id: LIVE_CALL_ID,
          task: 'brain',
          model: 'm',
          input_tokens: 1,
          output_tokens: 2,
          cost_usd: 0.001,
          total_cost_usd: 0.001,
          ts: 't',
        }),
      ),
    ).toEqual({
      type: 'usage',
      call_id: LIVE_CALL_ID,
      task: 'brain',
      model: 'm',
      input_tokens: 1,
      output_tokens: 2,
      cost_usd: 0.001,
      total_cost_usd: 0.001,
      ts: 't',
    });
    expect(
      parseLiveMessage(JSON.stringify({ type: 'call_ended', call_id: LIVE_CALL_ID, ts: 't' })),
    ).toEqual({ type: 'call_ended', call_id: LIVE_CALL_ID, ts: 't' });
  });

  it('rejects malformed and unknown frames', () => {
    expect(parseLiveMessage('not json')).toBeNull();
    expect(parseLiveMessage(JSON.stringify({ type: 'mystery' }))).toBeNull();
    expect(
      parseLiveMessage(JSON.stringify({ type: 'snapshot', calls: [{ bad: true }] })),
    ).toBeNull();
    expect(
      parseLiveMessage(JSON.stringify({ type: 'transcript', call_id: LIVE_CALL_ID })),
    ).toBeNull();
  });

  it('reduces frames into active call state', () => {
    const call = sampleLiveCall();
    expect(applyLiveMessage([], { type: 'snapshot', calls: [call] })).toEqual([call]);
    const withLine = applyLiveMessage([call], {
      type: 'transcript',
      call_id: LIVE_CALL_ID,
      role: 'caller',
      text: 'Hello',
      ts: 't1',
    });
    expect(withLine[0]?.transcript).toEqual([{ role: 'caller', text: 'Hello', ts: 't1' }]);
    const withCost = applyLiveMessage(withLine, {
      type: 'usage',
      call_id: LIVE_CALL_ID,
      task: 'brain',
      model: 'm',
      input_tokens: 1,
      output_tokens: 2,
      cost_usd: 0.001,
      total_cost_usd: 0.001,
      ts: 't2',
    });
    expect(withCost[0]?.total_cost_usd).toBe(0.001);
    const moved = applyLiveMessage(withCost, {
      type: 'state_changed',
      call_id: LIVE_CALL_ID,
      state: 'conversing',
      ts: 't3',
    });
    expect(moved[0]?.state).toBe('conversing');
    expect(
      applyLiveMessage(moved, { type: 'call_ended', call_id: LIVE_CALL_ID, ts: 't4' }),
    ).toEqual([]);
  });
});
