import { useEffect, useRef, useState } from 'react';
import type { ReactNode } from 'react';

interface VirtualListProps<T> {
  items: readonly T[];
  /** Every row has this height in pixels; that is what makes the maths trivial. */
  rowHeight: number;
  getKey: (item: T) => string;
  renderRow: (item: T, index: number) => ReactNode;
  /** Called when the last rows come into view (load the next page). */
  onEndReached?: () => void;
  label: string;
  className?: string;
}

/** Rows rendered above and below the visible ones, so that scrolling never shows a gap. */
const OVERSCAN = 6;
/** Height assumed until the element has been measured (and where it cannot be: jsdom). */
const FALLBACK_HEIGHT = 600;

/**
 * A list that only renders the rows on screen, so a history of thousands of runs costs the same
 * as a history of twenty. Fixed row height, no dependency.
 */
export function VirtualList<T>({
  items,
  rowHeight,
  getKey,
  renderRow,
  onEndReached,
  label,
  className,
}: VirtualListProps<T>) {
  const element = useRef<HTMLDivElement>(null);
  const [scrollTop, setScrollTop] = useState(0);
  const [height, setHeight] = useState(FALLBACK_HEIGHT);

  useEffect(() => {
    const node = element.current;
    if (!node) return;
    const measure = (): void => setHeight(node.clientHeight || FALLBACK_HEIGHT);
    measure();
    if (typeof ResizeObserver === 'undefined') return;
    const observer = new ResizeObserver(measure);
    observer.observe(node);
    return () => observer.disconnect();
  }, []);

  const first = Math.max(0, Math.floor(scrollTop / rowHeight) - OVERSCAN);
  const last = Math.min(items.length, Math.ceil((scrollTop + height) / rowHeight) + OVERSCAN);
  const atEnd = items.length > 0 && last >= items.length;

  const endReached = useRef(onEndReached);
  useEffect(() => {
    endReached.current = onEndReached;
  });
  useEffect(() => {
    if (atEnd) endReached.current?.();
  }, [atEnd, items.length]);

  return (
    <div
      ref={element}
      role="list"
      aria-label={label}
      className={`overflow-y-auto ${className ?? ''}`}
      onScroll={(event) => setScrollTop(event.currentTarget.scrollTop)}
    >
      <div style={{ height: items.length * rowHeight, position: 'relative' }}>
        {items.slice(first, last).map((item, offset) => {
          const index = first + offset;
          return (
            <div
              key={getKey(item)}
              role="listitem"
              aria-setsize={items.length}
              aria-posinset={index + 1}
              style={{
                position: 'absolute',
                top: index * rowHeight,
                height: rowHeight,
                left: 0,
                right: 0,
              }}
            >
              {renderRow(item, index)}
            </div>
          );
        })}
      </div>
    </div>
  );
}
