import { useCallback, useEffect, useState } from 'react';
import {
  getCall,
  listCalls,
  searchTranscripts,
  type CallDetail,
  type CallFilterValues,
  type CallList,
  type SearchResults,
} from '../callsApi';

const PAGE_LIMIT = 20;
const EMPTY_FILTERS: CallFilterValues = { mode: '', feedback: '', from: '', to: '' };

export interface CallsConsole {
  data: CallList | null;
  error: string | null;
  detail: CallDetail | null;
  detailError: string | null;
  search: SearchResults | null;
  searchError: string | null;
  searching: boolean;
  onApplyFilters: (values: CallFilterValues) => void;
  onPage: (offset: number) => void;
  onOpen: (callId: string) => void;
  onSearch: (query: string) => Promise<void>;
}

export function useCallsConsole(): CallsConsole {
  const [filters, setFilters] = useState<CallFilterValues>(EMPTY_FILTERS);
  const [offset, setOffset] = useState(0);
  const [data, setData] = useState<CallList | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [detail, setDetail] = useState<CallDetail | null>(null);
  const [detailError, setDetailError] = useState<string | null>(null);
  const [search, setSearch] = useState<SearchResults | null>(null);
  const [searchError, setSearchError] = useState<string | null>(null);
  const [searching, setSearching] = useState(false);

  useEffect(() => {
    let active = true;
    void listCalls({ ...filters, limit: PAGE_LIMIT, offset }).then((result) => {
      if (!active) return;
      if (result.ok) {
        setData(result.data);
        setError(null);
      } else {
        setError(result.message);
      }
    });
    return () => {
      active = false;
    };
  }, [filters, offset]);

  const onApplyFilters = useCallback((values: CallFilterValues): void => {
    setFilters(values);
    setOffset(0);
  }, []);

  const onPage = useCallback((next: number): void => {
    setOffset(next);
  }, []);

  const onOpen = useCallback((callId: string): void => {
    setDetailError(null);
    void getCall(callId).then((result) => {
      if (result.ok) {
        setDetail(result.data);
      } else {
        setDetailError(result.message);
      }
    });
  }, []);

  const onSearch = useCallback(async (query: string): Promise<void> => {
    const trimmed = query.trim();
    if (trimmed === '') {
      setSearch(null);
      setSearchError('Enter a search phrase.');
      return;
    }
    setSearching(true);
    setSearchError(null);
    const result = await searchTranscripts(trimmed);
    if (result.ok) {
      setSearch(result.data);
    } else {
      setSearch(null);
      setSearchError(result.message);
    }
    setSearching(false);
  }, []);

  return {
    data,
    error,
    detail,
    detailError,
    search,
    searchError,
    searching,
    onApplyFilters,
    onPage,
    onOpen,
    onSearch,
  };
}
