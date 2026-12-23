import { formatUsd, scopeLabel } from './scopeRows';
import type { ScopeRow } from './scopeRows';

interface MeterProps {
  scope: string;
  label: string;
  spent: number;
  cap: number | null;
}

function Meter({ scope, label, spent, cap }: MeterProps): React.JSX.Element {
  if (cap === null) {
    return (
      <div className="spend-meter">
        <p className="spend-meter-label">
          {label}: {formatUsd(spent)} spent · no cap
        </p>
      </div>
    );
  }
  const percent = Math.min(100, (spent / cap) * 100);
  const rounded = Math.round(percent);
  return (
    <div className="spend-meter">
      <p className="spend-meter-label">
        {label}: {formatUsd(spent)} of {formatUsd(cap)} ({rounded}%)
      </p>
      <progress max={100} value={percent} aria-label={`${scope} ${label} spend versus cap`} />
    </div>
  );
}

interface SpendBarsProps {
  rows: ScopeRow[];
}

export function SpendBars({ rows }: SpendBarsProps): React.JSX.Element {
  return (
    <ul className="spend-bars" aria-label="Spend versus caps bars">
      {rows.map((row) => {
        const scopeName = scopeLabel(row.scope);
        return (
          <li key={row.scope} className="spend-scope">
            <p className="spend-scope-name">{scopeName}</p>
            <Meter scope={scopeName} label="Daily" spent={row.dailySpent} cap={row.dailyCap} />
            <Meter
              scope={scopeName}
              label="Monthly"
              spent={row.monthlySpent}
              cap={row.monthlyCap}
            />
          </li>
        );
      })}
    </ul>
  );
}
