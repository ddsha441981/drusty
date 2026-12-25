import { useState } from 'react';
import type { UsageView } from '../../healthApi';
import { formatUsd } from './format';

interface UsageVisualizationProps {
  usage: UsageView;
}

function UsageBars({ usage }: UsageVisualizationProps): React.JSX.Element {
  const max = Math.max(...usage.days.map((day) => day.cost_usd), 0.01);
  return (
    <ul className="metric-bars">
      {usage.days.map((day) => (
        <li key={day.day} className="metric-row">
          <p className="metric-row-name">{day.day}</p>
          <div className="metric-meter">
            <p className="metric-label">
              {formatUsd(day.cost_usd)} · {day.events} metered events
            </p>
            <progress max={max} value={day.cost_usd} aria-label={`${day.day} cost in USD`} />
          </div>
        </li>
      ))}
    </ul>
  );
}

function UsageTable({ usage }: UsageVisualizationProps): React.JSX.Element {
  return (
    <div className="table-scroll">
      <table aria-label="Daily usage cost">
        <thead>
          <tr>
            <th scope="col">Day</th>
            <th scope="col">Cost</th>
            <th scope="col">Metered events</th>
          </tr>
        </thead>
        <tbody>
          {usage.days.map((day) => (
            <tr key={day.day}>
              <td>{day.day}</td>
              <td>{formatUsd(day.cost_usd)}</td>
              <td>{day.events}</td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

export function UsageVisualization({ usage }: UsageVisualizationProps): React.JSX.Element {
  const [mode, setMode] = useState<'bars' | 'table'>('bars');
  return (
    <section className="card" aria-labelledby="usage-title">
      <div className="spend-header">
        <h2 id="usage-title">Cost per day</h2>
        <div role="group" aria-label="Usage visualization style">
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
      <p className="muted">Last {usage.window_days} UTC days · estimated USD spend</p>
      {usage.days.length === 0 ? (
        <p className="empty-state">No usage recorded yet.</p>
      ) : mode === 'bars' ? (
        <UsageBars usage={usage} />
      ) : (
        <UsageTable usage={usage} />
      )}
    </section>
  );
}
