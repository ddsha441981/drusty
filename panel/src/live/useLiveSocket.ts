import { useEffect, useState } from 'react';
import { applyLiveMessage, parseLiveMessage } from './protocol';
import type { LiveCall } from './protocol';

export type LiveStatus = 'connecting' | 'live' | 'reconnecting';

const RETRY_BASE_MS = 1000;
const RETRY_MAX_MS = 5000;

function socketUrl(): string {
  const protocol = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
  return `${protocol}//${window.location.host}/live/ws`;
}

/** Connects to `/live/ws`, applies frames, and reconnects with backoff. */
export function useLiveSocket(): { status: LiveStatus; calls: LiveCall[] } {
  const [status, setStatus] = useState<LiveStatus>('connecting');
  const [calls, setCalls] = useState<LiveCall[]>([]);

  useEffect(() => {
    let disposed = false;
    let socket: WebSocket | null = null;
    let retryTimer: number | undefined;
    let attempt = 0;

    const connect = (): void => {
      const next = new WebSocket(socketUrl());
      socket = next;
      next.onopen = () => {
        if (disposed) {
          return;
        }
        attempt = 0;
        setStatus('live');
      };
      next.onmessage = (event) => {
        if (disposed || typeof event.data !== 'string') {
          return;
        }
        const message = parseLiveMessage(event.data);
        if (message !== null) {
          setCalls((previous) => applyLiveMessage(previous, message));
        }
      };
      next.onclose = () => {
        if (disposed) {
          return;
        }
        setStatus('reconnecting');
        const delay = Math.min(RETRY_BASE_MS * 2 ** attempt, RETRY_MAX_MS);
        attempt += 1;
        retryTimer = window.setTimeout(connect, delay);
      };
      next.onerror = () => {
        next.close();
      };
    };

    connect();
    return () => {
      disposed = true;
      if (retryTimer !== undefined) {
        window.clearTimeout(retryTimer);
      }
      if (socket !== null) {
        socket.onclose = null;
        socket.close();
      }
    };
  }, []);

  return { status, calls };
}
