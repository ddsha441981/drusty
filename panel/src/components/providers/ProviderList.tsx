import type {
  ApiResult,
  MaskedKey,
  PingResult,
  ProviderUpdate,
  ProviderView,
} from '../../providersApi';
import { ProviderCard } from './ProviderCard';

interface ProviderListProps {
  providers: ProviderView[];
  onPing: (id: string) => Promise<ApiResult<PingResult>>;
  onRotate: (
    provider: ProviderView,
    secret: string,
    label: string,
  ) => Promise<ApiResult<MaskedKey>>;
  onToggleEnabled: (provider: ProviderView) => Promise<ApiResult<ProviderView>>;
  onUpdate: (provider: ProviderView, update: ProviderUpdate) => Promise<ApiResult<ProviderView>>;
}

export function ProviderList({
  providers,
  onPing,
  onRotate,
  onToggleEnabled,
  onUpdate,
}: ProviderListProps): React.JSX.Element {
  return (
    <section aria-labelledby="provider-list-title">
      <h2 id="provider-list-title">Configured providers</h2>
      {providers.length === 0 ? (
        <p className="muted">No providers yet. Add one below.</p>
      ) : (
        <div className="provider-list">
          {providers.map((provider) => (
            <ProviderCard
              key={provider.id}
              provider={provider}
              onPing={onPing}
              onRotate={onRotate}
              onToggleEnabled={onToggleEnabled}
              onUpdate={onUpdate}
            />
          ))}
        </div>
      )}
    </section>
  );
}
