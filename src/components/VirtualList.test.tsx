import { fireEvent, render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { VirtualList } from './VirtualList.tsx';

const ITEMS = Array.from({ length: 1000 }, (_, index) => `row ${index}`);

function renderList(items: string[], onEndReached = vi.fn()) {
  const view = render(
    <VirtualList
      items={items}
      rowHeight={40}
      getKey={(item) => item}
      renderRow={(item) => <span>{item}</span>}
      onEndReached={onEndReached}
      label="Rows"
    />,
  );
  return { ...view, onEndReached };
}

describe('VirtualList', () => {
  it('renders only the rows near the viewport, whatever the list size', () => {
    renderList(ITEMS);
    const rows = screen.getAllByRole('listitem');
    // jsdom has no layout: the list assumes 600px, i.e. 15 rows plus the overscan.
    expect(rows.length).toBeLessThan(30);
    expect(rows[0]).toHaveTextContent('row 0');
    expect(rows[0]).toHaveAttribute('aria-setsize', '1000');
    expect(rows[0]).toHaveAttribute('aria-posinset', '1');
    expect(screen.queryByText('row 500')).toBeNull();
    // The scrollable height is that of the whole list.
    expect(screen.getByRole('list', { name: 'Rows' }).firstElementChild).toHaveStyle({
      height: '40000px',
    });
  });

  it('renders the rows scrolled to, positioned where they belong', () => {
    renderList(ITEMS);
    const list = screen.getByRole('list', { name: 'Rows' });
    fireEvent.scroll(list, { target: { scrollTop: 20_000 } });
    expect(screen.queryByText('row 0')).toBeNull();
    const row = screen.getByText('row 500').parentElement!;
    expect(row).toHaveStyle({ top: '20000px', height: '40px' });
    expect(screen.getAllByRole('listitem').length).toBeLessThan(30);
  });

  it('asks for more when the end comes into view, once per list length', () => {
    const { onEndReached, rerender } = renderList(ITEMS);
    expect(onEndReached).not.toHaveBeenCalled();
    const list = screen.getByRole('list', { name: 'Rows' });
    fireEvent.scroll(list, { target: { scrollTop: 39_500 } });
    expect(onEndReached).toHaveBeenCalledTimes(1);
    fireEvent.scroll(list, { target: { scrollTop: 39_600 } });
    expect(onEndReached).toHaveBeenCalledTimes(1);

    // A longer list (the next page arrived) can reach its end again.
    rerender(
      <VirtualList
        items={[...ITEMS, 'row 1000']}
        rowHeight={40}
        getKey={(item) => item}
        renderRow={(item) => <span>{item}</span>}
        onEndReached={onEndReached}
        label="Rows"
      />,
    );
    expect(onEndReached).toHaveBeenCalledTimes(2);
  });

  it('reports the end at once for a list that fits, and never for an empty one', () => {
    expect(renderList(['a', 'b']).onEndReached).toHaveBeenCalledTimes(1);
    expect(renderList([]).onEndReached).not.toHaveBeenCalled();
  });
});
