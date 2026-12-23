import type { CallList } from '../../callsApi';

interface CallsPagerProps {
  data: CallList;
  onPage: (offset: number) => void;
}

export function CallsPager({ data, onPage }: CallsPagerProps): React.JSX.Element {
  const shown = data.calls.length;
  const first = shown === 0 ? 0 : data.offset + 1;
  const last = data.offset + shown;
  const hasPrev = data.offset > 0;
  const hasNext = data.offset + data.limit < data.total;
  const prevOffset = Math.max(0, data.offset - data.limit);
  return (
    <div className="pagination">
      <p className="pager-summary" role="status" aria-live="polite">
        Showing {first}–{last} of {data.total}
      </p>
      <button
        type="button"
        className="secondary"
        disabled={!hasPrev}
        onClick={() => onPage(prevOffset)}
      >
        Previous
      </button>
      <button
        type="button"
        className="secondary"
        disabled={!hasNext}
        onClick={() => onPage(data.offset + data.limit)}
      >
        Next
      </button>
    </div>
  );
}
