import { useCallback, useEffect, useState } from 'react';
import type { Lore } from '../api/client';
import { readLore, saveLocal } from '../lib/storage';
import type { HookReturn } from './types';

export type UseContextData = {
  lore: Lore[];
  loreHits: (text: string) => Lore[];
};

export type UseContextActions = {
  setLore: (next: Lore[] | ((prev: Lore[]) => Lore[])) => void;
};

/// 只管世界书（lore）。人设不在这里：它归 `PersonaProvider` + `lib/personaStore`，
/// 以前这里另存一份 `zhuo.persona` 发给模型，面板改的是另一份，所以改了永不生效。
export function useContext(): HookReturn<UseContextData, UseContextActions> {
  const [lore, setLore] = useState<Lore[]>(readLore);

  useEffect(() => {
    saveLocal('zhuo.lore', lore);
  }, [lore]);

  useEffect(() => {
    saveLocal('zhuo.lore', lore);
  }, [lore]);

  const loreHits = useCallback((text: string): Lore[] => {
    const hay = text.toLowerCase();
    return lore.filter(x => x.enabled && x.keys.split(',').some(k => k.trim() && hay.includes(k.trim().toLowerCase())));
  }, [lore]);

  return {
    data: { lore, loreHits },
    actions: { setLore },
    status: { isLoading: false, error: null, success: null },
  };
}
