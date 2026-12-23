import { useState } from 'react';
import type { FormEvent } from 'react';
import type { ApiResult, MaskedKey } from '../../providersApi';
import { TextField } from './TextField';
import { validateSecret } from './validation';

interface RotateFormProps {
  providerId: string;
  providerName: string;
  onRotate: (secret: string, label: string) => Promise<ApiResult<MaskedKey>>;
  onDone: () => void;
}

export function RotateForm({
  providerId,
  providerName,
  onRotate,
  onDone,
}: RotateFormProps): React.JSX.Element {
  const [secret, setSecret] = useState('');
  const [label, setLabel] = useState('rotated');
  const [secretError, setSecretError] = useState<string | undefined>(undefined);
  const [serverError, setServerError] = useState<string | null>(null);
  const [pending, setPending] = useState(false);

  const onSubmit = async (event: FormEvent<HTMLFormElement>): Promise<void> => {
    event.preventDefault();
    const problem = validateSecret(secret);
    setSecretError(problem);
    if (problem !== undefined) return;
    setPending(true);
    setServerError(null);
    const result = await onRotate(secret.trim(), label.trim() === '' ? 'rotated' : label.trim());
    setPending(false);
    if (result.ok) {
      setSecret('');
      onDone();
    } else {
      setServerError(result.message);
    }
  };

  return (
    <form
      className="provider-form"
      aria-label={`Rotate key for ${providerName}`}
      onSubmit={(event) => void onSubmit(event)}
      noValidate
    >
      <TextField
        id={`rotate-secret-${providerId}`}
        label={`New secret for ${providerName}`}
        type="password"
        value={secret}
        onChange={setSecret}
        error={secretError}
        hint="The old key is disabled once the new key is saved."
        autoComplete="off"
        required
      />
      <TextField
        id={`rotate-label-${providerId}`}
        label="New key label"
        value={label}
        onChange={setLabel}
      />
      {serverError !== null && (
        <p role="alert" className="error">
          {serverError}
        </p>
      )}
      <div className="actions">
        <button type="submit" disabled={pending}>
          {pending ? 'Rotating…' : 'Rotate key'}
        </button>
        <button type="button" className="secondary" onClick={onDone}>
          Cancel
        </button>
      </div>
    </form>
  );
}
