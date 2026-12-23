import axe from 'axe-core';
import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { App } from '../App';
import { AuthProvider } from '../auth';
import { installFetch } from './helpers';

// jsdom has no layout/paint, so axe's color-contrast rule cannot evaluate;
// contrast is checked manually against the palette in styles.css (>= 4.5:1).
const AXE_OPTIONS: axe.RunOptions = {
  rules: { 'color-contrast': { enabled: false } },
};

async function criticalViolations(container: HTMLElement): Promise<string[]> {
  const results = await axe.run(container, AXE_OPTIONS);
  return results.violations
    .filter((violation) => violation.impact === 'critical')
    .map((violation) => `${violation.id}: ${violation.help}`);
}

beforeEach(() => {
  window.history.replaceState({}, '', '/');
});

afterEach(() => {
  vi.unstubAllGlobals();
});

describe('axe baseline', () => {
  it('login page has zero critical violations', async () => {
    installFetch({ authenticated: false });
    const { container } = render(
      <AuthProvider>
        <App />
      </AuthProvider>,
    );
    await screen.findByRole('heading', { name: 'Sign in' });
    expect(await criticalViolations(container)).toEqual([]);
  });

  it('authenticated shell has zero critical violations', async () => {
    installFetch({ authenticated: true });
    const { container } = render(
      <AuthProvider>
        <App />
      </AuthProvider>,
    );
    await screen.findByRole('heading', { name: 'Overview' });
    expect(await criticalViolations(container)).toEqual([]);
  });

  it('login error alert has zero critical violations', async () => {
    const user = userEvent.setup();
    installFetch({ authenticated: false, loginStatus: 401 });
    const { container } = render(
      <AuthProvider>
        <App />
      </AuthProvider>,
    );
    await user.type(await screen.findByLabelText('Admin password'), 'wrong');
    await user.click(screen.getByRole('button', { name: 'Sign in' }));
    await screen.findByRole('alert');
    expect(await criticalViolations(container)).toEqual([]);
  });
});
