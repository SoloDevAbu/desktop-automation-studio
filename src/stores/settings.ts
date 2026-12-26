import { create } from 'zustand';
import type {
  AppInfo,
  BackgroundSettings,
  BackgroundSettingsPatch,
  RetentionPolicy,
  StorageInfo,
} from '../bindings/index.ts';
import { errorMessage, ipc } from '../lib/ipc/index.ts';

interface SettingsState {
  status: 'idle' | 'loading' | 'ready' | 'error';
  error: string | null;
  retention: RetentionPolicy | null;
  background: BackgroundSettings | null;
  storage: StorageInfo | null;
  info: AppInfo | null;
  load(): Promise<void>;
  /** Stores and applies the retention policy. Resolves with how many old runs were removed. */
  saveRetention(retention: RetentionPolicy): Promise<number>;
  /** Changes launch at login, close to tray or the pause. Rejects when the change is refused. */
  setBackground(patch: BackgroundSettingsPatch): Promise<void>;
  refreshStorage(): Promise<void>;
}

export const useSettings = create<SettingsState>((set, get) => ({
  status: 'idle',
  error: null,
  retention: null,
  background: null,
  storage: null,
  info: null,
  async load() {
    if (get().status === 'idle') set({ status: 'loading' });
    try {
      const [settings, storage, info] = await Promise.all([
        ipc.getSettings(),
        ipc.storageInfo(),
        ipc.appInfo(),
      ]);
      set({
        status: 'ready',
        error: null,
        retention: settings.retention,
        background: settings.background,
        storage,
        info,
      });
    } catch (error) {
      set({ status: 'error', error: errorMessage(error) });
    }
  },
  async saveRetention(retention) {
    const removed = await ipc.setRetention(retention);
    set({ retention });
    await get().refreshStorage();
    return removed;
  },
  async setBackground(patch) {
    set({ background: await ipc.setBackgroundSettings(patch) });
  },
  async refreshStorage() {
    try {
      set({ storage: await ipc.storageInfo() });
    } catch {
      // The numbers are informational: keep the old ones.
    }
  },
}));

export type RetentionField = keyof RetentionPolicy;

/** What the retention form holds: every limit as typed text plus whether it is switched on. */
export type RetentionDraft = Record<RetentionField, { enabled: boolean; text: string }>;

export const RETENTION_FALLBACK: Record<RetentionField, number> = {
  max_age_days: 30,
  max_per_workflow: 200,
  max_total: 5000,
};

export function toDraft(policy: RetentionPolicy): RetentionDraft {
  const field = (key: RetentionField): RetentionDraft[RetentionField] => ({
    enabled: policy[key] !== null,
    text: String(policy[key] ?? RETENTION_FALLBACK[key]),
  });
  return {
    max_age_days: field('max_age_days'),
    max_per_workflow: field('max_per_workflow'),
    max_total: field('max_total'),
  };
}

const MAX_LIMIT = 1_000_000;

/** The policy a draft describes, or which field is not a whole number of at least 1. */
export function fromDraft(
  draft: RetentionDraft,
): { policy: RetentionPolicy } | { invalid: RetentionField } {
  const policy: RetentionPolicy = { max_age_days: null, max_per_workflow: null, max_total: null };
  for (const key of Object.keys(policy) as RetentionField[]) {
    const { enabled, text } = draft[key];
    if (!enabled) continue;
    const value = Number(text.trim());
    if (!/^\d+$/.test(text.trim()) || value < 1 || value > MAX_LIMIT) return { invalid: key };
    policy[key] = value;
  }
  return { policy };
}
