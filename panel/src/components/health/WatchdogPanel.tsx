import type { WatchdogView } from '../../healthApi';
import { formatDurationMs, formatMs, watchdogEventLabel } from './format';

interface WatchdogPanelProps {
  watchdog: WatchdogView | null;
}

function watchdogLabel(state: string): string {
  switch (state) {
    case 'normal':
      return 'Normal';
    case 'pass_through':
      return 'Pass-through';
    default:
      return state;
  }
}

export function WatchdogPanel({ watchdog }: WatchdogPanelProps): React.JSX.Element {
  return (
    <section className="card" aria-labelledby="watchdog-title">
      <h2 id="watchdog-title">Watchdog</h2>
      {watchdog === null ? (
        <p className="empty-state">Gateway watchdog status is unavailable.</p>
      ) : (
        <>
          <p>
            <span
              className={watchdog.state === 'normal' ? 'chip chip-healthy' : 'chip chip-unhealthy'}
            >
              {watchdogLabel(watchdog.state)}
            </span>
          </p>
          <dl className="health-stats">
            <dt>Rolling p95</dt>
            <dd>{watchdog.p95_ms === null ? 'No samples yet' : formatMs(watchdog.p95_ms)}</dd>
            <dt>Budget</dt>
            <dd>{formatMs(watchdog.budget_ms)}</dd>
            <dt>Samples</dt>
            <dd>
              {watchdog.samples} / {watchdog.window}
            </dd>
            <dt>Sustain</dt>
            <dd>{formatDurationMs(watchdog.sustain_ms)}</dd>
          </dl>
          <h3>Watchdog events</h3>
          {watchdog.events.length === 0 ? (
            <p className="empty-state">No watchdog transitions recorded.</p>
          ) : (
            <ol className="event-log" aria-label="Watchdog events">
              {watchdog.events.map((event, index) => (
                <li key={`${event.kind}-${event.at_ms}-${index}`}>
                  {watchdogEventLabel(event.kind)} · p95 {formatMs(event.p95_ms)} (budget{' '}
                  {formatMs(event.budget_ms)}) · {formatDurationMs(event.at_ms)} after start
                </li>
              ))}
            </ol>
          )}
        </>
      )}
    </section>
  );
}
