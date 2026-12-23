import type { ProviderInput, ProviderUpdate } from '../../providersApi';

/** Parses a numeric form field; blank input becomes NaN so validation rejects it. */
export function parseNumber(text: string): number {
  return text.trim() === '' ? Number.NaN : Number(text);
}

export interface FieldErrors {
  name?: string;
  base_url?: string;
  kind?: string;
  priority?: string;
  weight?: string;
  label?: string;
  secret?: string;
}

function nameError(name: string): string | undefined {
  const trimmed = name.trim();
  if (trimmed === '') return 'Name is required.';
  if (trimmed.length > 100) return 'Name is too long.';
  return undefined;
}

function baseUrlError(baseUrl: string): string | undefined {
  const trimmed = baseUrl.trim();
  if (!(trimmed.startsWith('http://') || trimmed.startsWith('https://'))) {
    return 'Base URL must start with http:// or https://.';
  }
  if (trimmed.length > 500) return 'Base URL is too long.';
  return undefined;
}

function kindError(kind: string): string | undefined {
  const trimmed = kind.trim();
  if (trimmed === '') return 'Kind is required.';
  if (trimmed.length > 50) return 'Kind is too long.';
  return undefined;
}

function priorityError(priority: number): string | undefined {
  if (!Number.isInteger(priority) || priority < 0 || priority > 10000) {
    return 'Priority must be a whole number from 0 to 10000.';
  }
  return undefined;
}

function weightError(weight: number): string | undefined {
  if (!Number.isInteger(weight) || weight < 1 || weight > 1000) {
    return 'Weight must be a whole number from 1 to 1000.';
  }
  return undefined;
}

function labelError(label: string): string | undefined {
  const trimmed = label.trim();
  if (trimmed === '') return 'Label is required.';
  if (trimmed.length > 100) return 'Label is too long.';
  return undefined;
}

function setIfError(errors: FieldErrors, key: keyof FieldErrors, message: string | undefined) {
  if (message !== undefined) {
    errors[key] = message;
  }
}

export function validateProviderInput(input: ProviderInput): FieldErrors {
  const errors: FieldErrors = {};
  setIfError(errors, 'name', nameError(input.name));
  setIfError(errors, 'base_url', baseUrlError(input.base_url));
  setIfError(errors, 'kind', kindError(input.kind));
  setIfError(errors, 'priority', priorityError(input.priority));
  setIfError(errors, 'weight', weightError(input.weight));
  setIfError(errors, 'label', labelError(input.label));
  if (input.secret !== undefined && input.secret.trim().length > 4096) {
    errors.secret = 'Secret is too long.';
  }
  return errors;
}

export function validateProviderUpdate(update: ProviderUpdate): FieldErrors {
  const errors: FieldErrors = {};
  if (update.name !== undefined) setIfError(errors, 'name', nameError(update.name));
  if (update.base_url !== undefined) setIfError(errors, 'base_url', baseUrlError(update.base_url));
  if (update.kind !== undefined) setIfError(errors, 'kind', kindError(update.kind));
  if (update.priority !== undefined) setIfError(errors, 'priority', priorityError(update.priority));
  if (update.weight !== undefined) setIfError(errors, 'weight', weightError(update.weight));
  return errors;
}

export function validateSecret(secret: string): string | undefined {
  const trimmed = secret.trim();
  if (trimmed === '') return 'Secret is required.';
  if (trimmed.length > 4096) return 'Secret is too long.';
  return undefined;
}
