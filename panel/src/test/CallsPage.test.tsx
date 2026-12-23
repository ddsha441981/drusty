import { render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { CallsPage } from '../pages/CallsPage';
import { installCallsFake, manyCalls } from './callsFake';
import type { CallsFake } from './callsFake';

afterEach(() => {
  vi.unstubAllGlobals();
});

function lastUrl(fake: CallsFake): string {
  const request = fake.requests.at(-1);
  if (request === undefined) throw new Error('no request recorded');
  return request.url;
}

function callRows(): HTMLElement[] {
  const table = screen.getByRole('table', { name: 'Call history' });
  return within(table).getAllByRole('row').slice(1);
}

describe('Calls page', () => {
  it('lists calls newest first and shows a detail panel with masked transcript', async () => {
    const user = userEvent.setup();
    const fake = installCallsFake();
    render(<CallsPage />);
    await screen.findByRole('heading', { name: 'Calls' });
    await screen.findByRole('table', { name: 'Call history' });

    const rows = callRows();
    expect(rows).toHaveLength(3);
    expect(rows[0]?.textContent).toContain('CALLER-C');
    expect(rows[0]?.textContent).toContain('Recruiter confirmed the interview slot.');
    expect(rows[1]?.textContent).toContain('CALLER-B');
    expect(rows[2]?.textContent).toContain('CALLER-A');
    expect(screen.getByText('Showing 1–3 of 3')).toBeInTheDocument();
    expect(lastUrl(fake)).toContain('limit=20');
    expect(lastUrl(fake)).toContain('offset=0');

    await user.click(screen.getByRole('button', { name: 'View call CALLER-A' }));
    const detail = await screen.findByRole('article', { name: 'Call detail' });
    expect(within(detail).getByText('Job interview follow-up')).toBeInTheDocument();
    expect(within(detail).getByText('Call back HR')).toBeInTheDocument();
    expect(within(detail).getByText('Share slot')).toBeInTheDocument();
    expect(within(detail).getByText(/Up · prompt version/)).toBeInTheDocument();
    expect(within(detail).getByText('prompt-v1-11111111')).toBeInTheDocument();
    expect(
      within(detail).getByText('I wanted to check the payment status for the invoice.'),
    ).toBeInTheDocument();
    // G8: transcript display is text_masked only, never a raw number.
    expect(detail.textContent).toContain('98xxxx3210');
    expect(document.body.textContent).not.toContain('9876543210');
  });

  it('applies filters to the query string and resets them', async () => {
    const user = userEvent.setup();
    const fake = installCallsFake();
    render(<CallsPage />);
    await screen.findByRole('table', { name: 'Call history' });

    await user.selectOptions(screen.getByLabelText('Mode'), 'interview');
    await user.selectOptions(screen.getByLabelText('Feedback'), 'up');
    await user.type(screen.getByLabelText('From'), '2026-12-19');
    await user.type(screen.getByLabelText('To'), '2026-12-21');
    await user.click(screen.getByRole('button', { name: 'Apply filters' }));

    await vi.waitFor(() => {
      expect(lastUrl(fake)).toContain('mode=interview');
    });
    const url = lastUrl(fake);
    expect(url).toContain('feedback=up');
    expect(url).toContain('from=2026-12-19');
    expect(url).toContain('to=2026-12-21');
    expect(url).toContain('offset=0');
    await vi.waitFor(() => {
      expect(callRows()).toHaveLength(1);
    });
    expect(callRows()[0]?.textContent).toContain('CALLER-A');

    await user.selectOptions(screen.getByLabelText('Feedback'), 'none');
    await user.click(screen.getByRole('button', { name: 'Reset' }));
    await vi.waitFor(() => {
      expect(callRows()).toHaveLength(3);
    });
    expect(lastUrl(fake)).not.toContain('mode=');
    expect(lastUrl(fake)).not.toContain('feedback=');
    expect(lastUrl(fake)).not.toContain('from=');
  });

  it('pages through results with previous and next', async () => {
    const user = userEvent.setup();
    const fake = installCallsFake({ calls: manyCalls(25) });
    render(<CallsPage />);
    await screen.findByRole('table', { name: 'Call history' });
    expect(callRows()).toHaveLength(20);
    expect(screen.getByText('Showing 1–20 of 25')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Previous' })).toBeDisabled();

    await user.click(screen.getByRole('button', { name: 'Next' }));
    await vi.waitFor(() => {
      expect(screen.getByText('Showing 21–25 of 25')).toBeInTheDocument();
    });
    expect(lastUrl(fake)).toContain('offset=20');
    expect(callRows()).toHaveLength(5);
    expect(screen.getByRole('button', { name: 'Next' })).toBeDisabled();

    await user.click(screen.getByRole('button', { name: 'Previous' }));
    await vi.waitFor(() => {
      expect(screen.getByText('Showing 1–20 of 25')).toBeInTheDocument();
    });
    expect(lastUrl(fake)).toContain('offset=0');
  });

  it('searches transcripts, opens a hit and shows empty and error states', async () => {
    const user = userEvent.setup();
    installCallsFake();
    render(<CallsPage />);
    await screen.findByRole('table', { name: 'Call history' });

    await user.type(screen.getByLabelText('Search phrase'), 'payment');
    await user.click(screen.getByRole('button', { name: 'Search' }));
    const results = await screen.findByRole('region', { name: 'Transcript search results' });
    expect(
      within(results).getByText('I wanted to check the payment status for the invoice.'),
    ).toBeInTheDocument();
    await user.click(
      within(results).getByRole('button', { name: 'Open call CALLER-A from search result' }),
    );
    const detail = await screen.findByRole('article', { name: 'Call detail' });
    expect(within(detail).getByText('CALLER-A')).toBeInTheDocument();

    const input = screen.getByLabelText('Search phrase');
    await user.clear(input);
    await user.type(input, 'zzzz-nothing');
    await user.click(screen.getByRole('button', { name: 'Search' }));
    await screen.findByText('No transcript lines matched “zzzz-nothing”.');

    await user.clear(input);
    await user.type(input, '9876543210');
    await user.click(screen.getByRole('button', { name: 'Search' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'query must not contain a phone number',
    );
    expect(screen.queryByRole('region', { name: 'Transcript search results' })).toBeNull();

    await user.clear(input);
    await user.click(screen.getByRole('button', { name: 'Search' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('Enter a search phrase.');
  });

  it('shows the empty list state when there are no calls', async () => {
    installCallsFake({ calls: [] });
    render(<CallsPage />);
    await screen.findByText('No calls found.');
    expect(screen.getByText('Showing 0–0 of 0')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Previous' })).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Next' })).toBeDisabled();
  });

  it('shows empty detail sections for calls without summary, actions, feedback or transcript', async () => {
    const user = userEvent.setup();
    installCallsFake();
    render(<CallsPage />);
    await screen.findByRole('table', { name: 'Call history' });

    await user.click(screen.getByRole('button', { name: 'View call CALLER-B' }));
    let detail = await screen.findByRole('article', { name: 'Call detail' });
    expect(within(detail).getByText('No summary yet.')).toBeInTheDocument();
    expect(within(detail).getByText('No action items.')).toBeInTheDocument();
    expect(within(detail).getByText('No transcript captured.')).toBeInTheDocument();
    expect(within(detail).getByText(/Down · prompt version/)).toBeInTheDocument();

    await user.click(screen.getByRole('button', { name: 'View call CALLER-C' }));
    await vi.waitFor(() => {
      expect(
        within(screen.getByRole('article', { name: 'Call detail' })).getByText('No feedback yet.'),
      ).toBeInTheDocument();
    });
    detail = screen.getByRole('article', { name: 'Call detail' });
    expect(within(detail).getByText('CALLER-C')).toBeInTheDocument();
  });

  it('shows a server error when the list fails to load', async () => {
    installCallsFake({ failList: true });
    render(<CallsPage />);
    expect(await screen.findByRole('alert')).toHaveTextContent('database unavailable');
    expect(screen.queryByRole('table', { name: 'Call history' })).toBeNull();
  });
});
