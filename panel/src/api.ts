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
