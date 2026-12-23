import { useState } from 'react';
import type { FormEvent } from 'react';
import type { CallFilterValues } from '../../callsApi';

const MODES = [
  '',
  'normal',
  'anonymous',
  'interview',
  'family',
  'friend',
  'girlfriend',
  'other',
  'spam',
];

const FEEDBACK_OPTIONS = [
  { value: '', label: 'Any feedback' },
  { value: 'up', label: 'Up' },
  { value: 'down', label: 'Down' },
  { value: 'none', label: 'Unrated' },
];

interface CallsFiltersProps {
  onApply: (filters: CallFilterValues) => void;
}

export function CallsFilters({ onApply }: CallsFiltersProps): React.JSX.Element {
  const [mode, setMode] = useState('');
  const [feedback, setFeedback] = useState('');
  const [from, setFrom] = useState('');
  const [to, setTo] = useState('');

  const onSubmit = (event: FormEvent<HTMLFormElement>): void => {
    event.preventDefault();
    onApply({ mode, feedback, from, to });
  };
  const onReset = (): void => {
    setMode('');
    setFeedback('');
    setFrom('');
    setTo('');
    onApply({ mode: '', feedback: '', from: '', to: '' });
  };

  return (
    <form className="call-filters card" aria-label="Filter calls" onSubmit={onSubmit}>
      <div className="field">
        <label htmlFor="filter-mode">Mode</label>
        <select id="filter-mode" value={mode} onChange={(event) => setMode(event.target.value)}>
          {MODES.map((value) => (
            <option key={value} value={value}>
              {value === '' ? 'Any mode' : value}
            </option>
          ))}
        </select>
      </div>
      <div className="field">
        <label htmlFor="filter-feedback">Feedback</label>
        <select
          id="filter-feedback"
          value={feedback}
          onChange={(event) => setFeedback(event.target.value)}
        >
          {FEEDBACK_OPTIONS.map((option) => (
            <option key={option.value} value={option.value}>
              {option.label}
            </option>
          ))}
        </select>
      </div>
      <div className="field">
        <label htmlFor="filter-from">From</label>
        <input
          id="filter-from"
          type="date"
          value={from}
          onChange={(event) => setFrom(event.target.value)}
        />
      </div>
      <div className="field">
        <label htmlFor="filter-to">To</label>
        <input
          id="filter-to"
          type="date"
          value={to}
          onChange={(event) => setTo(event.target.value)}
        />
      </div>
      <div className="call-filter-actions">
        <button type="submit">Apply filters</button>
        <button type="button" className="secondary" onClick={onReset}>
          Reset
        </button>
      </div>
    </form>
  );
}
