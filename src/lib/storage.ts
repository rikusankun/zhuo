import type { Lore } from '../api/client';

function read(key: string): unknown {
  try { return JSON.parse(localStorage.getItem(key) || 'null'); }
  catch { return null; }
}

export function readLore(): Lore[] {
  const value = read('zhuo.lore');
  if (!Array.isArray(value)) return [];
  return value.filter((entry): entry is Lore => entry && typeof entry === 'object' &&
    typeof entry.id === 'string' && typeof entry.keys === 'string' &&
    typeof entry.content === 'string' && typeof entry.enabled === 'boolean');
}

export function saveLocal(key: string, value: unknown): void {
  try { localStorage.setItem(key, JSON.stringify(value)); }
  catch { /* Restricted storage must not crash the conversation UI. */ }
}
