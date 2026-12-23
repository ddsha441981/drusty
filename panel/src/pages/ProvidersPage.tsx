import { pingProvider } from '../providersApi';
import { KeyHealthTable } from '../components/providers/KeyHealthTable';
import { ProviderForm } from '../components/providers/ProviderForm';
import { ProviderList } from '../components/providers/ProviderList';
import { RoutePriorityList } from '../components/providers/RoutePriorityList';
import { useProviderConsole } from '../providers/useProviderConsole';

export function ProvidersPage(): React.JSX.Element {
  const {
    providers,
    health,
    routes,
    error,
    notice,
    onAdd,
    onUpdate,
    onToggleEnabled,
    onRotate,
    onReorder,
  } = useProviderConsole();

  return (
    <section aria-labelledby="providers-title">
      <h1 id="providers-title">Providers</h1>
      <p className="muted">
        Manage LLM providers, keys and failover priority. Key secrets are sent once for storage and
        are never shown again — only the masked last four characters.
      </p>
      {error !== null && (
        <p role="alert" className="error">
          {error}
        </p>
      )}
      <p role="status" aria-live="polite" className="action-feedback">
        {notice ?? ''}
      </p>
      {providers === null ? (
        <p>Loading…</p>
      ) : (
        <div className="providers-layout">
          <ProviderList
            providers={providers}
            onPing={pingProvider}
            onRotate={onRotate}
            onToggleEnabled={onToggleEnabled}
            onUpdate={onUpdate}
          />
          <ProviderForm onAdd={onAdd} />
          <RoutePriorityList routes={routes} onReorder={onReorder} />
          <KeyHealthTable entries={health} providers={providers} />
        </div>
      )}
    </section>
  );
}
