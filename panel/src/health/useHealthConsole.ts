import { useCallback, useEffect, useRef, useState } from 'react';
import { getHealth } from '../healthApi';
import type { HealthView } from '../healthApi';

export const HEALTH_POLL_MS = 5000;

export interface HealthConsole {
  data: HealthView | null;
  error: string | null;
  refreshing: boolean;
  lastUpdated: string | null;
  refresh: () => Promise<void>;
}

export function useHealthConsole(pollMs: number = HEALTH_POLL_MS): HealthConsole {
  const [data, setData] = useState<HealthView | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [refreshing, setRefreshing] = useState(false);
  const [lastUpdated, setLastUpdated] = useState<string | null>(null);
  const activeRef = useRef(true);
  const requestRef = useRef(0);

  useEffect(() => {
    activeRef.current = true;
    return () => {
      activeRef.current = false;
      requestRef.current += 1;
    };
  }, []);

  const refresh = useCallback(async (): Promise<void> => {
    const requestId = requestRef.current + 1;
    requestRef.current = requestId;
    setRefreshing(true);
    const result = await getHealth();
    if (!activeRef.current || requestId !== requestRef.current) return;
    if (result.ok) {
      setData(result.data);
      setError(null);
      setLastUpdated(result.data.generated_at);
    } else {
      setError(result.message);
    }
    setRefreshing(false);
  }, []);

  useEffect(() => {
    let cancelled = false;
    const initial = async (): Promise<void> => {
      const requestId = requestRef.current + 1;
      requestRef.current = requestId;
      const result = await getHealth();
      if (cancelled || !activeRef.current || requestId !== requestRef.current) return;
      if (result.ok) {
        setData(result.data);
        setError(null);
        setLastUpdated(result.data.generated_at);
      } else {
        setError(result.message);
      }
    };
    void initial();
    const timer = window.setInterval(() => {
      void refresh();
    }, pollMs);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  }, [pollMs, refresh]);

  return { data, error, refreshing, lastUpdated, refresh };
}
