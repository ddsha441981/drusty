import { ModeEditor } from '../components/modes/ModeEditor';
import { ModeList } from '../components/modes/ModeList';
import { useModesConsole } from '../modes/useModesConsole';

export function ModesPage(): React.JSX.Element {
  const { modes, stats, selected, error, notice, saving, onSelect, onSave, onToggleEnabled } =
    useModesConsole();
  const active = modes?.find((mode) => mode.name === selected) ?? null;
  return (
    <section aria-labelledby="modes-title">
      <h1 id="modes-title">Modes</h1>
      <p className="muted">
        Edit mode prompts, voices and policies. Saving reloads the mode registry immediately — the
        next call uses the new config without a restart.
      </p>
      {error !== null && (
        <p role="alert" className="error">
          {error}
        </p>
      )}
      <p role="status" aria-live="polite" className="action-feedback">
        {notice ?? ''}
      </p>
      {modes === null ? (
        <p>Loading…</p>
      ) : (
        <div className="modes-layout">
          <ModeList
            modes={modes}
            selected={selected}
            onSelect={onSelect}
            onToggle={onToggleEnabled}
          />
          {active === null ? (
            <p>No modes configured for this tenant.</p>
          ) : (
            <ModeEditor
              key={active.name}
              mode={active}
              stats={stats}
              saving={saving}
              onSave={onSave}
            />
          )}
        </div>
      )}
    </section>
  );
}
