import { useState } from 'react';
import { LiveCallPanel } from '../components/LiveCallPanel';
import { useLiveSocket } from '../live/useLiveSocket';
import type { LiveStatus } from '../live/useLiveSocket';

const STATUS_LABEL: Record<LiveStatus, string> = {
  connecting: 'Connecting…',
  live: 'Live',
  reconnecting: 'Reconnecting…',
};

export function LivePage(): React.JSX.Element {
  const { status, calls } = useLiveSocket();
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const selected = calls.find((call) => call.call_id === selectedId) ?? calls[0] ?? null;

  return (
    <section aria-labelledby="live-title">
      <div className="live-header">
        <h1 id="live-title">Live calls</h1>
        <p className={`live-status live-status-${status}`} role="status" aria-live="polite">
          {STATUS_LABEL[status]}
        </p>
      </div>

      {calls.length > 1 && (
        <div className="call-picker" role="group" aria-label="Active calls">
          {calls.map((call) => (
            <button
              key={call.call_id}
              type="button"
              className="secondary"
              aria-pressed={selected?.call_id === call.call_id}
              onClick={() => setSelectedId(call.call_id)}
            >
              {call.label === null ? call.alias : `${call.label} · ${call.alias}`}
            </button>
          ))}
        </div>
      )}

      {selected === null ? (
        <p className="muted">
          {status === 'live' ? 'No active calls.' : 'Waiting for the live event stream…'}
        </p>
      ) : (
        <LiveCallPanel key={selected.call_id} call={selected} />
      )}
    </section>
  );
}
