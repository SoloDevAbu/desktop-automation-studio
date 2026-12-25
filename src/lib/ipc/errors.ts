import type { ErrorCode, ValidationIssue } from '../../bindings/index.ts';

/** `unknown` covers rejections that are not a `CommandError` (Tauri's own plain-string errors). */
export type IpcErrorCode = ErrorCode | 'unknown';

/** What every backend call rejects with. `message` is safe to show to the user. */
export class IpcError extends Error {
  readonly code: IpcErrorCode;
  readonly issues: ValidationIssue[];

  constructor(code: IpcErrorCode, message: string, issues: ValidationIssue[] = []) {
    super(message);
    this.name = 'IpcError';
    this.code = code;
    this.issues = issues;
  }
}

const CODES: readonly string[] = ['not_found', 'invalid', 'validation', 'storage'];

/** Normalises whatever `invoke` rejected with. */
export function toIpcError(error: unknown): IpcError {
  if (error instanceof IpcError) return error;
  if (typeof error === 'string') return new IpcError('unknown', error);
  if (typeof error === 'object' && error !== null) {
    const { code, message, issues } = error as Record<string, unknown>;
    if (typeof message === 'string') {
      return new IpcError(
        typeof code === 'string' && CODES.includes(code) ? (code as ErrorCode) : 'unknown',
        message,
        Array.isArray(issues) ? (issues as ValidationIssue[]) : [],
      );
    }
  }
  return new IpcError('unknown', 'Something went wrong.');
}

export function errorMessage(error: unknown): string {
  return toIpcError(error).message;
}
