import { TextField } from '../providers/TextField';
import { TextAreaField } from './TextAreaField';
import type { FieldErrors, ModeDraft } from './validation';

interface PromptFieldsProps {
  draft: ModeDraft;
  errors: FieldErrors;
  onChange: (patch: Partial<ModeDraft>) => void;
}

export function PromptFields({ draft, errors, onChange }: PromptFieldsProps): React.JSX.Element {
  return (
    <fieldset className="mode-fieldset">
      <legend>Prompt</legend>
      <TextField
        id="mode-persona"
        label="Persona name"
        value={draft.persona_name}
        onChange={(value) => onChange({ persona_name: value })}
        error={errors.persona_name}
        hint="Display name the assistant uses in this mode (Girlfriend persona is a Tier-3 placeholder)."
        required
      />
      <TextAreaField
        id="mode-prompt"
        label="System prompt"
        value={draft.system_prompt}
        onChange={(value) => onChange({ system_prompt: value })}
        error={errors.system_prompt}
        hint="Changes the prompt version key; feedback stats reset to the new version."
        rows={8}
        required
      />
      <TextAreaField
        id="mode-context-card"
        label="Context card"
        value={draft.context_card}
        onChange={(value) => onChange({ context_card: value })}
        error={errors.context_card}
        hint="Injected into the prompt. Use {{availability}} for the availability line."
        rows={3}
        required
      />
    </fieldset>
  );
}
