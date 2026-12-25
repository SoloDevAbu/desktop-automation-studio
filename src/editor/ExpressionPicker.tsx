import { useEffect, useRef, useState } from 'react';
import type { KeyboardEvent } from 'react';
import { Icon } from '../components/Icon.tsx';
import type { Suggestion } from './suggestions.ts';

interface ExpressionPickerProps {
  /** Name of the field the value goes into, for the button's accessible name. */
  fieldLabel: string;
  suggestions: readonly Suggestion[];
  onPick: (suggestion: Suggestion) => void;
}

/** The `{}` button next to a field: a menu of values from earlier steps to insert. */
export function ExpressionPicker({ fieldLabel, suggestions, onPick }: ExpressionPickerProps) {
  const [open, setOpen] = useState(false);
  const root = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!open) return;
    root.current?.querySelector<HTMLElement>('[role="menuitem"]')?.focus();
    const onPointerDown = (event: MouseEvent): void => {
      if (!root.current?.contains(event.target as Node)) setOpen(false);
    };
    document.addEventListener('mousedown', onPointerDown);
    return () => document.removeEventListener('mousedown', onPointerDown);
  }, [open]);

  function onKeyDown(event: KeyboardEvent): void {
    if (!open) return;
    if (event.key === 'Escape') {
      event.stopPropagation();
      setOpen(false);
      root.current?.querySelector<HTMLElement>('button')?.focus();
    } else if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
      event.preventDefault();
      const items = [...(root.current?.querySelectorAll<HTMLElement>('[role="menuitem"]') ?? [])];
      const index = items.indexOf(document.activeElement as HTMLElement);
      const step = event.key === 'ArrowDown' ? 1 : -1;
      items[(index + step + items.length) % items.length]?.focus();
    }
  }

  const groups = new Map<string, Suggestion[]>();
  for (const suggestion of suggestions) {
    const group = groups.get(suggestion.group);
    if (group) group.push(suggestion);
    else groups.set(suggestion.group, [suggestion]);
  }

  return (
    <div ref={root} className="relative" onKeyDown={onKeyDown}>
      <button
        type="button"
        className="flex size-5 cursor-pointer items-center justify-center rounded text-muted hover:bg-raised hover:text-accent"
        aria-label={`Insert a value into ${fieldLabel}`}
        aria-haspopup="menu"
        aria-expanded={open}
        title="Insert a value from an earlier step"
        onClick={() => setOpen(!open)}
      >
        <Icon name="braces" size={14} />
      </button>
      {open && (
        <div
          role="menu"
          aria-label={`Values for ${fieldLabel}`}
          className="absolute right-0 z-30 mt-1 max-h-64 w-64 overflow-y-auto rounded-md border border-line bg-panel py-1 shadow-lg"
        >
          {[...groups.entries()].map(([group, items]) => (
            <div key={group} role="group" aria-label={group}>
              <div className="px-2 pt-1.5 pb-0.5 text-[11px] font-semibold text-muted">{group}</div>
              {items.map((item) => (
                <button
                  key={item.expression}
                  type="button"
                  role="menuitem"
                  title={item.detail}
                  className="block w-full cursor-pointer px-2 py-1 text-left hover:bg-raised focus:bg-raised"
                  onClick={() => {
                    setOpen(false);
                    onPick(item);
                  }}
                >
                  <span className="block truncate">{item.label}</span>
                  <span className="mono block truncate text-[11px] text-muted">
                    {item.expression}
                  </span>
                </button>
              ))}
            </div>
          ))}
        </div>
      )}
    </div>
  );
}
