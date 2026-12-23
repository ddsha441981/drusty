import { useCallback, useEffect, useState } from 'react';
import type { ModeOutcome, ModeRow, ModeUpdate } from '../modesApi';
import { fetchFeedbackStats, listModes, updateMode } from '../modesApi';

type Loaded = { ok: true; modes: ModeRow[]; stats: ModeOutcome[] } | { ok: false; message: string };

async function loadAll(): Promise<Loaded> {
  const [modeResult, statsResult] = await Promise.all([listModes(), fetchFeedbackStats()]);
  if (!modeResult.ok) return { ok: false, message: modeResult.message };
  if (!statsResult.ok) return { ok: false, message: statsResult.message };
  return { ok: true, modes: modeResult.data, stats: statsResult.data };
}

export interface ModesConsoleState {
  modes: ModeRow[] | null;
  stats: ModeOutcome[];
  selected: string | null;
  error: string | null;
  notice: string | null;
  saving: boolean;
  onSelect: (name: string) => void;
  onSave: (name: string, update: ModeUpdate) => Promise<void>;
  onToggleEnabled: (mode: ModeRow) => Promise<void>;
}

export function useModesConsole(): ModesConsoleState {
  const [modes, setModes] = useState<ModeRow[] | null>(null);
  const [stats, setStats] = useState<ModeOutcome[]>([]);
  const [selected, setSelected] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);

  const apply = useCallback((loaded: Loaded): void => {
    if (!loaded.ok) {
      setError(loaded.message);
      return;
    }
    setError(null);
    setModes(loaded.modes);
    setStats(loaded.stats);
    setSelected((prev) => prev ?? loaded.modes[0]?.name ?? null);
  }, []);

  useEffect(() => {
    let active = true;
    void loadAll().then((loaded) => {
      if (active) apply(loaded);
    });
    return () => {
      active = false;
    };
  }, [apply]);

  const applyRow = useCallback((row: ModeRow): void => {
    setModes((prev) => prev?.map((mode) => (mode.name === row.name ? row : mode)) ?? null);
  }, []);

  const onSelect = useCallback((name: string): void => {
    setSelected(name);
  }, []);

  const onSave = useCallback(
    async (name: string, update: ModeUpdate): Promise<void> => {
      setSaving(true);
      const result = await updateMode(name, update);
      setSaving(false);
      if (result.ok) {
        applyRow(result.data);
        setError(null);
        setNotice(`Saved mode ${name} (prompt version ${result.data.prompt_version}).`);
      } else {
        setError(result.message);
      }
    },
    [applyRow],
  );

  const onToggleEnabled = useCallback(
    async (mode: ModeRow): Promise<void> => {
      const next = !mode.enabled;
      const result = await updateMode(mode.name, { enabled: next });
      if (result.ok) {
        applyRow(result.data);
        setError(null);
        setNotice(`${next ? 'Enabled' : 'Disabled'} mode ${mode.name}.`);
      } else {
        setError(result.message);
      }
    },
    [applyRow],
  );

  return {
    modes,
    stats,
    selected,
    error,
    notice,
    saving,
    onSelect,
    onSave,
    onToggleEnabled,
  };
}
