import type { ModeRow } from '../../modesApi';

interface ModeListProps {
  modes: ModeRow[];
  selected: string | null;
  onSelect: (name: string) => void;
  onToggle: (mode: ModeRow) => void;
}

export function ModeList({
  modes,
  selected,
  onSelect,
  onToggle,
}: ModeListProps): React.JSX.Element {
  return (
    <section className="mode-list-card card" aria-labelledby="mode-list-title">
      <h2 id="mode-list-title">Call modes</h2>
      <ul className="mode-list">
        {modes.map((mode) => (
          <li key={mode.name} className="mode-row">
            <button
              type="button"
              className={selected === mode.name ? 'mode-select mode-select-active' : 'mode-select'}
              aria-pressed={selected === mode.name}
              onClick={() => onSelect(mode.name)}
            >
              <span className="mode-name">{mode.name}</span>
              <span className="mode-meta">
                {mode.voice} · {mode.rate}x · {mode.language_mix}
              </span>
            </button>
            <span className={mode.enabled ? 'chip chip-enabled' : 'chip chip-disabled'}>
              {mode.enabled ? 'Enabled' : 'Disabled'}
            </span>
            <label className="field field-checkbox mode-toggle">
              <input
                type="checkbox"
                checked={mode.enabled}
                aria-label={`Enable ${mode.name} mode`}
                onChange={() => onToggle(mode)}
              />
              Enable
            </label>
          </li>
        ))}
      </ul>
    </section>
  );
}
