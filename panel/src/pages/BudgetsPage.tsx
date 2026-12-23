import { useBudgetsConsole } from '../budgets/useBudgetsConsole';
import { BudgetForm } from '../components/budgets/BudgetForm';
import { SpendVisualization } from '../components/budgets/SpendVisualization';

export function BudgetsPage(): React.JSX.Element {
  const budgets = useBudgetsConsole();
  return (
    <section aria-labelledby="budgets-title">
      <h1 id="budgets-title">Budgets</h1>
      <p className="muted">
        Spend caps per task and tenant-wide. Rule changes apply to the next completion.
      </p>
      {budgets.error !== null && (
        <p role="alert" className="error">
          {budgets.error}
        </p>
      )}
      {budgets.notice !== null && (
        <p role="status" className="notice">
          {budgets.notice}
        </p>
      )}
      {budgets.data === null ? (
        budgets.error === null ? (
          <p>Loading…</p>
        ) : null
      ) : (
        <>
          <SpendVisualization view={budgets.data} />
          <BudgetForm
            initial={budgets.data.config}
            tasks={budgets.data.tasks}
            saving={budgets.saving}
            onSave={budgets.onSave}
          />
        </>
      )}
    </section>
  );
}
