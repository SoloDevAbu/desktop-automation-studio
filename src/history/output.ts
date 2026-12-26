import type { ExecutionStatus, JsonValue, NodeStatus } from '../bindings/index.ts';

export const STATUS_TONE: Record<ExecutionStatus | NodeStatus, string> = {
  pending: 'text-muted',
  running: 'text-info',
  success: 'text-ok',
  failed: 'text-danger',
  skipped: 'text-muted',
  cancelled: 'text-warn',
};

export const STATUS_LABEL: Record<ExecutionStatus | NodeStatus, string> = {
  pending: 'Pending',
  running: 'Running',
  success: 'Succeeded',
  failed: 'Failed',
  skipped: 'Skipped',
  cancelled: 'Cancelled',
};

export interface ShownOutput {
  text: string;
  /** Set when history kept only the beginning of a large output: its full size in bytes. */
  truncatedFrom: number | null;
}

/**
 * How to show a stored node output. Outputs above the history limit are stored as
 * `{ truncated: true, size, preview }` (see "Size limits" in `docs/IPC.md`).
 */
export function describeOutput(output: JsonValue): ShownOutput {
  if (typeof output === 'object' && output !== null && !Array.isArray(output)) {
    const { truncated, size, preview } = output;
    if (truncated === true && typeof size === 'number' && typeof preview === 'string') {
      return { text: preview, truncatedFrom: size };
    }
  }
  return { text: JSON.stringify(output, null, 2) ?? 'null', truncatedFrom: null };
}

/** `manual` → `Manual`, `trigger.file_watch` → `File watch`. */
export function triggerLabel(kind: string): string {
  const name = kind.slice(kind.lastIndexOf('.') + 1).replace(/[_-]+/g, ' ');
  return name.charAt(0).toUpperCase() + name.slice(1);
}
