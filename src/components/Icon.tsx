import { memo } from 'react';

/**
 * A small built-in icon set (24×24, stroked). Node metadata names lucide icons; shipping all of
 * lucide would cost far more than the whole app, so the names used so far are drawn here and
 * anything unknown falls back to the node's category icon.
 */
const PATHS: Record<string, string> = {
  // interface
  plus: 'M12 5v14M5 12h14',
  x: 'M6 6l12 12M18 6L6 18',
  check: 'M5 12.5l4.5 4.5L19 7.5',
  search: 'M11 4a7 7 0 1 0 0 14a7 7 0 0 0 0-14zM20 20l-4-4',
  trash: 'M4 7h16M9 7V4h6v3M6 7l1 13h10l1-13M10 11v5M14 11v5',
  pencil: 'M4 20h4L19 9l-4-4L4 16v4zM13 7l4 4',
  save: 'M5 4h11l3 3v13H5V4zM8 4v5h7V4M8 20v-6h8v6',
  undo: 'M9 7L4 12l5 5M4 12h10a5 5 0 0 1 0 10h-2',
  redo: 'M15 7l5 5-5 5M20 12H10a5 5 0 0 0 0 10h2',
  stop: 'M7 7h10v10H7z',
  'arrow-left': 'M11 5l-7 7 7 7M4 12h16',
  download: 'M12 4v11M7 10.500l5 5 5-5M5 20h14',
  upload: 'M12 16V5M7 9.500l5-5 5 5M5 20h14',
  'external-link': 'M14 5h5v5M19 5l-8 8M17 14v5H5V7h5',
  'chevron-down': 'M6 9l6 6 6-6',
  'chevron-up': 'M6 15l6-6 6 6',
  alert: 'M12 4L2.5 20h19L12 4zM12 10v4.5M12 17.5v.5',
  loader: 'M12 3a9 9 0 1 0 9 9',
  skip: 'M5 5l9 7-9 7V5zM18 5v14',
  braces:
    'M8 4c-2 0-3 1-3 3v2c0 1.5-1 3-2 3 1 0 2 1.500 2 3v2c0 2 1 3 3 3M16 4c2 0 3 1 3 3v2c0 1.500 1 3 2 3-1 0-2 1.500-2 3v2c0 2-1 3-3 3',
  // navigation
  workflow: 'M4 4h6v6H4zM14 14h6v6h-6zM7 10v4a3 3 0 0 0 3 3h4',
  history: 'M4 12a8 8 0 1 0 2.500-5.800M4 4v4.500h4.500M12 8v4.500l3 2',
  template: 'M4 4h16v5H4zM4 13h7v7H4zM15 13h5M15 17h5',
  settings:
    'M12 9a3 3 0 1 0 0 6a3 3 0 0 0 0-6zM12 3v3M12 18v3M3 12h3M18 12h3M5.600 5.600l2.100 2.100M16.300 16.300l2.100 2.100M5.600 18.400l2.100-2.100M16.300 7.700l2.100-2.100',
  // node types and categories
  play: 'M7 4.500l12 7.500-12 7.500v-15z',
  zap: 'M13 3L5 13.500h6L10 21l8-10.500h-6L13 3z',
  split: 'M4 12h5l4-6h7M9 12l4 6h7M17 3l3 3-3 3M17 15l3 3-3 3',
  filter: 'M3.500 5h17l-6.500 8v6l-4-2v-4L3.500 5z',
  repeat: 'M17 3l3 3-3 3M4 11V9a3 3 0 0 1 3-3h13M7 21l-3-3 3-3M20 13v2a3 3 0 0 1-3 3H4',
  timer: 'M10 2.500h4M12 13V9M12 5.500a7.500 7.500 0 1 0 0 15a7.500 7.500 0 0 0 0-15z',
  variable:
    'M8 4c-2.500 2-3.500 5-3.500 8s1 6 3.500 8M16 4c2.500 2 3.500 5 3.500 8s-1 6-3.500 8M9.500 9l5 6M14.500 9l-5 6',
  'scroll-text': 'M7 4h11v13a3 3 0 0 1-3 3H6a2 2 0 0 1-2-2v-1h9v1a2 2 0 0 0 2 2M10 8.500h5M10 12h5',
  copy: 'M9 9h11v11H9zM5 15H4V4h11v1',
  folder: 'M3 6h6l2 2.500h10V19H3V6z',
  archive: 'M3 4.500h18v4H3zM5 8.500V20h14V8.500M10 12.500h4',
  image: 'M4 5h16v14H4zM4 16l4.500-4.500 4 4 2.500-2.500 5 5M9 9.500v.010',
  app: 'M4 5h16v14H4zM4 9h16M7 7v.010M10 7v.010',
  globe: 'M12 3a9 9 0 1 0 0 18a9 9 0 0 0 0-18zM3 12h18M12 3c3 3 3 15 0 18M12 3c-3 3-3 15 0 18',
  terminal: 'M4 5h16v14H4zM7.500 9.500l3 2.500-3 2.500M12.500 15h4',
  database:
    'M5 6c0-1.700 3.100-3 7-3s7 1.300 7 3-3.100 3-7 3-7-1.300-7-3zM5 6v12c0 1.700 3.100 3 7 3s7-1.300 7-3V6M5 12c0 1.700 3.100 3 7 3s7-1.300 7-3',
  wrench: 'M14.500 6.500a4 4 0 0 0 5 5L11 20l-3.500-3.500 8.500-8.500zM4 20l3.500-3.500',
  box: 'M4 8l8-4 8 4v8l-8 4-8-4V8zM4 8l8 4 8-4M12 12v8',
};

const CATEGORY_ICONS: Record<string, string> = {
  trigger: 'zap',
  logic: 'split',
  files: 'folder',
  archive: 'archive',
  media: 'image',
  app: 'app',
  network: 'globe',
  script: 'terminal',
  data: 'database',
  utility: 'wrench',
};

function nodeIconName(icon: string, category: string): string {
  if (icon in PATHS) return icon;
  return CATEGORY_ICONS[category] ?? 'box';
}

interface IconProps {
  name: string;
  size?: number;
  className?: string;
}

export const Icon = memo(function Icon({ name, size = 16, className }: IconProps) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.8"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
      className={className}
    >
      <path d={PATHS[name] ?? PATHS.box} />
    </svg>
  );
});

interface NodeIconProps {
  /** The node type; `undefined` for a type this build does not know. */
  meta: { icon: string; category: string } | undefined;
  size?: number;
}

/** The icon for a node type: its own if we have it, else its category's, else a box. */
export const NodeIcon = memo(function NodeIcon({ meta, size }: NodeIconProps) {
  return <Icon name={meta ? nodeIconName(meta.icon, meta.category) : 'alert'} size={size} />;
});
