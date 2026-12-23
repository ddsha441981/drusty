interface TextFieldProps {
  id: string;
  label: string;
  value: string;
  onChange: (value: string) => void;
  type?: 'text' | 'url' | 'password' | 'number';
  error?: string | undefined;
  hint?: string;
  autoComplete?: string;
  inputMode?: 'text' | 'numeric' | 'url';
  required?: boolean;
}

export function TextField({
  id,
  label,
  value,
  onChange,
  type = 'text',
  error,
  hint,
  autoComplete,
  inputMode,
  required,
}: TextFieldProps): React.JSX.Element {
  const errorId = `${id}-error`;
  const hintId = `${id}-hint`;
  const describedBy =
    [hint === undefined ? null : hintId, error === undefined ? null : errorId]
      .filter((part): part is string => part !== null)
      .join(' ') || undefined;
  return (
    <div className="field">
      <label htmlFor={id}>{label}</label>
      <input
        id={id}
        type={type}
        value={value}
        onChange={(event) => onChange(event.target.value)}
        aria-invalid={error === undefined ? undefined : true}
        aria-describedby={describedBy}
        autoComplete={autoComplete}
        inputMode={inputMode}
        required={required}
      />
      {hint !== undefined && (
        <p id={hintId} className="field-hint">
          {hint}
        </p>
      )}
      {error !== undefined && (
        <p id={errorId} className="field-error">
          {error}
        </p>
      )}
    </div>
  );
}
