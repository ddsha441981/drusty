import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { ProvidersPage } from '../pages/ProvidersPage';
import { installProvidersFake } from './providersFake';

afterEach(() => {
  vi.unstubAllGlobals();
});

function cardFor(name: string): HTMLElement {
  const heading = screen.getByRole('heading', { name, level: 3 });
  const card = heading.closest('article');
  if (card === null) throw new Error(`card not found for ${name}`);
  return card;
}

function routeRows(task: string): HTMLElement[] {
  const list = screen.getByRole('list', { name: task });
  return within(list).getAllByRole('listitem');
}

describe('Providers page', () => {
  it('lists providers with masked keys and per-key health', async () => {
    const fake = installProvidersFake();
    render(<ProvidersPage />);
    expect(
      await screen.findByRole('heading', { name: 'openrouter', level: 3 }),
    ).toBeInTheDocument();
    const card = cardFor('openrouter');
    expect(within(card).getByText('****1234')).toBeInTheDocument();
    expect(within(card).getByText('https://openrouter.ai/api/v1')).toBeInTheDocument();
    expect(within(card).getByText('unknown')).toBeInTheDocument();

    const table = screen.getByRole('table', { name: 'Key health' });
    expect(within(table).getByText('openrouter')).toBeInTheDocument();
    expect(within(table).getByText('****1234')).toBeInTheDocument();
    expect(within(table).getByText('3')).toBeInTheDocument();
    expect(within(table).getByText('1')).toBeInTheDocument();
    expect(within(table).getByText('2026-12-23T12:05:00Z')).toBeInTheDocument();

    const gets = fake.requests.filter((request) => request.method === 'GET').map((r) => r.url);
    expect(gets).toEqual(expect.arrayContaining(['/providers', '/keys/health', '/routes']));
  });

  it('adds a provider and never shows the secret again', async () => {
    const user = userEvent.setup();
    const fake = installProvidersFake();
    render(<ProvidersPage />);
    await screen.findByRole('heading', { name: 'openrouter', level: 3 });

    await user.type(screen.getByLabelText('Name'), 'local-llm');
    await user.type(screen.getByLabelText('Base URL'), 'http://localhost:9000/v1');
    await user.clear(screen.getByLabelText('Priority'));
    await user.type(screen.getByLabelText('Priority'), '50');
    await user.clear(screen.getByLabelText('Weight'));
    await user.type(screen.getByLabelText('Weight'), '2');
    await user.clear(screen.getByLabelText('Key label'));
    await user.type(screen.getByLabelText('Key label'), 'local');
    const typed = 'local-key-value-9999';
    await user.type(screen.getByLabelText('API secret'), typed);
    await user.click(screen.getByRole('button', { name: 'Add provider' }));

    expect(await screen.findByText('Added provider local-llm.')).toBeInTheDocument();
    const card = cardFor('local-llm');
    expect(within(card).getByText('****9999')).toBeInTheDocument();
    expect(within(card).getByText('local')).toBeInTheDocument();

    // Masked contract: the secret is submitted once, never echoed or rendered.
    const posts = fake.requests.filter((request) => request.method === 'POST');
    expect(posts).toHaveLength(1);
    expect(posts[0]?.body).toContain(typed);
    for (const response of fake.responses) {
      expect(response).not.toContain(typed);
    }
    expect(document.body.innerHTML).not.toContain(typed);
    expect(screen.queryByDisplayValue(typed)).toBeNull();
  });

  it('validates the add form before sending a request', async () => {
    const user = userEvent.setup();
    const fake = installProvidersFake();
    render(<ProvidersPage />);
    await screen.findByRole('heading', { name: 'openrouter', level: 3 });

    await user.click(screen.getByRole('button', { name: 'Add provider' }));
    expect(await screen.findByText('Name is required.')).toBeInTheDocument();
    expect(screen.getByText('Base URL must start with http:// or https://.')).toBeInTheDocument();
    expect(fake.requests.filter((request) => request.method === 'POST')).toHaveLength(0);

    await user.type(screen.getByLabelText('Name'), 'bad-priority');
    await user.type(screen.getByLabelText('Base URL'), 'https://bad.test/v1');
    await user.clear(screen.getByLabelText('Priority'));
    await user.type(screen.getByLabelText('Priority'), '99999');
    await user.click(screen.getByRole('button', { name: 'Add provider' }));
    expect(
      await screen.findByText('Priority must be a whole number from 0 to 10000.'),
    ).toBeInTheDocument();
    expect(fake.requests.filter((request) => request.method === 'POST')).toHaveLength(0);
  });

  it('runs a ping and shows the inline result', async () => {
    const user = userEvent.setup();
    const fake = installProvidersFake();
    render(<ProvidersPage />);
    await screen.findByRole('heading', { name: 'openrouter', level: 3 });

    const card = cardFor('openrouter');
    await user.click(within(card).getByRole('button', { name: 'Test connection' }));
    expect(
      await within(card).findByText('Healthy · HTTP 200 · 42 ms · models probe ok'),
    ).toBeInTheDocument();
    expect(fake.requests.some((request) => request.url === '/providers/p-1/ping')).toBe(true);

    fake.pingResponse = {
      ok: false,
      http_status: 503,
      latency_ms: 7,
      detail: 'provider returned error status',
    };
    await user.click(within(card).getByRole('button', { name: 'Test connection' }));
    expect(
      await within(card).findByText('Unhealthy · HTTP 503 · 7 ms · provider returned error status'),
    ).toBeInTheDocument();
  });

  it('rotates a key, disables old keys and keeps the secret out of the DOM', async () => {
    const user = userEvent.setup();
    const fake = installProvidersFake();
    render(<ProvidersPage />);
    await screen.findByRole('heading', { name: 'openrouter', level: 3 });

    const card = cardFor('openrouter');
    await user.click(within(card).getByRole('button', { name: 'Rotate key' }));
    const typed = 'rotated-value-5678';
    await user.type(within(card).getByLabelText('New secret for openrouter'), typed);
    await user.click(within(card).getByRole('button', { name: 'Rotate key' }));

    expect(await screen.findByText('Rotated key for openrouter: ****5678.')).toBeInTheDocument();
    expect(within(card).getByText('****5678')).toBeInTheDocument();
    expect(within(card).getByText('****1234')).toBeInTheDocument();
    expect(within(card).getAllByText('disabled').length).toBeGreaterThan(0);

    for (const response of fake.responses) {
      expect(response).not.toContain(typed);
    }
    expect(document.body.innerHTML).not.toContain(typed);
    expect(screen.queryByDisplayValue(typed)).toBeNull();

    const table = screen.getByRole('table', { name: 'Key health' });
    expect(within(table).getByText('****5678')).toBeInTheDocument();
  });

  it('disables, edits and re-enables a provider', async () => {
    const user = userEvent.setup();
    const fake = installProvidersFake();
    render(<ProvidersPage />);
    await screen.findByRole('heading', { name: 'ollama', level: 3 });

    let card = cardFor('ollama');
    await user.click(within(card).getByRole('button', { name: 'Disable' }));
    expect(await screen.findByText('Disabled provider ollama.')).toBeInTheDocument();
    card = cardFor('ollama');
    expect(within(card).getByText('disabled')).toBeInTheDocument();

    await user.click(within(card).getByRole('button', { name: 'Edit' }));
    const form = within(card).getByRole('form', { name: 'Edit ollama' });
    const nameInput = within(form).getByLabelText('Name');
    await user.clear(nameInput);
    await user.type(nameInput, 'ollama-local');
    const weightInput = within(form).getByLabelText('Weight');
    await user.clear(weightInput);
    await user.type(weightInput, '4');
    await user.click(within(form).getByRole('button', { name: 'Save changes' }));

    expect(await screen.findByText('Updated provider ollama-local.')).toBeInTheDocument();
    card = cardFor('ollama-local');
    expect(within(card).getByText('4')).toBeInTheDocument();

    await user.click(within(card).getByRole('button', { name: 'Enable' }));
    await waitFor(() => {
      expect(within(cardFor('ollama-local')).getByText('enabled')).toBeInTheDocument();
    });
    expect(fake.providers.find((provider) => provider.id === 'p-2')?.enabled).toBe(true);
  });

  it('reorders route priority with buttons and drag-drop', async () => {
    const user = userEvent.setup();
    const fake = installProvidersFake();
    render(<ProvidersPage />);
    await screen.findByRole('heading', { name: 'openrouter', level: 3 });

    let rows = routeRows('brain');
    expect(rows[0]?.textContent).toContain('openrouter');
    expect(rows[1]?.textContent).toContain('ollama');

    await user.click(screen.getByRole('button', { name: 'Move ollama up in brain' }));
    expect(await screen.findByText('Saved brain priority order.')).toBeInTheDocument();
    await waitFor(() => {
      expect(routeRows('brain')[0]?.textContent).toContain('ollama');
    });
    const firstPut = fake.requests.filter((request) => request.method === 'PUT');
    expect(firstPut).toHaveLength(1);
    expect(firstPut[0]?.url).toBe('/routes/brain/order');
    expect(firstPut[0]?.body).toBe(JSON.stringify({ route_ids: ['r-2', 'r-1'] }));

    rows = routeRows('brain');
    const openrouterRow = rows.find((row) => row.textContent?.includes('openrouter'));
    const ollamaRow = rows.find((row) => row.textContent?.includes('ollama'));
    if (openrouterRow === undefined || ollamaRow === undefined) {
      throw new Error('brain route rows missing');
    }
    fireEvent.dragStart(openrouterRow);
    fireEvent.dragOver(ollamaRow);
    fireEvent.drop(ollamaRow);

    await waitFor(() => {
      const puts = fake.requests.filter((request) => request.method === 'PUT');
      expect(puts).toHaveLength(2);
      expect(puts[1]?.body).toBe(JSON.stringify({ route_ids: ['r-1', 'r-2'] }));
    });
    await waitFor(() => {
      expect(routeRows('brain')[0]?.textContent).toContain('openrouter');
    });
    // Persisted in the fake backend: openrouter's priority is now 1.
    expect(fake.providers.find((provider) => provider.id === 'p-1')?.priority).toBe(1);
  });
});
