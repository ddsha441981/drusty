import { act, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { LivePage } from '../pages/LivePage';
import {
  LIVE_CALL_ID,
  installWebSocket,
  latestSocket,
  sampleLiveCall,
  FakeSocket,
} from './helpers';

beforeEach(() => {
  window.history.replaceState({}, '', '/live');
});

afterEach(() => {
  vi.unstubAllGlobals();
  vi.useRealTimers();
  FakeSocket.instances = [];
});

describe('Live page', () => {
  it('streams a mock call transcript and cost meter over the live WS', async () => {
    installWebSocket();
    render(<LivePage />);
    const socket = latestSocket();
    expect(socket.url).toMatch(/\/live\/ws$/);
    act(() => socket.open());
    expect(screen.getByRole('status')).toHaveTextContent('Live');
    expect(screen.getByText('No active calls.')).toBeInTheDocument();

    act(() => socket.emit({ type: 'snapshot', calls: [sampleLiveCall()] }));
    expect(await screen.findByRole('heading', { name: 'Family · CALLER-4' })).toBeInTheDocument();
    expect(screen.getByLabelText('Live transcript')).toHaveAttribute('aria-live', 'polite');
    expect(screen.getByText('$0.000000')).toBeInTheDocument();

    act(() =>
      socket.emit({
        type: 'transcript',
        call_id: LIVE_CALL_ID,
        role: 'caller',
        text: 'Hello there',
        ts: '2026-12-23T10:00:01Z',
      }),
    );
    expect(screen.getByText('Hello there')).toBeInTheDocument();

    act(() =>
      socket.emit({
        type: 'usage',
        call_id: LIVE_CALL_ID,
        task: 'brain',
        model: 'qwen/qwen3.7-flash',
        input_tokens: 120,
        output_tokens: 40,
        cost_usd: 0.0012,
        total_cost_usd: 0.0012,
        ts: '2026-12-23T10:00:02Z',
      }),
    );
    expect(screen.getByText('$0.001200')).toBeInTheDocument();

    act(() =>
      socket.emit({
        type: 'state_changed',
        call_id: LIVE_CALL_ID,
        state: 'conversing',
        ts: '2026-12-23T10:00:03Z',
      }),
    );
    expect(screen.getByText('conversing')).toBeInTheDocument();

    act(() =>
      socket.emit({ type: 'call_ended', call_id: LIVE_CALL_ID, ts: '2026-12-23T10:01:00Z' }),
    );
    expect(screen.getByText('No active calls.')).toBeInTheDocument();
  });

  it('action buttons hit the T-048 endpoints and surface success/conflict', async () => {
    const user = userEvent.setup();
    installWebSocket();
    const responses = [
      new Response(JSON.stringify({ action: 'accept', status: 'applied', state: 'transferring' }), {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
      }),
      new Response(JSON.stringify({ error: 'invalid state', state: 'transferring' }), {
        status: 409,
        headers: { 'Content-Type': 'application/json' },
      }),
    ];
    const fetchMock = vi.fn(async () => responses.shift() ?? new Response(null, { status: 500 }));
    vi.stubGlobal('fetch', fetchMock);

    render(<LivePage />);
    const socket = latestSocket();
    act(() => socket.open());
    act(() => socket.emit({ type: 'snapshot', calls: [sampleLiveCall()] }));
    await screen.findByRole('heading', { name: 'Family · CALLER-4' });

    await user.click(screen.getByRole('button', { name: 'Accept' }));
    expect(await screen.findByText(/accept applied/)).toBeInTheDocument();
    expect(fetchMock).toHaveBeenCalledWith(`/calls/${LIVE_CALL_ID}/accept`, {
      method: 'POST',
      credentials: 'same-origin',
    });

    await user.click(screen.getByRole('button', { name: 'Decline' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Action not allowed for the current call state.',
    );
    expect(fetchMock).toHaveBeenLastCalledWith(`/calls/${LIVE_CALL_ID}/decline`, {
      method: 'POST',
      credentials: 'same-origin',
    });
  });

  it('ignores malformed frames', () => {
    installWebSocket();
    render(<LivePage />);
    const socket = latestSocket();
    act(() => socket.open());
    act(() => {
      socket.emit('not json');
      socket.emit({ type: 'snapshot', calls: [{ broken: true }] });
      socket.emit({ type: 'unknown' });
    });
    expect(screen.getByText('No active calls.')).toBeInTheDocument();
  });

  it('reconnects with backoff after the socket closes', () => {
    vi.useFakeTimers();
    installWebSocket();
    render(<LivePage />);
    expect(FakeSocket.instances).toHaveLength(1);
    const first = latestSocket();
    act(() => first.open());
    expect(screen.getByRole('status')).toHaveTextContent('Live');

    act(() => first.serverClose());
    expect(screen.getByRole('status')).toHaveTextContent('Reconnecting…');
    expect(FakeSocket.instances).toHaveLength(1);

    act(() => {
      vi.advanceTimersByTime(1000);
    });
    expect(FakeSocket.instances).toHaveLength(2);
    const second = latestSocket();
    act(() => second.open());
    expect(screen.getByRole('status')).toHaveTextContent('Live');
  });

  it('lets the owner pick among multiple active calls', async () => {
    const user = userEvent.setup();
    installWebSocket();
    render(<LivePage />);
    const socket = latestSocket();
    act(() => socket.open());
    act(() =>
      socket.emit({
        type: 'snapshot',
        calls: [
          sampleLiveCall(),
          sampleLiveCall({ call_id: '22222222-2222-4222-8222-222222222222', alias: 'CALLER-9' }),
        ],
      }),
    );
    expect(await screen.findByRole('heading', { name: 'Family · CALLER-4' })).toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'Family · CALLER-9' }));
    expect(screen.getByRole('heading', { name: 'Family · CALLER-9' })).toBeInTheDocument();
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Family · CALLER-9' })).toHaveAttribute(
        'aria-pressed',
        'true',
      ),
    );
  });
});
