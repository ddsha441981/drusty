/** Thin typed client for admin-api auth endpoints (single-user panel). */

export type LoginResult =
  { ok: true } | { ok: false; reason: 'invalid' | 'rate_limited' | 'error' };

export async function fetchSession(): Promise<boolean> {
  try {
    const response = await fetch('/auth/session', { credentials: 'same-origin' });
    return response.ok;
  } catch {
    return false;
  }
}

export async function login(password: string): Promise<LoginResult> {
  try {
    const response = await fetch('/auth/login', {
      method: 'POST',
      credentials: 'same-origin',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ password }),
    });
    if (response.ok) {
      return { ok: true };
    }
    if (response.status === 429) {
      return { ok: false, reason: 'rate_limited' };
    }
    if (response.status === 400 || response.status === 401) {
      return { ok: false, reason: 'invalid' };
    }
    return { ok: false, reason: 'error' };
  } catch {
    return { ok: false, reason: 'error' };
  }
}

export async function logout(): Promise<void> {
  try {
    await fetch('/auth/logout', { method: 'POST', credentials: 'same-origin' });
  } catch {
    // Best effort: the client still drops its local auth state.
  }
}

/** Owner actions on a live call (T-048 endpoints). */
export type CallAction = 'accept' | 'take-message' | 'decline';

export type CallActionResult =
  | { ok: true; action: CallAction; status: 'applied' | 'duplicate'; state: string }
  | { ok: false; reason: 'conflict' | 'not_found' | 'unauthorized' | 'error'; message: string };

function recordField(value: unknown, key: string): unknown {
  if (typeof value === 'object' && value !== null && key in value) {
    return (value as Record<string, unknown>)[key];
  }
  return undefined;
}

export async function sendCallAction(
  callId: string,
  action: CallAction,
): Promise<CallActionResult> {
  try {
    const response = await fetch(`/calls/${encodeURIComponent(callId)}/${action}`, {
      method: 'POST',
      credentials: 'same-origin',
    });
    if (response.ok) {
      const body: unknown = await response.json();
      const status = recordField(body, 'status');
      const state = recordField(body, 'state');
      return {
        ok: true,
        action,
        status: status === 'duplicate' ? 'duplicate' : 'applied',
        state: typeof state === 'string' ? state : '',
      };
    }
    if (response.status === 401) {
      return { ok: false, reason: 'unauthorized', message: 'Session expired. Sign in again.' };
    }
    if (response.status === 404) {
      return { ok: false, reason: 'not_found', message: 'Call not found.' };
    }
    if (response.status === 409) {
      return {
        ok: false,
        reason: 'conflict',
        message: 'Action not allowed for the current call state.',
      };
    }
    return { ok: false, reason: 'error', message: 'Action failed. Try again.' };
  } catch {
    return { ok: false, reason: 'error', message: 'Action failed. Check the connection.' };
  }
}
