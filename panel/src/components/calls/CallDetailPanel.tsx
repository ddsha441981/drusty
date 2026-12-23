import type { CallDetail } from '../../callsApi';
import { TranscriptList } from './TranscriptList';

interface CallDetailPanelProps {
  detail: CallDetail;
}

export function CallDetailPanel({ detail }: CallDetailPanelProps): React.JSX.Element {
  return (
    <article className="call-detail card" aria-labelledby="call-detail-title">
      <h2 id="call-detail-title">Call detail</h2>
      <dl className="call-meta">
        <dt>Caller</dt>
        <dd>{detail.alias}</dd>
        <dt>Mode</dt>
        <dd>{detail.mode}</dd>
        <dt>Flow</dt>
        <dd>{detail.flow}</dd>
        <dt>Started</dt>
        <dd>{detail.started_at}</dd>
        <dt>Ended</dt>
        <dd>{detail.ended_at ?? '—'}</dd>
        <dt>Urgency</dt>
        <dd>{detail.urgency_max}</dd>
        <dt>Reason</dt>
        <dd>{detail.reason ?? '—'}</dd>
      </dl>
      <section aria-labelledby="call-summary-title">
        <h3 id="call-summary-title">Summary</h3>
        <p>{detail.summary ?? 'No summary yet.'}</p>
      </section>
      <section aria-labelledby="call-actions-title">
        <h3 id="call-actions-title">Action items</h3>
        {detail.action_items.length === 0 ? (
          <p>No action items.</p>
        ) : (
          <ul>
            {detail.action_items.map((item) => (
              <li key={item}>{item}</li>
            ))}
          </ul>
        )}
      </section>
      <section aria-labelledby="call-feedback-title">
        <h3 id="call-feedback-title">Feedback</h3>
        {detail.feedback === null ? (
          <p>No feedback yet.</p>
        ) : (
          <p>
            {detail.feedback.rating === 'up' ? 'Up' : 'Down'} · prompt version{' '}
            <code>{detail.feedback.prompt_version}</code> · {detail.feedback.updated_at}
          </p>
        )}
      </section>
      <section aria-labelledby="call-transcript-title">
        <h3 id="call-transcript-title">Transcript (masked)</h3>
        <TranscriptList transcript={detail.transcript} />
      </section>
    </article>
  );
}
