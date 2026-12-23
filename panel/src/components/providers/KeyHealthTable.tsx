import type { KeyHealthEntry, ProviderView } from '../../providersApi';

interface KeyHealthTableProps {
  entries: KeyHealthEntry[];
  providers: ProviderView[];
}

export function KeyHealthTable({ entries, providers }: KeyHealthTableProps): React.JSX.Element {
  const names = new Map(providers.map((provider) => [provider.id, provider.name]));
  return (
    <section aria-labelledby="key-health-title" className="card">
      <h2 id="key-health-title">Key health</h2>
      {entries.length === 0 ? (
        <p className="muted">No keys stored yet.</p>
      ) : (
        <div className="table-scroll">
          <table aria-labelledby="key-health-title">
            <thead>
              <tr>
                <th scope="col">Provider</th>
                <th scope="col">Key</th>
                <th scope="col">Status</th>
                <th scope="col">Requests</th>
                <th scope="col">Errors</th>
                <th scope="col">Cooldown until</th>
              </tr>
            </thead>
            <tbody>
              {entries.map((entry) => (
                <tr key={entry.id}>
                  <td>{names.get(entry.provider_id) ?? 'Unknown provider'}</td>
                  <td>
                    <span className="masked-key" aria-label={`${entry.label} key masked`}>
                      {entry.masked}
                    </span>{' '}
                    <span className="muted">{entry.label}</span>
                  </td>
                  <td>{entry.enabled ? 'active' : 'disabled'}</td>
                  <td>{entry.requests}</td>
                  <td>{entry.errors}</td>
                  <td>{entry.cooldown_until ?? '—'}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
    </section>
  );
}
