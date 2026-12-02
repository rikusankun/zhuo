import { Settings } from 'lucide-react';
import { usePersona } from '../hooks/useConnectionContext';

const initials = (name: string) => name.trim().slice(0, 1).toUpperCase() || 'AI';

export type UserMenuProps = {
  openSettings: () => void;
};

export function UserMenu({ openSettings }: UserMenuProps) {
  const { persona } = usePersona();
  return (
    <div className="user-menu-anchor">
      <button className="persona-card" title="设置" onClick={openSettings}>
        <span className="avatar user">{initials(persona.name)}</span>
        <span>
          <strong>{persona.name}</strong><small>个人设置与偏好</small>
        </span>
        <Settings size={17} className="pm-gear" />
      </button>
    </div>
  );
}
