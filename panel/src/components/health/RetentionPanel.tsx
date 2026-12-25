import type { RetentionView } from '../../healthApi';

interface RetentionPanelProps {
  retention: RetentionView | null;
}

export function RetentionPanel({ retention }: RetentionPanelProps): React.JSX.Element {
  return (
    <section className="card" aria-labelledby="retention-title">
      <h2 id="retention-title">Retention last run</h2>
      {retention === null ? (
        <p className="empty-state">No retention run recorded yet.</p>
      ) : (
        <>
          <p className="muted">Last run {retention.last_run_at}</p>
          <dl className="health-stats">
            <dt>Calls deleted</dt>
            <dd>{retention.calls_deleted}</dd>
            <dt>Transcripts deleted</dt>
            <dd>{retention.transcripts_deleted}</dd>
            <dt>History deleted</dt>
            <dd>{retention.history_deleted}</dd>
            <dt>Outbox deleted</dt>
            <dd>{retention.outbox_deleted}</dd>
          </dl>
        </>
      )}
    </section>
  );
}
