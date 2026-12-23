import { render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { ModesPage } from '../pages/ModesPage';
import { installModesFake } from './modesFake';
import type { WireRequest } from './modesFake';

afterEach(() => {
  vi.unstubAllGlobals();
});

function putRequests(requests: WireRequest[]): WireRequest[] {
  return requests.filter((request) => request.method === 'PUT');
}

function payloadOf(request: WireRequest | undefined): Record<string, unknown> {
  return JSON.parse(request?.body ?? '{}') as Record<string, unknown>;
}

async function selectInterview(user: ReturnType<typeof userEvent.setup>): Promise<void> {
  await user.click(await screen.findByRole('button', { name: /interview/ }));
  await screen.findByRole('heading', { name: 'interview', level: 2 });
}

describe('Modes page', () => {
  it('lists all eight modes and shows the selected mode with versioned feedback', async () => {
    const user = userEvent.setup();
    const fake = installModesFake();
    render(<ModesPage />);
    await screen.findByRole('heading', { name: 'Call modes' });
    const list = screen.getByRole('list');
    expect(within(list).getAllByRole('listitem')).toHaveLength(8);
    expect(within(list).getByRole('button', { name: /spam/ })).toBeInTheDocument();

    await selectInterview(user);
    const promptBox = screen.getByLabelText('System prompt');
    expect(promptBox).toHaveValue('You are drusty in Interview mode. Speak formal English.');
    expect(screen.getByLabelText('Voice')).toHaveValue('english-formal');
    expect(screen.getByLabelText('Language mix')).toHaveValue('english');
    const version = fake.modes.find((mode) => mode.name === 'interview')?.prompt_version ?? '';
    expect(version).not.toBe('');
    expect(screen.getByText(version)).toBeInTheDocument();
    // Feedback stub only counts the current prompt version bucket.
    expect(
      screen.getByText('Feedback for this version: up 3 · down 1 · total 4.'),
    ).toBeInTheDocument();
    expect(screen.queryByText(/up 9/)).toBeNull();
  });

  it('saves an edited prompt and updates the prompt version and feedback stub', async () => {
    const user = userEvent.setup();
    const fake = installModesFake();
    render(<ModesPage />);
    await selectInterview(user);
    const before = fake.modes.find((mode) => mode.name === 'interview')?.prompt_version ?? '';

    const promptBox = screen.getByLabelText('System prompt');
    await user.clear(promptBox);
    await user.type(promptBox, 'Updated interview prompt v2');
    await user.click(screen.getByRole('button', { name: 'Save mode' }));

    expect(await screen.findByText(/Saved mode interview \(prompt version /)).toBeInTheDocument();
    const puts = putRequests(fake.requests);
    expect(puts).toHaveLength(1);
    expect(puts[0]?.url).toBe('/modes/interview');
    const payload = payloadOf(puts[0]);
    expect(payload.system_prompt).toBe('Updated interview prompt v2');
    expect(payload.persona_name).toBe('drusty');
    expect(payload.voice).toBe('english-formal');
    expect(payload.rate).toBe(1);
    expect(payload.language_mix).toBe('english');
    expect(payload.policy).toEqual({
      detail_sharing: 'availability_only',
      transfer: 'owner_approval',
      take_message: true,
      schedule_callback: true,
      caller_memory_depth: 2,
    });

    const after = fake.modes.find((mode) => mode.name === 'interview')?.prompt_version ?? '';
    expect(after).not.toBe(before);
    expect(screen.getByText(after)).toBeInTheDocument();
    expect(screen.getByText('No feedback yet for this version.')).toBeInTheDocument();
  });

  it('validates the editor and announces errors with aria before any request', async () => {
    const user = userEvent.setup();
    const fake = installModesFake();
    render(<ModesPage />);
    await selectInterview(user);

    await user.clear(screen.getByLabelText('System prompt'));
    await user.clear(screen.getByLabelText('Rate'));
    await user.type(screen.getByLabelText('Rate'), '3');
    await user.clear(screen.getByLabelText('Caller memory depth'));
    await user.type(screen.getByLabelText('Caller memory depth'), '9');
    await user.click(screen.getByRole('button', { name: 'Save mode' }));

    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Please fix the highlighted fields.',
    );
    const promptBox = screen.getByLabelText('System prompt');
    expect(promptBox).toHaveAttribute('aria-invalid', 'true');
    expect(promptBox).toHaveAttribute('aria-describedby', 'mode-prompt-hint mode-prompt-error');
    const promptError = document.getElementById('mode-prompt-error');
    expect(promptError).toHaveTextContent('System prompt is required.');
    const rate = screen.getByLabelText('Rate');
    expect(rate).toHaveAttribute('aria-invalid', 'true');
    expect(screen.getByText('Rate must be a number from 0.5 to 2.0.')).toBeInTheDocument();
    expect(
      screen.getByText('Caller memory depth must be a whole number from 0 to 5.'),
    ).toBeInTheDocument();
    expect(putRequests(fake.requests)).toHaveLength(0);
  });

  it('toggles a mode disabled and back enabled', async () => {
    const user = userEvent.setup();
    const fake = installModesFake();
    render(<ModesPage />);
    const toggle = await screen.findByRole('checkbox', { name: 'Enable spam mode' });
    expect(toggle).toBeChecked();

    await user.click(toggle);
    expect(await screen.findByText('Disabled mode spam.')).toBeInTheDocument();
    expect(toggle).not.toBeChecked();
    expect(screen.getByText('Disabled')).toBeInTheDocument();
    expect(fake.requests.some((r) => r.method === 'PUT' && r.url === '/modes/spam')).toBe(true);
    expect(payloadOf(putRequests(fake.requests)[0])).toEqual({ enabled: false });

    await user.click(toggle);
    expect(await screen.findByText('Enabled mode spam.')).toBeInTheDocument();
    expect(toggle).toBeChecked();
    expect(screen.queryByText('Disabled')).toBeNull();
    expect(payloadOf(putRequests(fake.requests)[1])).toEqual({ enabled: true });
  });

  it('renders modes that start disabled from the API', async () => {
    installModesFake({ disabled: ['spam'] });
    render(<ModesPage />);
    const toggle = await screen.findByRole('checkbox', { name: 'Enable spam mode' });
    expect(toggle).not.toBeChecked();
    expect(screen.getByText('Disabled')).toBeInTheDocument();
  });

  it('saves voice, persona and policy edits in one update', async () => {
    const user = userEvent.setup();
    const fake = installModesFake();
    render(<ModesPage />);
    await user.click(await screen.findByRole('button', { name: /normal/ }));
    await screen.findByRole('heading', { name: 'normal', level: 2 });

    await user.clear(screen.getByLabelText('Persona name'));
    await user.type(screen.getByLabelText('Persona name'), 'Ava');
    await user.clear(screen.getByLabelText('Voice'));
    await user.type(screen.getByLabelText('Voice'), 'hinglish-warm');
    await user.clear(screen.getByLabelText('Rate'));
    await user.type(screen.getByLabelText('Rate'), '1.5');
    await user.selectOptions(screen.getByLabelText('Language mix'), 'hindi');
    await user.selectOptions(screen.getByLabelText('Detail sharing'), 'full');
    await user.selectOptions(screen.getByLabelText('Transfer'), 'never');
    await user.click(screen.getByLabelText('Take a message'));
    await user.click(screen.getByLabelText('Offer callback slot'));
    await user.clear(screen.getByLabelText('Caller memory depth'));
    await user.type(screen.getByLabelText('Caller memory depth'), '4');
    const card = screen.getByLabelText('Context card');
    await user.clear(card);
    await user.type(card, 'New card text');
    await user.click(screen.getByRole('button', { name: 'Save mode' }));

    expect(await screen.findByText(/Saved mode normal/)).toBeInTheDocument();
    const payload = payloadOf(putRequests(fake.requests)[0]);
    expect(payload.persona_name).toBe('Ava');
    expect(payload.voice).toBe('hinglish-warm');
    expect(payload.rate).toBe(1.5);
    expect(payload.language_mix).toBe('hindi');
    expect(payload.policy).toEqual({
      detail_sharing: 'full',
      transfer: 'never',
      take_message: false,
      schedule_callback: false,
      caller_memory_depth: 4,
    });
    expect(payload.context_card).toBe('New card text');
  });

  it('surfaces a server validation error on save', async () => {
    const user = userEvent.setup();
    installModesFake({ failNext: { status: 400, error: 'mode field is too long: system_prompt' } });
    render(<ModesPage />);
    await selectInterview(user);
    await user.click(screen.getByRole('button', { name: 'Save mode' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'mode field is too long: system_prompt',
    );
  });
});
