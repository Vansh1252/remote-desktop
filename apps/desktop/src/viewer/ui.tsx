import type { ReactNode } from 'react';

// 24px stroke icons, drawn for this toolbar.
const P = {
  monitor: 'M3 5h18v11H3z M8 20h8 M12 16v4',
  gauge: 'M4 16a8 8 0 1 1 16 0 M12 16l4-5',
  mouse: 'M12 3a6 6 0 0 0-6 6v6a6 6 0 0 0 12 0V9a6 6 0 0 0-6-6z M12 7v4',
  eye: 'M2 12s4-7 10-7 10 7 10 7-4 7-10 7S2 12 2 12z M12 9a3 3 0 1 0 0 6 3 3 0 0 0 0-6z',
  keyboard: 'M3 6h18v12H3z M7 10h.01 M11 10h.01 M15 10h.01 M7 14h10',
  clipboard: 'M9 3h6v3H9z M9 4.5H6V21h12V4.5h-3 M9 12h6 M9 16h4',
  chat: 'M4 5h16v11H9l-5 4z',
  upload: 'M12 16V4 M7 9l5-5 5 5 M4 20h16',
  camera: 'M4 8h3l2-3h6l2 3h3v11H4z M12 10a3.5 3.5 0 1 0 0 7 3.5 3.5 0 0 0 0-7z',
  activity: 'M3 12h4l3 7 4-14 3 7h4',
  expand: 'M4 9V4h5 M20 9V4h-5 M4 15v5h5 M20 15v5h-5',
  shrink: 'M9 4v5H4 M15 4v5h5 M9 20v-5H4 M15 20v-5h5',
  refresh: 'M20 11a8 8 0 1 0-2.3 5.7 M20 4v7h-7',
  pin: 'M9 4h6l-1 6 4 3H6l4-3z M12 13v7',
  x: 'M6 6l12 12 M18 6L6 18',
  power: 'M12 3v9 M6.3 7a8 8 0 1 0 11.4 0',
  check: 'M5 12l5 5 9-10',
  folder: 'M3 6h6l2 2h10v11H3z',
} as const;
export type IconName = keyof typeof P;

export const Icon = ({ name, size = 18 }: { name: IconName; size?: number }) => (
  <svg viewBox="0 0 24 24" width={size} height={size} fill="none" stroke="currentColor" strokeWidth={1.75}
    strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
    <path d={P[name]} />
  </svg>
);

// Toolbar button that owns a popover. Open state lives in the Viewer so only one is open at a time.
export function Menu(props: {
  id: string; open: string | null; setOpen: (id: string | null) => void;
  icon: IconName; label: string; value?: ReactNode; title?: string; align?: 'start' | 'end'; accent?: boolean;
  children: ReactNode;
}) {
  const isOpen = props.open === props.id;
  return (
    <div className="rv-menu">
      <button type="button" className={`rv-tool${isOpen ? ' is-open' : ''}${props.accent ? ' is-accent' : ''}${props.value != null ? ' has-value' : ''}`}
        aria-expanded={isOpen} aria-haspopup="dialog" title={props.title ?? props.label}
        onClick={() => props.setOpen(isOpen ? null : props.id)}>
        <Icon name={props.icon} />
        <span className="rv-tool-label">{props.value ?? props.label}</span>
      </button>
      {isOpen && (
        <div className={`rv-pop rv-pop-${props.align ?? 'mid'}`} role="dialog" aria-label={props.label}>
          {props.children}
        </div>
      )}
    </div>
  );
}

// One selectable row inside a popover.
export const Option = (p: { on: boolean; onPick: () => void; label: ReactNode; hint?: ReactNode; disabled?: boolean }) => (
  <button type="button" role="menuitemradio" aria-checked={p.on} className={`rv-opt${p.on ? ' is-on' : ''}`}
    disabled={p.disabled} onClick={p.onPick}>
    <span className="rv-opt-check">{p.on && <Icon name="check" size={16} />}</span>
    <span className="rv-opt-text">
      <span>{p.label}</span>
      {p.hint && <span className="rv-opt-hint">{p.hint}</span>}
    </span>
  </button>
);

export const fmtBytes = (n: number) =>
  n < 1024 ? `${n} B` : n < 1048576 ? `${(n / 1024).toFixed(0)} KB` : n < 1073741824 ? `${(n / 1048576).toFixed(1)} MB` : `${(n / 1073741824).toFixed(2)} GB`;

export const utf8Len = (s: string) => new TextEncoder().encode(s).length;
