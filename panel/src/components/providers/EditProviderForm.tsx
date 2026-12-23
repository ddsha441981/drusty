import { useState } from 'react';
import type { FormEvent } from 'react';
import type { ApiResult, ProviderUpdate, ProviderView } from '../../providersApi';
import { TextField } from './TextField';
import { parseNumber, validateProviderUpdate } from './validation';
import type { FieldErrors } from './validation';

interface EditProviderFormProps {
  provider: ProviderView;
  onSave: (update: ProviderUpdate) => Promise<ApiResult<ProviderView>>;
  onDone: () => void;
}

export function EditProviderForm({
  provider,
  onSave,
  onDone,
}: EditProviderFormProps): React.JSX.Element {
  const [name, setName] = useState(provider.name);
  const [baseUrl, setBaseUrl] = useState(provider.base_url);
  const [kind, setKind] = useState(provider.kind);
  const [priority, setPriority] = useState(String(provider.priority));
  const [weight, setWeight] = useState(String(provider.weight));
  const [enabled, setEnabled] = useState(provider.enabled);
  const [errors, setErrors] = useState<FieldErrors>({});
  const [serverError, setServerError] = useState<string | null>(null);
  const [pending, setPending] = useState(false);

  const onSubmit = async (event: FormEvent<HTMLFormElement>): Promise<void> => {
    event.preventDefault();
    const update: ProviderUpdate = {
      name: name.trim(),
      base_url: baseUrl.trim(),
      kind: kind.trim(),
      priority: parseNumber(priority),
      weight: parseNumber(weight),
      enabled,
    };
    const found = validateProviderUpdate(update);
    setErrors(found);
    if (Object.keys(found).length > 0) return;
    setPending(true);
    setServerError(null);
    const result = await onSave(update);
    setPending(false);
    if (result.ok) {
      onDone();
    } else {
      setServerError(result.message);
    }
  };

  return (
    <form
      className="provider-form"
      aria-label={`Edit ${provider.name}`}
      onSubmit={(event) => void onSubmit(event)}
      noValidate
    >
      <TextField
        id={`edit-name-${provider.id}`}
        label="Name"
        value={name}
        onChange={setName}
        error={errors.name}
      />
      <TextField
        id={`edit-url-${provider.id}`}
        label="Base URL"
        type="url"
        value={baseUrl}
        onChange={setBaseUrl}
        error={errors.base_url}
        inputMode="url"
      />
      <TextField
        id={`edit-kind-${provider.id}`}
        label="Kind"
        value={kind}
        onChange={setKind}
        error={errors.kind}
      />
      <TextField
        id={`edit-priority-${provider.id}`}
        label="Priority"
        type="number"
        value={priority}
        onChange={setPriority}
        error={errors.priority}
        inputMode="numeric"
      />
      <TextField
        id={`edit-weight-${provider.id}`}
        label="Weight"
        type="number"
        value={weight}
        onChange={setWeight}
        error={errors.weight}
        inputMode="numeric"
      />
      <div className="field field-checkbox">
        <input
          id={`edit-enabled-${provider.id}`}
          type="checkbox"
          checked={enabled}
          onChange={(event) => setEnabled(event.target.checked)}
        />
        <label htmlFor={`edit-enabled-${provider.id}`}>Enabled for routing</label>
      </div>
      {serverError !== null && (
        <p role="alert" className="error">
          {serverError}
        </p>
      )}
      <div className="actions">
        <button type="submit" disabled={pending}>
          {pending ? 'Saving…' : 'Save changes'}
        </button>
        <button type="button" className="secondary" onClick={onDone}>
          Cancel
        </button>
      </div>
    </form>
  );
}
