import type { BreachAction, BudgetConfigView, BudgetUpdate, Caps } from '../../budgetsApi';

export interface CapDraft {
  daily: string;
  monthly: string;
}

export interface BudgetDraft {
  thresholdPct: string;
  breachAction: BreachAction;
  caps: Record<string, CapDraft>;
}

export type FieldErrors = Record<string, string>;

const EMPTY_CAP: CapDraft = { daily: '', monthly: '' };

function capToDraft(caps: Caps | undefined): CapDraft {
  return {
    daily: caps?.daily_usd === null || caps?.daily_usd === undefined ? '' : String(caps.daily_usd),
    monthly:
      caps?.monthly_usd === null || caps?.monthly_usd === undefined ? '' : String(caps.monthly_usd),
  };
}

export function draftFromConfig(initial: BudgetConfigView, tasks: string[]): BudgetDraft {
  const caps: Record<string, CapDraft> = { tenant: capToDraft(initial.tenant_caps) };
  for (const task of tasks) {
    caps[task] = capToDraft(initial.task_caps[task]);
  }
  return {
    thresholdPct: String(Math.round(initial.alert_threshold * 10000) / 100),
    breachAction: initial.breach_action,
    caps,
  };
}

function parseCap(raw: string, key: string, errors: FieldErrors): number | null {
  const trimmed = raw.trim();
  if (trimmed === '') return null;
  const value = Number(trimmed);
  if (!Number.isFinite(value) || value <= 0) {
    errors[key] = 'Enter a positive USD amount or leave blank.';
    return null;
  }
  return value;
}

export function buildBudgetUpdate(draft: BudgetDraft): {
  update: BudgetUpdate | null;
  errors: FieldErrors;
} {
  const errors: FieldErrors = {};
  const pct = Number(draft.thresholdPct);
  if (draft.thresholdPct.trim() === '' || !Number.isFinite(pct) || pct <= 0 || pct >= 100) {
    errors.threshold = 'Enter a percentage between 0 and 100 (exclusive).';
  }
  const caps: Record<string, Caps> = {};
  for (const [scope, cap] of Object.entries(draft.caps)) {
    caps[scope] = {
      daily_usd: parseCap(cap.daily, `${scope}-daily`, errors),
      monthly_usd: parseCap(cap.monthly, `${scope}-monthly`, errors),
    };
  }
  if (Object.keys(errors).length > 0) {
    return { update: null, errors };
  }
  const tenant = caps.tenant ?? { daily_usd: null, monthly_usd: null };
  const task_caps: Record<string, Caps> = {};
  for (const [scope, cap] of Object.entries(caps)) {
    if (scope === 'tenant') continue;
    if (cap.daily_usd !== null || cap.monthly_usd !== null) {
      task_caps[scope] = cap;
    }
  }
  return {
    update: {
      alert_threshold: Math.round(pct * 100) / 10000,
      breach_action: draft.breachAction,
      tenant_caps: tenant,
      task_caps,
    },
    errors,
  };
}

export { EMPTY_CAP };
