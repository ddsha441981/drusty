import { useState } from 'react';
import type {
  ApiResult,
  MaskedKey,
  PingResult,
  ProviderUpdate,
  ProviderView,
} from '../../providersApi';
import { EditProviderForm } from './EditProviderForm';
import { RotateForm } from './RotateForm';

interface ProviderCardProps {
  provider: ProviderView;
  onPing: (id: string) => Promise<ApiResult<PingResult>>;
  onRotate: (
    provider: ProviderView,
    secret: string,
    label: string,
  ) => Promise<ApiResult<MaskedKey>>;
  onToggleEnabled: (provider: ProviderView) => Promise<ApiResult<ProviderView>>;
  onUpdate: (provider: ProviderView, update: ProviderUpdate) => Promise<ApiResult<ProviderView>>;
}

type PingState =
  | { kind: 'idle' }
  | { kind: 'pending' }
  | { kind: 'done'; result: PingResult }
  | { kind: 'failed'; message: string };

export function ProviderCard({
  provider,
  onPing,
  onRotate,
  onToggleEnabled,
  onUpdate,
}: ProviderCardProps): React.JSX.Element {
  const [ping, setPing] = useState<PingState>({ kind: 'idle' });
  const [showEdit, setShowEdit] = useState(false);
  const [showRotate, setShowRotate] = useState(false);
  const [toggling, setToggling] = useState(false);

  const runPing = async (): Promise<void> => {
    setPing({ kind: 'pending' });
    const result = await onPing(provider.id);
    setPing(
      result.ok
        ? { kind: 'done', result: result.data }
        : { kind: 'failed', message: result.message },
    );
  };

  const toggle = async (): Promise<void> => {
    setToggling(true);
    await onToggleEnabled(provider);
    setToggling(false);
  };

  return (
    <article className="provider-card" aria-labelledby={`provider-${provider.id}`}>
      <div className="provider-header">
        <h3 id={`provider-${provider.id}`}>{provider.name}</h3>
        <span className={`chip chip-${provider.status}`}>{provider.status}</span>
        <span className={`chip ${provider.enabled ? 'chip-enabled' : 'chip-disabled'}`}>
          {provider.enabled ? 'enabled' : 'disabled'}
        </span>
      </div>
      <p className="provider-meta">
        <span>{provider.base_url}</span> · <span>{provider.kind}</span> · priority{' '}
        <span>{provider.priority}</span> · weight <span>{provider.weight}</span>
      </p>
      <ul className="key-list" aria-label={`Keys for ${provider.name}`}>
        {provider.keys.map((key) => (
          <li key={key.id}>
            <span className="masked-key" aria-label={`${key.label} key ending in last four`}>
              {key.masked}
            </span>{' '}
            <span className="muted">{key.label}</span>{' '}
            <span className={`chip ${key.enabled ? 'chip-enabled' : 'chip-disabled'}`}>
              {key.enabled ? 'active' : 'disabled'}
            </span>
          </li>
        ))}
        {provider.keys.length === 0 && <li className="muted">No keys stored.</li>}
      </ul>
      <div className="actions">
        <button
          type="button"
          className="secondary"
          disabled={ping.kind === 'pending'}
          onClick={() => void runPing()}
        >
          {ping.kind === 'pending' ? 'Testing…' : 'Test connection'}
        </button>
        <button type="button" className="secondary" onClick={() => setShowEdit((open) => !open)}>
          {showEdit ? 'Close edit' : 'Edit'}
        </button>
        <button type="button" className="secondary" onClick={() => setShowRotate((open) => !open)}>
          {showRotate ? 'Close rotate' : 'Rotate key'}
        </button>
        <button
          type="button"
          className="secondary"
          disabled={toggling}
          onClick={() => void toggle()}
        >
          {provider.enabled ? 'Disable' : 'Enable'}
        </button>
      </div>
      {ping.kind === 'done' && (
        <p className={ping.result.ok ? 'ping-ok' : 'ping-failed'} role="status" aria-live="polite">
          {ping.result.ok ? 'Healthy' : 'Unhealthy'}
          {ping.result.http_status === null ? '' : ` · HTTP ${ping.result.http_status}`} ·{' '}
          {ping.result.latency_ms} ms · {ping.result.detail}
        </p>
      )}
      {ping.kind === 'failed' && (
        <p role="alert" className="error">
          Test failed: {ping.message}
        </p>
      )}
      {showEdit && (
        <EditProviderForm
          provider={provider}
          onSave={(update) => onUpdate(provider, update)}
          onDone={() => setShowEdit(false)}
        />
      )}
      {showRotate && (
        <RotateForm
          providerId={provider.id}
          providerName={provider.name}
          onRotate={(secret, label) => onRotate(provider, secret, label)}
          onDone={() => setShowRotate(false)}
        />
      )}
    </article>
  );
}
