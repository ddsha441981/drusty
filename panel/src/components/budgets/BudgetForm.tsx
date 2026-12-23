import { useState } from 'react';
import type { FormEvent } from 'react';
import { BREACH_ACTIONS } from '../../budgetsApi';
import type { BreachAction, BudgetConfigView, BudgetUpdate } from '../../budgetsApi';
import { CapFields } from './CapFields';
import { EMPTY_CAP, buildBudgetUpdate, draftFromConfig } from './draft';
import type { BudgetDraft, FieldErrors } from './draft';

interface BudgetFormProps {
  initial: BudgetConfigView;
  tasks: string[];
  saving: boolean;
  onSave: (update: BudgetUpdate) => Promise<void>;
}

const ACTION_LABELS: Record<BreachAction, string> = {
  degrade_ladder: 'Degrade ladder (skip paid tiers)',
  message_only: 'Message only (no long generations)',
  alert_only: 'Alert only (keep spending)',
};

export function BudgetForm({ initial, tasks, saving, onSave }: BudgetFormProps): React.JSX.Element {
  const [draft, setDraft] = useState<BudgetDraft>(() => draftFromConfig(initial, tasks));
  const [errors, setErrors] = useState<FieldErrors>({});

  const setCap = (scope: string, field: 'daily' | 'monthly', value: string): void => {
    setDraft((prev) => {
      const current = prev.caps[scope] ?? EMPTY_CAP;
      return {
        ...prev,
        caps: { ...prev.caps, [scope]: { ...current, [field]: value } },
      };
    });
  };
  const onSubmit = (event: FormEvent<HTMLFormElement>): void => {
    event.preventDefault();
    const { update, errors: found } = buildBudgetUpdate(draft);
    setErrors(found);
    if (update === null) return;
    void onSave(update);
  };
  const invalid = Object.keys(errors).length > 0;

  return (
    <section className="card budget-form" aria-labelledby="budget-form-title">
      <h2 id="budget-form-title">Caps and rules</h2>
      <form onSubmit={onSubmit} noValidate>
        <fieldset className="budget-fieldset">
          <legend>Tenant-wide caps</legend>
          <CapFields
            scope="tenant"
            label="Tenant"
            cap={draft.caps.tenant ?? EMPTY_CAP}
            errors={errors}
            onChange={setCap}
          />
        </fieldset>
        <fieldset className="budget-fieldset">
          <legend>Per-task caps</legend>
          {tasks.map((task) => (
            <div key={task} className="cap-task" role="group" aria-label={`${task} caps`}>
              <CapFields
                scope={task}
                label={task}
                cap={draft.caps[task] ?? EMPTY_CAP}
                errors={errors}
                onChange={setCap}
              />
            </div>
          ))}
        </fieldset>
        <fieldset className="budget-fieldset">
          <legend>Alert and auto-degrade rule</legend>
          <div className="field">
            <label htmlFor="threshold">Alert threshold (%)</label>
            <input
              id="threshold"
              type="number"
              min="1"
              max="99"
              step="0.1"
              value={draft.thresholdPct}
              onChange={(event) =>
                setDraft((prev) => ({ ...prev, thresholdPct: event.target.value }))
              }
              aria-invalid={errors.threshold !== undefined}
              aria-describedby={errors.threshold !== undefined ? 'threshold-error' : undefined}
            />
            {errors.threshold !== undefined && (
              <p id="threshold-error" className="field-error">
                {errors.threshold}
              </p>
            )}
          </div>
          <div className="field">
            <label htmlFor="breach-action">Auto-degrade rule</label>
            <select
              id="breach-action"
              value={draft.breachAction}
              onChange={(event) =>
                setDraft((prev) => ({
                  ...prev,
                  breachAction: event.target.value as BreachAction,
                }))
              }
            >
              {BREACH_ACTIONS.map((action) => (
                <option key={action} value={action}>
                  {ACTION_LABELS[action]}
                </option>
              ))}
            </select>
          </div>
        </fieldset>
        {invalid && (
          <p role="alert" className="error">
            Please fix the highlighted fields.
          </p>
        )}
        <button type="submit" disabled={saving}>
          {saving ? 'Saving…' : 'Save budget'}
        </button>
      </form>
    </section>
  );
}
