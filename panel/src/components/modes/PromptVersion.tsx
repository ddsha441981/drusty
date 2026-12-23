import type { ModeOutcome, ModeRow } from '../../modesApi';

interface PromptVersionProps {
  mode: ModeRow;
  stats: ModeOutcome[];
}

export function PromptVersion({ mode, stats }: PromptVersionProps): React.JSX.Element {
  const bucket = stats.find(
    (outcome) => outcome.mode === mode.name && outcome.prompt_version === mode.prompt_version,
  );
  return (
    <section className="mode-version" aria-labelledby="prompt-version-title">
      <h3 id="prompt-version-title">Prompt version</h3>
      <p>
        Version <code>{mode.prompt_version}</code> · updated {mode.updated_at}
      </p>
      <p className="field-hint">
        {bucket === undefined
          ? 'No feedback yet for this version.'
          : `Feedback for this version: up ${bucket.up} · down ${bucket.down} · total ${bucket.total}.`}
      </p>
    </section>
  );
}
