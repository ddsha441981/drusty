import type { SearchResults } from '../../callsApi';

interface SearchResultsListProps {
  result: SearchResults;
  onOpen: (callId: string) => void;
}

export function SearchResultsList({ result, onOpen }: SearchResultsListProps): React.JSX.Element {
  return (
    <section className="search-results" aria-labelledby="search-results-title">
      <h2 id="search-results-title">Transcript search results</h2>
      {result.hits.length === 0 ? (
        <p className="empty-state">No transcript lines matched “{result.query}”.</p>
      ) : (
        <ul className="hit-list">
          {result.hits.map((hit) => (
            <li key={`${hit.call_id}-${hit.ts}-${hit.role}`} className="hit-row">
              <p className="hit-meta">
                <span>{hit.alias}</span> · <span>{hit.call_sid}</span> · <span>{hit.role}</span> ·{' '}
                <span>{hit.ts}</span>
              </p>
              <p className="transcript-text">{hit.text_masked}</p>
              <button
                type="button"
                className="secondary"
                aria-label={`Open call ${hit.alias} from search result`}
                onClick={() => onOpen(hit.call_id)}
              >
                Open call
              </button>
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}
