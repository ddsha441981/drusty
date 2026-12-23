import { useState } from 'react';
import { sendCallAction } from '../api';
import type { CallAction } from '../api';
import type { LiveCall, TranscriptRole } from '../live/protocol';
import { CostMeter } from './CostMeter';

const ROLE_LABEL: Record<TranscriptRole, string> = {
  caller: 'Caller',
  assistant: 'Assistant',
  agent: 'Owner',
};

const ACTIONS: { action: CallAction; label: string }[] = [
  { action: 'accept', label: 'Accept' },
  { action: 'take-message', label: 'Take message' },
  { action: 'decline', label: 'Decline' },
];

interface Feedback {
  kind: 'ok' | 'error';
  text: string;
}

export function LiveCallPanel({ call }: { call: LiveCall }): React.JSX.Element {
  const [pending, setPending] = useState<CallAction | null>(null);
  const [feedback, setFeedback] = useState<Feedback | null>(null);

  const runAction = async (action: CallAction): Promise<void> => {
    if (pending !== null) {
      return;
    }
    setPending(action);
    setFeedback(null);
    const result = await sendCallAction(call.call_id, action);
    setPending(null);
    if (result.ok) {
      const suffix = result.state === '' ? '' : ` — state: ${result.state}`;
      setFeedback({ kind: 'ok', text: `${action} ${result.status}${suffix}` });
    } else {
      setFeedback({ kind: 'error', text: result.message });
    }
  };

  const heading = call.label === null ? call.alias : `${call.label} · ${call.alias}`;

  return (
    <article className="live-call" aria-labelledby="live-call-title">
      <header className="live-call-header">
        <div>
          <h2 id="live-call-title">{heading}</h2>
          <p className="muted live-meta">
            {call.masked} · {call.mode ?? 'mode pending'} ·{' '}
            <span className="state-chip">{call.state}</span>
          </p>
        </div>
        <CostMeter totalUsd={call.total_cost_usd} />
      </header>

      <section aria-labelledby="transcript-title">
        <h2 id="transcript-title">Transcript</h2>
        <ul className="transcript" aria-live="polite" aria-label="Live transcript">
          {call.transcript.length === 0 ? (
            <li className="muted">Waiting for speech…</li>
          ) : (
            call.transcript.map((line, index) => (
              <li key={`${line.ts}-${index}`}>
                <span className="speaker">{ROLE_LABEL[line.role]}</span> {line.text}
              </li>
            ))
          )}
        </ul>
      </section>

      <div className="actions" role="group" aria-label="Call actions">
        {ACTIONS.map(({ action, label }) => (
          <button
            key={action}
            type="button"
            disabled={pending !== null}
            aria-busy={pending === action}
            onClick={() => void runAction(action)}
          >
            {label}
          </button>
        ))}
      </div>

      {feedback !== null && (
        <p role={feedback.kind === 'ok' ? 'status' : 'alert'} className="action-feedback">
          {feedback.text}
        </p>
      )}
    </article>
  );
}
