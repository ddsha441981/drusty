import { formatUsd, scopeLabel } from './scopeRows';
import type { ScopeRow } from './scopeRows';

interface SpendTableProps {
  rows: ScopeRow[];
}

function capText(cap: number | null): string {
  return cap === null ? 'No cap' : formatUsd(cap);
}

export function SpendTable({ rows }: SpendTableProps): React.JSX.Element {
  return (
    <div className="table-scroll">
      <table aria-label="Spend versus caps">
        <caption>Spend versus caps (USD, UTC day and month)</caption>
        <thead>
          <tr>
            <th scope="col">Scope</th>
            <th scope="col">Daily spent</th>
            <th scope="col">Daily cap</th>
            <th scope="col">Monthly spent</th>
            <th scope="col">Monthly cap</th>
          </tr>
        </thead>
        <tbody>
          {rows.map((row) => (
            <tr key={row.scope}>
              <th scope="row">{scopeLabel(row.scope)}</th>
              <td>{formatUsd(row.dailySpent)}</td>
              <td>{capText(row.dailyCap)}</td>
              <td>{formatUsd(row.monthlySpent)}</td>
              <td>{capText(row.monthlyCap)}</td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}
