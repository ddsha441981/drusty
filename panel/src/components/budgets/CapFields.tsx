import type { CapDraft, FieldErrors } from './draft';

interface CapFieldsProps {
  scope: string;
  label: string;
  cap: CapDraft;
  errors: FieldErrors;
  onChange: (scope: string, field: 'daily' | 'monthly', value: string) => void;
}

interface CapInputProps {
  id: string;
  label: string;
  value: string;
  error: string | undefined;
  onChange: (value: string) => void;
}

function CapInput({ id, label, value, error, onChange }: CapInputProps): React.JSX.Element {
  const errorId = `${id}-error`;
  return (
    <div className="field">
      <label htmlFor={id}>{label}</label>
      <input
        id={id}
        type="number"
        min="0"
        step="0.01"
        value={value}
        onChange={(event) => onChange(event.target.value)}
        aria-invalid={error !== undefined}
        aria-describedby={error !== undefined ? errorId : undefined}
      />
      {error !== undefined && (
        <p id={errorId} className="field-error">
          {error}
        </p>
      )}
    </div>
  );
}

export function CapFields({
  scope,
  label,
  cap,
  errors,
  onChange,
}: CapFieldsProps): React.JSX.Element {
  const dailyId = `${scope}-daily`;
  const monthlyId = `${scope}-monthly`;
  return (
    <div className="cap-fields">
      <CapInput
        id={dailyId}
        label={`${label} daily cap (USD)`}
        value={cap.daily}
        error={errors[dailyId]}
        onChange={(value) => onChange(scope, 'daily', value)}
      />
      <CapInput
        id={monthlyId}
        label={`${label} monthly cap (USD)`}
        value={cap.monthly}
        error={errors[monthlyId]}
        onChange={(value) => onChange(scope, 'monthly', value)}
      />
    </div>
  );
}
