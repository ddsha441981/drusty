import { useState } from 'react';
import type { FormEvent } from 'react';
import { login } from '../api';

const MESSAGES = {
  invalid: 'Invalid password. Check the admin password and try again.',
  rate_limited: 'Too many attempts. Wait a minute before trying again.',
  error: 'Sign-in failed. Check that the server is reachable.',
} as const;

export function LoginPage({ onSuccess }: { onSuccess: () => void }): React.JSX.Element {
  const [password, setPassword] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const onSubmit = async (event: FormEvent<HTMLFormElement>): Promise<void> => {
    event.preventDefault();
    if (busy) {
      return;
    }
    setBusy(true);
    setError(null);
    const result = await login(password);
    setBusy(false);
    if (result.ok) {
      setPassword('');
      onSuccess();
    } else {
      setError(MESSAGES[result.reason]);
    }
  };

  return (
    <main id="main" className="login-shell">
      <section className="login-card" aria-labelledby="login-title">
        <p className="brand">drusty</p>
        <h1 id="login-title">Sign in</h1>
        <p className="muted">Admin panel — single-user access.</p>
        <form onSubmit={(event) => void onSubmit(event)} noValidate>
          <label htmlFor="admin-password">Admin password</label>
          <input
            id="admin-password"
            name="password"
            type="password"
            autoComplete="current-password"
            required
            value={password}
            aria-describedby={error === null ? undefined : 'login-error'}
            onChange={(event) => setPassword(event.target.value)}
          />
          {error !== null && (
            <p id="login-error" role="alert" className="error">
              {error}
            </p>
          )}
          <button type="submit" disabled={busy}>
            {busy ? 'Signing in…' : 'Sign in'}
          </button>
        </form>
      </section>
    </main>
  );
}
