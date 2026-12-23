import { useCallsConsole } from '../calls/useCallsConsole';
import { CallDetailPanel } from '../components/calls/CallDetailPanel';
import { CallsFilters } from '../components/calls/CallsFilters';
import { CallsPager } from '../components/calls/CallsPager';
import { CallsTable } from '../components/calls/CallsTable';
import { TranscriptSearch } from '../components/calls/TranscriptSearch';

export function CallsPage(): React.JSX.Element {
  const calls = useCallsConsole();
  return (
    <section aria-labelledby="calls-title">
      <h1 id="calls-title">Calls</h1>
      <p className="muted">
        Call history with masked transcripts. Phone numbers are scrubbed before display.
      </p>
      {calls.error !== null && (
        <p role="alert" className="error">
          {calls.error}
        </p>
      )}
      <CallsFilters onApply={calls.onApplyFilters} />
      <TranscriptSearch
        searching={calls.searching}
        error={calls.searchError}
        result={calls.search}
        onSearch={calls.onSearch}
        onOpen={calls.onOpen}
      />
      <div className="calls-layout">
        <div className="calls-list-pane">
          {calls.data === null ? (
            calls.error === null ? (
              <p>Loading…</p>
            ) : null
          ) : (
            <>
              <CallsTable data={calls.data} onOpen={calls.onOpen} />
              <CallsPager data={calls.data} onPage={calls.onPage} />
            </>
          )}
        </div>
        <div className="calls-detail-pane">
          {calls.detailError !== null && (
            <p role="alert" className="error">
              {calls.detailError}
            </p>
          )}
          {calls.detail === null ? (
            <p className="muted">Select a call to view its summary and transcript.</p>
          ) : (
            <CallDetailPanel detail={calls.detail} />
          )}
        </div>
      </div>
    </section>
  );
}
