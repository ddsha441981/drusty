import { useCallback, useEffect, useState } from 'react';
import { getBudgets, updateBudgets } from '../budgetsApi';
import type { BudgetUpdate, BudgetView } from '../budgetsApi';

export interface BudgetsConsole {
  data: BudgetView | null;
  error: string | null;
  notice: string | null;
  saving: boolean;
  onSave: (update: BudgetUpdate) => Promise<void>;
}

export function useBudgetsConsole(): BudgetsConsole {
  const [data, setData] = useState<BudgetView | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);

  useEffect(() => {
    let active = true;
    void getBudgets().then((result) => {
      if (!active) return;
      if (result.ok) {
        setData(result.data);
      } else {
        setError(result.message);
      }
    });
    return () => {
      active = false;
    };
  }, []);

  const onSave = useCallback(async (update: BudgetUpdate): Promise<void> => {
    setSaving(true);
    setNotice(null);
    setError(null);
    const result = await updateBudgets(update);
    if (result.ok) {
      setData(result.data);
      setNotice('Budget config saved. Rule changes apply to the next completion.');
    } else {
      setError(result.message);
    }
    setSaving(false);
  }, []);

  return { data, error, notice, saving, onSave };
}
