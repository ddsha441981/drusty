import { useState } from 'react';
import type { FormEvent } from 'react';
import type { ApiResult, ProviderInput, ProviderView } from '../../providersApi';
import { TextField } from './TextField';
import { parseNumber, validateProviderInput } from './validation';
import type { FieldErrors } from './validation';

interface ProviderFormProps {
  onAdd: (input: ProviderInput) => Promise<ApiResult<ProviderView>>;
}

export function ProviderForm({ onAdd }: ProviderFormProps): React.JSX.Element {
  const [name, setName] = useState('');
  const [baseUrl, setBaseUrl] = useState('');
  const [kind, setKind] = useState('openai-compatible');
  const [priority, setPriority] = useState('100');
  const [weight, setWeight] = useState('1');
  const [label, setLabel] = useState('primary');
  const [secret, setSecret] = useState('');
  const [errors, setErrors] = useState<FieldErrors>({});
  const [serverError, setServerError] = useState<string | null>(null);
  const [pending, setPending] = useState(false);

  const onSubmit = async (event: FormEvent<HTMLFormElement>): Promise<void> => {
    event.preventDefault();
    const trimmedSecret = secret.trim();
    const payload: ProviderInput = {
      name: name.trim(),
      base_url: baseUrl.trim(),
      kind: kind.trim(),
      priority: parseNumber(priority),
      weight: parseNumber(weight),
      label: label.trim(),
      ...(trimmedSecret === '' ? {} : { secret: trimmedSecret }),
    };
    const found = validateProviderInput(payload);
    setErrors(found);
    if (Object.keys(found).length > 0) return;
    setPending(true);
    setServerError(null);
    const result = await onAdd(payload);
    setPending(false);
    if (result.ok) {
      setName('');
      setBaseUrl('');
      setKind('openai-compatible');
      setPriority('100');
      setWeight('1');
      setLabel('primary');
      setSecret('');
    } else {
      setServerError(result.message);
    }
  };

  return (
    <section aria-labelledby="add-provider-title" className="card">
      <h2 id="add-provider-title">Add provider</h2>
      <form className="provider-form" onSubmit={(event) => void onSubmit(event)} noValidate>
        <TextField
          id="add-name"
          label="Name"
          value={name}
          onChange={setName}
          error={errors.name}
          required
        />
        <TextField
          id="add-base-url"
          label="Base URL"
          type="url"
          value={baseUrl}
          onChange={setBaseUrl}
          error={errors.base_url}
          hint="OpenAI-compatible endpoint, e.g. https://openrouter.ai/api/v1"
          inputMode="url"
          required
        />
        <TextField
          id="add-kind"
          label="Kind"
          value={kind}
          onChange={setKind}
          error={errors.kind}
          required
        />
        <TextField
          id="add-priority"
          label="Priority"
          type="number"
          value={priority}
          onChange={setPriority}
          error={errors.priority}
          hint="Lower number is preferred."
          inputMode="numeric"
        />
        <TextField
          id="add-weight"
          label="Weight"
          type="number"
          value={weight}
          onChange={setWeight}
          error={errors.weight}
          hint="Higher wins ties."
          inputMode="numeric"
        />
        <TextField
          id="add-label"
          label="Key label"
          value={label}
          onChange={setLabel}
          error={errors.label}
        />
        <TextField
          id="add-secret"
          label="API secret"
          type="password"
          value={secret}
          onChange={setSecret}
          error={errors.secret}
          hint="Encrypted at rest. Only the last 4 characters are ever shown again."
          autoComplete="off"
        />
        {serverError !== null && (
          <p role="alert" className="error">
            {serverError}
          </p>
        )}
        <button type="submit" disabled={pending}>
          {pending ? 'Adding…' : 'Add provider'}
        </button>
      </form>
    </section>
  );
}
