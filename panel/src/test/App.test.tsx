import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { App } from '../App';
import { AuthProvider } from '../auth';
import { installFetch } from './helpers';

function renderApp(): void {
  render(
    <AuthProvider>
      <App />
    </AuthProvider>,
  );
}

beforeEach(() => {
  window.history.replaceState({}, '', '/');
});

afterEach(() => {
  vi.unstubAllGlobals();
});

describe('single-user auth flow', () => {
  it('shows the login page when there is no session', async () => {
    installFetch({ authenticated: false });
    renderApp();
    expect(await screen.findByRole('heading', { name: 'Sign in' })).toBeInTheDocument();
    expect(screen.getByLabelText('Admin password')).toBeInTheDocument();
  });

  it('signs in with a valid password and navigates the shell', async () => {
    const user = userEvent.setup();
    installFetch({ authenticated: false, loginStatus: 200 });
    renderApp();
    await user.type(await screen.findByLabelText('Admin password'), 'correct-horse');
    await user.click(screen.getByRole('button', { name: 'Sign in' }));

    expect(await screen.findByRole('heading', { name: 'Overview' })).toBeInTheDocument();
    expect(screen.getByRole('navigation', { name: 'Main' })).toBeInTheDocument();

    await user.click(screen.getByRole('link', { name: 'Calls' }));
    expect(await screen.findByRole('heading', { name: 'Calls' })).toBeInTheDocument();

    await user.click(screen.getByRole('link', { name: 'Providers' }));
    expect(await screen.findByRole('heading', { name: 'Providers' })).toBeInTheDocument();

    await user.click(screen.getByRole('link', { name: 'Modes' }));
    expect(await screen.findByRole('heading', { name: 'Modes' })).toBeInTheDocument();
  });

  it('rejects a bad password with an alert', async () => {
    const user = userEvent.setup();
    installFetch({ authenticated: false, loginStatus: 401 });
    renderApp();
    await user.type(await screen.findByLabelText('Admin password'), 'wrong');
    await user.click(screen.getByRole('button', { name: 'Sign in' }));

    const alert = await screen.findByRole('alert');
    expect(alert).toHaveTextContent('Invalid password');
    expect(screen.getByRole('heading', { name: 'Sign in' })).toBeInTheDocument();
  });

  it('surfaces rate limiting after repeated bad passwords', async () => {
    const user = userEvent.setup();
    installFetch({ authenticated: false, loginStatus: 429 });
    renderApp();
    await user.type(await screen.findByLabelText('Admin password'), 'wrong');
    await user.click(screen.getByRole('button', { name: 'Sign in' }));

    const alert = await screen.findByRole('alert');
    expect(alert).toHaveTextContent('Too many attempts');
  });

  it('skips login when a session cookie is already valid', async () => {
    installFetch({ authenticated: true });
    renderApp();
    expect(await screen.findByRole('heading', { name: 'Overview' })).toBeInTheDocument();
  });

  it('signs out back to the login page', async () => {
    const user = userEvent.setup();
    installFetch({ authenticated: true });
    renderApp();
    await user.click(await screen.findByRole('button', { name: 'Sign out' }));
    expect(await screen.findByRole('heading', { name: 'Sign in' })).toBeInTheDocument();
  });

  it('renders a not-found page for unknown paths', async () => {
    window.history.replaceState({}, '', '/missing-page');
    installFetch({ authenticated: true });
    renderApp();
    expect(await screen.findByRole('heading', { name: 'Page not found' })).toBeInTheDocument();
  });
});
