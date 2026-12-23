import { useState } from 'react';
import type { FormEvent } from 'react';
import type { ModeOutcome, ModeRow, ModeUpdate } from '../../modesApi';
import { PolicyFields } from './PolicyFields';
import { PromptFields } from './PromptFields';
import { PromptVersion } from './PromptVersion';
import { VoiceFields } from './VoiceFields';
import { buildUpdate, draftFromMode } from './validation';
import type { FieldErrors, ModeDraft } from './validation';

interface ModeEditorProps {
  mode: ModeRow;
  stats: ModeOutcome[];
  saving: boolean;
  onSave: (name: string, update: ModeUpdate) => Promise<void>;
}

export function ModeEditor({ mode, stats, saving, onSave }: ModeEditorProps): React.JSX.Element {
  const [draft, setDraft] = useState<ModeDraft>(() => draftFromMode(mode));
  const [errors, setErrors] = useState<FieldErrors>({});
  const patch = (partial: Partial<ModeDraft>): void => {
    setDraft((prev) => ({ ...prev, ...partial }));
  };
  const onSubmit = async (event: FormEvent<HTMLFormElement>): Promise<void> => {
    event.preventDefault();
    const { update, errors: found } = buildUpdate(draft);
    setErrors(found);
    if (update === null) return;
    await onSave(mode.name, update);
  };
  const invalid = Object.keys(errors).length > 0;
  return (
    <section className="card mode-editor" aria-labelledby="mode-editor-title">
      <h2 id="mode-editor-title">{mode.name}</h2>
      <PromptVersion mode={mode} stats={stats} />
      <form onSubmit={(event) => void onSubmit(event)} noValidate>
        <PromptFields draft={draft} errors={errors} onChange={patch} />
        <VoiceFields draft={draft} errors={errors} onChange={patch} />
        <PolicyFields draft={draft} errors={errors} onChange={patch} />
        {invalid && (
          <p role="alert" className="error">
            Please fix the highlighted fields.
          </p>
        )}
        <button type="submit" disabled={saving}>
          {saving ? 'Saving…' : 'Save mode'}
        </button>
      </form>
    </section>
  );
}
