import type { CallList } from '../../callsApi';

interface CallsTableProps {
  data: CallList;
  onOpen: (callId: string) => void;
}

export function CallsTable({ data, onOpen }: CallsTableProps): React.JSX.Element {
  if (data.calls.length === 0) {
    return <p className="empty-state">No calls found.</p>;
  }
  return (
    <div className="table-scroll">
      <table aria-label="Call history">
        <thead>
          <tr>
            <th scope="col">Started (UTC)</th>
            <th scope="col">Caller</th>
            <th scope="col">Mode</th>
            <th scope="col">Summary</th>
            <th scope="col">Feedback</th>
            <th scope="col">Detail</th>
          </tr>
        </thead>
        <tbody>
          {data.calls.map((call) => (
            <tr key={call.id}>
              <td>{call.started_at}</td>
              <td>{call.alias}</td>
              <td>{call.mode}</td>
              <td>{call.summary ?? '—'}</td>
              <td>
                <span
                  className={
                    call.feedback === 'up'
                      ? 'chip chip-enabled'
                      : call.feedback === 'down'
                        ? 'chip chip-disabled'
                        : 'chip chip-unknown'
                  }
                >
                  {call.feedback === 'up' ? 'Up' : call.feedback === 'down' ? 'Down' : '—'}
                </span>
              </td>
              <td>
                <button
                  type="button"
                  className="secondary"
                  aria-label={`View call ${call.alias}`}
                  onClick={() => onOpen(call.id)}
                >
                  View
                </button>
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}
