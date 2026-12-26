import { describe, expect, it } from 'vitest';
import { describeOutput, triggerLabel } from '../history/output.ts';
import { formatBytes, formatDateTime } from './format.ts';
import { parseRoute, routePath } from './router.ts';

describe('history routes', () => {
  it('parses the run and the workflow filter out of the hash', () => {
    expect(parseRoute('#/history')).toEqual({ page: 'history' });
    expect(parseRoute('#/history/ex%201')).toEqual({ page: 'history', executionId: 'ex 1' });
    expect(parseRoute('#/history?workflow=wf1')).toEqual({ page: 'history', workflowId: 'wf1' });
    expect(parseRoute('#/history/ex1?workflow=wf%2F1')).toEqual({
      page: 'history',
      executionId: 'ex1',
      workflowId: 'wf/1',
    });
    // Other pages ignore a query.
    expect(parseRoute('#/settings?x=1')).toEqual({ page: 'settings' });
    expect(parseRoute('#/workflows/wf1?x=1')).toEqual({ page: 'editor', workflowId: 'wf1' });
  });

  it('builds hashes that parse back to the same route', () => {
    expect(routePath({ page: 'history' })).toBe('#/history');
    expect(routePath({ page: 'history', executionId: 'ex 1' })).toBe('#/history/ex%201');
    expect(routePath({ page: 'history', workflowId: 'wf/1' })).toBe('#/history?workflow=wf%2F1');
    const route = { page: 'history', executionId: 'e&1', workflowId: 'w?2' } as const;
    expect(parseRoute(routePath(route))).toEqual(route);
    expect(routePath({ page: 'templates' })).toBe('#/templates');
  });
});

describe('formatting', () => {
  it('formats sizes', () => {
    expect(formatBytes(0)).toBe('0 B');
    expect(formatBytes(512)).toBe('512 B');
    expect(formatBytes(1536)).toBe('1.5 KB');
    expect(formatBytes(64 * 1024)).toBe('64 KB');
    expect(formatBytes(2.5 * 1024 * 1024)).toBe('2.5 MB');
    expect(formatBytes(5 * 1024 ** 4)).toBe('5120 GB');
  });

  it('formats a date with its time', () => {
    const text = formatDateTime(new Date(2026, 2, 14, 9, 5, 12).getTime());
    expect(text).toContain('2026');
    expect(text).toMatch(/0?9:05:12/);
  });
});

describe('stored outputs', () => {
  it('pretty-prints ordinary values', () => {
    expect(describeOutput({ path: 'a.png', size: 3 })).toEqual({
      text: '{\n  "path": "a.png",\n  "size": 3\n}',
      truncatedFrom: null,
    });
    expect(describeOutput(null)).toEqual({ text: 'null', truncatedFrom: null });
    expect(describeOutput([1, 2]).text).toBe('[\n  1,\n  2\n]');
  });

  it('recognises an output that history cut short', () => {
    expect(describeOutput({ truncated: true, size: 100_011, preview: '{"text":"aaaa' })).toEqual({
      text: '{"text":"aaaa',
      truncatedFrom: 100_011,
    });
    // An ordinary object that happens to have a `truncated` key is shown as it is.
    expect(describeOutput({ truncated: true, files: [] }).truncatedFrom).toBeNull();
  });

  it('labels trigger kinds', () => {
    expect(triggerLabel('manual')).toBe('Manual');
    expect(triggerLabel('trigger.file_watch')).toBe('File watch');
  });
});
