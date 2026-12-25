import { Icon } from '../components/Icon.tsx';

interface PlaceholderProps {
  title: string;
  icon: string;
  text: string;
}

/** A page whose content arrives in a later phase. */
export function Placeholder({ title, icon, text }: PlaceholderProps) {
  return (
    <section className="flex h-full flex-col">
      <header className="flex h-12 shrink-0 items-center border-b border-line px-4">
        <h1 className="text-sm font-semibold">{title}</h1>
      </header>
      <div className="flex flex-1 flex-col items-center justify-center gap-2 p-6 text-center text-muted">
        <Icon name={icon} size={28} />
        <p className="max-w-xs">{text}</p>
      </div>
    </section>
  );
}
