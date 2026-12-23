import { useState } from 'react';
import type { FormEvent } from 'react';
import type { SearchResults } from '../../callsApi';
import { SearchResultsList } from './SearchResultsList';

interface TranscriptSearchProps {
  searching: boolean;
  error: string | null;
  result: SearchResults | null;
  onSearch: (query: string) => Promise<void>;
  onOpen: (callId: string) => void;
}

export function TranscriptSearch({
  searching,
  error,
  result,
  onSearch,
  onOpen,
}: TranscriptSearchProps): React.JSX.Element {
  const [query, setQuery] = useState('');
  const onSubmit = (event: FormEvent<HTMLFormElement>): void => {
    event.preventDefault();
    void onSearch(query);
  };
  return (
    <section className="call-search card" aria-labelledby="call-search-title">
      <h2 id="call-search-title">Search transcripts</h2>
      <form className="call-search-form" onSubmit={onSubmit} role="search">
        <div className="field">
          <label htmlFor="transcript-search">Search phrase</label>
          <input
            id="transcript-search"
            type="search"
            value={query}
            onChange={(event) => setQuery(event.target.value)}
          />
        </div>
        <button type="submit" disabled={searching}>
          {searching ? 'Searching…' : 'Search'}
        </button>
      </form>
      {error !== null && (
        <p role="alert" className="error">
          {error}
        </p>
      )}
      {result !== null && <SearchResultsList result={result} onOpen={onOpen} />}
    </section>
  );
}
