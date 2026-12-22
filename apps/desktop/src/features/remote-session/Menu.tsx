import type { ReactNode } from 'react';
import { Icon, type IconName } from '../../components/ui';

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

// One selectable row inside a popover: a plain toggle button (menuitemradio is only valid inside role=menu).
export const Option = (p: { on: boolean; onPick: () => void; label: ReactNode; hint?: ReactNode; disabled?: boolean }) => (
  <button type="button" aria-pressed={p.on} className={`rv-opt${p.on ? ' is-on' : ''}`} disabled={p.disabled} onClick={p.onPick}>
    <span className="rv-opt-check">{p.on && <Icon name="check" size={16} />}</span>
    <span className="rv-opt-text">
      <span>{p.label}</span>
      {p.hint && <span className="rv-opt-hint">{p.hint}</span>}
    </span>
  </button>
);
