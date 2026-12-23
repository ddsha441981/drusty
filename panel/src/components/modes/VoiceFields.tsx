import type { LanguageMix } from '../../modesApi';
import { TextField } from '../providers/TextField';
import { SelectField } from './SelectField';
import type { FieldErrors, ModeDraft } from './validation';

const LANGUAGE_OPTIONS = [
  { value: 'hinglish', label: 'Hinglish' },
  { value: 'hindi', label: 'Hindi' },
  { value: 'english', label: 'English' },
];

interface VoiceFieldsProps {
  draft: ModeDraft;
  errors: FieldErrors;
  onChange: (patch: Partial<ModeDraft>) => void;
}

export function VoiceFields({ draft, errors, onChange }: VoiceFieldsProps): React.JSX.Element {
  return (
    <fieldset className="mode-fieldset">
      <legend>Voice</legend>
      <TextField
        id="mode-voice"
        label="Voice"
        value={draft.voice}
        onChange={(value) => onChange({ voice: value })}
        error={errors.voice}
        hint="TTS voice identifier, e.g. hinglish-neutral."
        required
      />
      <TextField
        id="mode-rate"
        label="Rate"
        type="number"
        value={draft.rate}
        onChange={(value) => onChange({ rate: value })}
        error={errors.rate}
        hint="Speech rate multiplier from 0.5 to 2.0."
        inputMode="numeric"
        required
      />
      <SelectField
        id="mode-language"
        label="Language mix"
        value={draft.language_mix}
        options={LANGUAGE_OPTIONS}
        onChange={(value) => onChange({ language_mix: value as LanguageMix })}
        error={errors.language_mix}
      />
    </fieldset>
  );
}
