import { BreakerPanel } from '../components/health/BreakerPanel';
import { LatencyVisualization } from '../components/health/LatencyVisualization';
import { RetentionPanel } from '../components/health/RetentionPanel';
import { UsageVisualization } from '../components/health/UsageVisualization';
import { WatchdogPanel } from '../components/health/WatchdogPanel';
import { HEALTH_POLL_MS, useHealthConsole } from '../health/useHealthConsole';

export function HealthPage(): React.JSX.Element {
  const health = useHealthConsole();
  const pollSeconds = Math.round(HEALTH_POLL_MS / 1000);
  return (
    <section aria-labelledby="health-title">
      <div className="spend-header">
        <h1 id="health-title">System health</h1>
        <button
          type="button"
          className="secondary"
          disabled={health.refreshing}
          onClick={() => void health.refresh()}
        >
          Refresh
        </button>
      </div>
      <p className="muted" role="status" aria-live="polite">
        {health.data === null
          ? 'Loading health snapshot…'
          : `Auto-refresh every ${pollSeconds} s · last updated ${health.lastUpdated ?? health.data.generated_at}`}
      </p>
      {health.error !== null && (
        <p role="alert" className="error">
          {health.error}
        </p>
      )}
      {health.data === null ? (
        health.error === null ? (
          <p>Loading…</p>
        ) : null
      ) : (
        <div className="health-grid">
          <WatchdogPanel watchdog={health.data.watchdog} />
          <RetentionPanel retention={health.data.retention} />
          <LatencyVisualization latency={health.data.latency} />
          <UsageVisualization usage={health.data.usage} />
          <BreakerPanel breakers={health.data.breakers} />
        </div>
      )}
    </section>
  );
}
