import type { DetailSharing, TransferMode } from '../../modesApi';
import { TextField } from '../providers/TextField';
import { SelectField } from './SelectField';
import type { FieldErrors, ModeDraft } from './validation';

const DETAIL_OPTIONS = [
  { value: 'none', label: 'None — share nothing personal' },
  { value: 'availability_only', label: 'Availability only' },
  { value: 'full', label: 'Full — context card details' },
];

const TRANSFER_OPTIONS = [
  { value: 'owner_approval', label: 'Owner approval only' },
  { value: 'never', label: 'Never transfer' },
];

interface PolicyFieldsProps {
  draft: ModeDraft;
  errors: FieldErrors;
  onChange: (patch: Partial<ModeDraft>) => void;
}

export function PolicyFields({ draft, errors, onChange }: PolicyFieldsProps): React.JSX.Element {
  return (
    <fieldset className="mode-fieldset">
      <legend>Policy</legend>
      <SelectField
        id="mode-detail-sharing"
        label="Detail sharing"
        value={draft.detail_sharing}
        options={DETAIL_OPTIONS}
        onChange={(value) => onChange({ detail_sharing: value as DetailSharing })}
      />
      <SelectField
        id="mode-transfer"
        label="Transfer"
        value={draft.transfer}
        options={TRANSFER_OPTIONS}
        onChange={(value) => onChange({ transfer: value as TransferMode })}
      />
      <label className="field field-checkbox">
        <input
          type="checkbox"
          checked={draft.take_message}
          onChange={(event) => onChange({ take_message: event.target.checked })}
        />
        Take a message
      </label>
      <label className="field field-checkbox">
        <input
          type="checkbox"
          checked={draft.schedule_callback}
          onChange={(event) => onChange({ schedule_callback: event.target.checked })}
        />
        Offer callback slot
      </label>
      <TextField
        id="mode-memory-depth"
        label="Caller memory depth"
        type="number"
        value={draft.caller_memory_depth}
        onChange={(value) => onChange({ caller_memory_depth: value })}
        error={errors.caller_memory_depth}
        hint="Recent caller-history summaries injected into the prompt (0 to 5)."
        inputMode="numeric"
      />
    </fieldset>
  );
}
