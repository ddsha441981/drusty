/** Formatting helpers shared by Health page cards/events. */

export function formatMs(value: number): string {
  return `${Math.round(value)} ms`;
}

export function formatUsd(value: number): string {
  if (value !== 0 && Math.abs(value) < 0.01) {
    return `$${value.toFixed(4)}`;
  }
  return `$${value.toFixed(2)}`;
}

export function formatDurationMs(ms: number): string {
  if (ms < 1000) return `${Math.round(ms)} ms`;
  const seconds = Math.round(ms / 1000);
  if (seconds < 60) return `${seconds} s`;
  const minutes = Math.floor(seconds / 60);
  const rest = seconds % 60;
  return rest === 0 ? `${minutes} min` : `${minutes} min ${rest} s`;
}

export function formatAge(ageMs: number): string {
  if (ageMs < 1000) return 'just now';
  const seconds = Math.floor(ageMs / 1000);
  if (seconds < 60) return `${seconds}s ago`;
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return `${minutes}m ago`;
  const hours = Math.floor(minutes / 60);
  return `${hours}h ago`;
}

export function breakerStateLabel(state: string): string {
  switch (state) {
    case 'closed':
      return 'Closed';
    case 'open':
      return 'Open';
    case 'half_open':
      return 'Half-open';
    default:
      return state;
  }
}

export function breakerEventLabel(kind: string): string {
  switch (kind) {
    case 'opened':
      return 'Opened';
    case 'probe_started':
      return 'Probe started';
    case 'closed':
      return 'Closed';
    case 'reopened':
      return 'Reopened';
    default:
      return kind;
  }
}

export function watchdogEventLabel(kind: string): string {
  switch (kind) {
    case 'pass_through_entered':
      return 'Pass-through entered';
    case 'pass_through_recovered':
      return 'Pass-through recovered';
    default:
      return kind;
  }
}
