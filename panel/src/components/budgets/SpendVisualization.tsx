import { useState } from 'react';
import type { BudgetView } from '../../budgetsApi';
import { SpendBars } from './SpendBars';
import { SpendTable } from './SpendTable';
import { buildScopeRows } from './scopeRows';

interface SpendVisualizationProps {
  view: BudgetView;
}

export function SpendVisualization({ view }: SpendVisualizationProps): React.JSX.Element {
  const [mode, setMode] = useState<'bars' | 'table'>('bars');
  const rows = buildScopeRows(view);
  return (
    <section className="card" aria-labelledby="spend-title">
      <div className="spend-header">
        <h2 id="spend-title">Current spend vs caps</h2>
        <div role="group" aria-label="Spend visualization style">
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
      <p className="muted">
        UTC day {view.spend.day} · month {view.spend.month}
      </p>
      {mode === 'bars' ? <SpendBars rows={rows} /> : <SpendTable rows={rows} />}
    </section>
  );
}
