import { useState } from 'react';
import type { LatencyView } from '../../healthApi';
import { formatMs } from './format';

interface LatencyVisualizationProps {
  latency: LatencyView;
}

function LatencyBars({ latency }: LatencyVisualizationProps): React.JSX.Element {
  const max = Math.max(...latency.stages.map((stage) => stage.p95_ms), 1);
  return (
    <ul className="metric-bars">
      {latency.stages.map((stage) => (
        <li key={stage.stage} className="metric-row">
          <p className="metric-row-name">{stage.stage}</p>
          <div className="metric-meter">
            <p className="metric-label">p50 {formatMs(stage.p50_ms)}</p>
            <progress max={max} value={stage.p50_ms} aria-label={`${stage.stage} p50 latency`} />
          </div>
          <div className="metric-meter">
            <p className="metric-label">p95 {formatMs(stage.p95_ms)}</p>
            <progress max={max} value={stage.p95_ms} aria-label={`${stage.stage} p95 latency`} />
          </div>
          <p className="metric-samples">{stage.samples} samples</p>
        </li>
      ))}
    </ul>
  );
}

function LatencyTable({ latency }: LatencyVisualizationProps): React.JSX.Element {
  return (
    <div className="table-scroll">
      <table aria-label="Latency percentiles">
        <thead>
          <tr>
            <th scope="col">Stage</th>
            <th scope="col">p50</th>
            <th scope="col">p95</th>
            <th scope="col">Samples</th>
          </tr>
        </thead>
        <tbody>
          {latency.stages.map((stage) => (
            <tr key={stage.stage}>
              <td>{stage.stage}</td>
              <td>{formatMs(stage.p50_ms)}</td>
              <td>{formatMs(stage.p95_ms)}</td>
              <td>{stage.samples}</td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

export function LatencyVisualization({ latency }: LatencyVisualizationProps): React.JSX.Element {
  const [mode, setMode] = useState<'bars' | 'table'>('bars');
  return (
    <section className="card" aria-labelledby="latency-title">
      <div className="spend-header">
        <h2 id="latency-title">Latency p50/p95</h2>
        <div role="group" aria-label="Latency visualization style">
          <button
            type="button"
            className={mode === 'bars' ? undefined : 'secondary'}
            aria-pressed={mode === 'bars'}
            onClick={() => setMode('bars')}
          >
            Bars
          </button>
          <button
            type="button"
            className={mode === 'table' ? undefined : 'secondary'}
            aria-pressed={mode === 'table'}
            onClick={() => setMode('table')}
          >
            Table
          </button>
        </div>
      </div>
      <p className="muted">Rolling {latency.window_hours} h · metered completion latency</p>
      {latency.stages.length === 0 ? (
        <p className="empty-state">No latency samples yet.</p>
      ) : mode === 'bars' ? (
        <LatencyBars latency={latency} />
      ) : (
        <LatencyTable latency={latency} />
      )}
    </section>
  );
}
