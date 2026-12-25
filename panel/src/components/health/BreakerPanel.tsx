import type { BreakersView } from '../../healthApi';
import { breakerEventLabel, breakerStateLabel, formatAge, formatDurationMs } from './format';

interface BreakerPanelProps {
  breakers: BreakersView;
}

export function BreakerPanel({ breakers }: BreakerPanelProps): React.JSX.Element {
  const empty = breakers.statuses.length === 0 && breakers.events.length === 0;
  return (
    <section className="card" aria-labelledby="breakers-title">
      <h2 id="breakers-title">Circuit breakers</h2>
      {empty ? (
        <p className="empty-state">No circuit breaker activity observed.</p>
      ) : (
        <>
          {breakers.statuses.length > 0 && (
            <div className="table-scroll">
              <table aria-label="Circuit breaker status">
                <thead>
                  <tr>
                    <th scope="col">Provider</th>
                    <th scope="col">State</th>
                    <th scope="col">Failures</th>
                    <th scope="col">Probe</th>
                    <th scope="col">Retry in</th>
                  </tr>
                </thead>
                <tbody>
                  {breakers.statuses.map((status) => (
                    <tr key={status.provider_id}>
                      <td>{status.provider}</td>
                      <td>{breakerStateLabel(status.state)}</td>
                      <td>{status.consecutive_failures}</td>
                      <td>{status.probe_in_flight ? 'In flight' : 'None'}</td>
                      <td>
                        {status.retry_in_ms === null ? '—' : formatDurationMs(status.retry_in_ms)}
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
          <h3>Breaker events</h3>
          {breakers.events.length === 0 ? (
            <p className="empty-state">No breaker events recorded.</p>
          ) : (
            <ol className="event-log" aria-label="Breaker events">
              {breakers.events.map((event, index) => (
                <li key={`${event.provider_id}-${event.kind}-${event.age_ms}-${index}`}>
                  {event.provider} · {breakerEventLabel(event.kind)} · {formatAge(event.age_ms)}
                </li>
              ))}
            </ol>
          )}
        </>
      )}
    </section>
  );
}
