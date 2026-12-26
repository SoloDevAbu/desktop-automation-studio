import { memo } from 'react';
import type { ExecutionSummary } from '../bindings/index.ts';
import { VirtualList } from '../components/VirtualList.tsx';
import { formatDateTime, formatDuration, formatRelativeTime } from '../lib/format.ts';
import { routePath } from '../lib/router.ts';
import { useHistory } from '../stores/history.ts';
import { STATUS_LABEL, STATUS_TONE, triggerLabel } from './output.ts';

const ROW_HEIGHT = 40;

interface RowProps {
  execution: ExecutionSummary;
  selected: boolean;
  compact: boolean;
  workflowId: string | undefined;
}

const Row = memo(function Row({ execution, selected, compact, workflowId }: RowProps) {
  return (
    <a
      href={routePath({ page: 'history', executionId: execution.id, workflowId })}
      aria-current={selected ? 'true' : undefined}
      aria-label={`${execution.workflow_name}, ${STATUS_LABEL[execution.status]}, ${formatDateTime(execution.started_at)}`}
      className={`flex h-full items-center gap-3 border-b border-line px-4 ${
        selected ? 'bg-raised' : 'hover:bg-panel'
      }`}
    >
      <span className={`w-20 shrink-0 ${STATUS_TONE[execution.status]}`}>
        {STATUS_LABEL[execution.status]}
      </span>
      <span className="min-w-0 flex-1 truncate font-medium">{execution.workflow_name}</span>
      {!compact && (
        <span className="w-24 shrink-0 truncate text-muted">
          {triggerLabel(execution.trigger_kind)}
        </span>
      )}
      <span
        className="w-28 shrink-0 truncate text-right text-muted"
        title={formatDateTime(execution.started_at)}
      >
        {formatRelativeTime(execution.started_at)}
      </span>
      <span className="w-16 shrink-0 text-right text-muted">
        {execution.duration_ms === null ? '' : formatDuration(execution.duration_ms)}
      </span>
    </a>
  );
});

interface ExecutionListProps {
  /** Narrow layout (the detail panel is open): the trigger column is dropped. */
  compact: boolean;
  /** Kept in row links so that opening a run does not lose the workflow filter. */
  workflowId: string | undefined;
}

/** The history table: only the rows on screen are rendered, older pages load on scroll. */
export function ExecutionList({ compact, workflowId }: ExecutionListProps) {
  const items = useHistory((state) => state.items);
  const selectedId = useHistory((state) => state.selectedId);
  const loadingMore = useHistory((state) => state.loadingMore);
  const hasMore = useHistory((state) => state.hasMore);

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div
        aria-hidden="true"
        className="flex h-7 shrink-0 items-center gap-3 border-b border-line px-4 text-xs text-muted"
      >
        <span className="w-20 shrink-0">Status</span>
        <span className="min-w-0 flex-1">Workflow</span>
        {!compact && <span className="w-24 shrink-0">Trigger</span>}
        <span className="w-28 shrink-0 text-right">Started</span>
        <span className="w-16 shrink-0 text-right">Duration</span>
      </div>
      <VirtualList
        items={items}
        rowHeight={ROW_HEIGHT}
        getKey={(execution) => execution.id}
        label="Runs"
        className="min-h-0 flex-1"
        onEndReached={() => void useHistory.getState().loadMore()}
        renderRow={(execution) => (
          <Row
            execution={execution}
            selected={execution.id === selectedId}
            compact={compact}
            workflowId={workflowId}
          />
        )}
      />
      <p role="status" className="shrink-0 border-t border-line px-4 py-1 text-xs text-muted">
        {items.length} {items.length === 1 ? 'run' : 'runs'}
        {loadingMore ? ' · loading more…' : hasMore ? ' · scroll for older runs' : ''}
      </p>
    </div>
  );
}
