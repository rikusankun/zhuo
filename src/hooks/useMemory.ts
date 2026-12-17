import { useCallback, useEffect, useRef, useState } from 'react';
import { api, isApiError, type EntityNote, type Memory } from '../api/client';
import { useToast } from './useToast';
import type { HookReturn } from './types';

export type UseMemoryData = {
  memories: Memory[];
  memoryTotal: number;
  memoryUncertain: number;
  /** 这本书的实体笔记（md 里 `## 记忆` 与 `## 待确认`） */
  entityNotes: EntityNote[];
  /** 待确认的事实条数，按事实算而不是按记忆块算 */
  pendingCount: number;
  /** 还没被整理的对话条数 */
  unprocessed: number;
  stateText: string;
};

export type UseMemoryActions = {
  setStateText: (text: string) => void;
  loadMemory: () => Promise<void>;
  saveState: (text: string) => Promise<{ ok: boolean; error?: string }>;
  removeMemory: (id: number) => Promise<boolean>;
  /** B6：去掉 `@废` 标记，让被重生成撤销的记忆复活 */
  restoreMemory: (id: number) => Promise<boolean>;
  promoteFact: (note: EntityNote, line: string) => Promise<boolean>;
  /** 跑一轮记忆自进化整理，返回发生的动作条数 */
  evolveNotes: () => Promise<number>;
  /** 把这条角色的长期记忆导成 JSON 存到本地 */
  exportMemory: () => Promise<boolean>;
  clearMemory: () => void;
};

export function useMemory(cardId: string, chatId = ''): HookReturn<UseMemoryData, UseMemoryActions> {
  const { addToast } = useToast();
  const [memories, setMemories] = useState<Memory[]>([]);
  const [memoryTotal, setMemoryTotal] = useState(0);
  const [memoryUncertain, setMemoryUncertain] = useState(0);
  const [entityNotes, setEntityNotes] = useState<EntityNote[]>([]);
  const [pendingCount, setPendingCount] = useState(0);
  const [unprocessed, setUnprocessed] = useState(0);
  const [stateText, setStateText] = useState('{}');
  const memoryRequest = useRef(0);
  const [loading, setLoading] = useState(false);
  const [memError, setMemError] = useState<string | null>(null);
  const [memSuccess, setMemSuccess] = useState<string | null>(null);

  const clearMemory = useCallback(() => {
    memoryRequest.current++;
    setMemories([]);
    setMemoryTotal(0);
    setMemoryUncertain(0);
    setEntityNotes([]);
    setPendingCount(0);
    setUnprocessed(0);
    setStateText('{}');
  }, []);

  const loadMemory = useCallback(async () => {
    const version = ++memoryRequest.current;
    if (!cardId) return;
    setLoading(true);
    setMemError(null);
    try {
      const [m, s, n] = await Promise.all([
        api.memory.list(cardId),
        api.state.get(cardId),
        chatId ? api.vault.notes(chatId) : Promise.resolve(null),
      ]);
      if (version !== memoryRequest.current) return;
      if (isApiError(m)) throw new Error(m.error);
      if (isApiError(s)) throw new Error(s.error);
      setMemories(m.memories || []);
      setMemoryTotal(m.total || 0);
      setMemoryUncertain(m.uncertain || 0);
      setUnprocessed(m.unprocessed || 0);
      setStateText(JSON.stringify(s.state || {}, null, 2));
      if (n && !isApiError(n)) {
        setEntityNotes(n.notes || []);
        setPendingCount(n.pending || 0);
      } else {
        setEntityNotes([]);
        setPendingCount(0);
      }
    } catch (e) {
      // 只提示、不外抛：调用方（面板、useEffect）不需要处理异常，
      // 之前那个 `throw e` 只会变成没人接的 unhandled rejection。
      if (version === memoryRequest.current) {
        const msg = e instanceof Error ? e.message : String(e);
        setMemError(msg);
        addToast('error', `加载记忆失败：${msg}`);
      }
    } finally {
      if (version === memoryRequest.current) setLoading(false);
    }
  }, [cardId, chatId, addToast]);

  const saveState = useCallback(async (text: string): Promise<{ ok: boolean; error?: string }> => {
    setLoading(true);
    setMemError(null);
    setMemSuccess(null);
    try {
      const state = JSON.parse(text);
      if (!state || Array.isArray(state) || typeof state !== 'object') throw new Error('state must be an object');
      const x = await api.state.save(cardId, state);
      if (isApiError(x)) {
        setMemError(x.error);
        setLoading(false);
        return { ok: false, error: x.error };
      }
      setMemSuccess('角色状态已保存');
      setLoading(false);
      return { ok: true };
    } catch {
      const msg = '角色状态必须是合法 JSON 对象';
      setMemError(msg);
      setLoading(false);
      return { ok: false, error: msg };
    }
  }, [cardId]);

  useEffect(() => {
    clearMemory();
    if (cardId) {
      void loadMemory();
    }
    return () => { memoryRequest.current++; };
  }, [cardId, clearMemory, loadMemory]);

  const removeMemory = useCallback(async (id: number): Promise<boolean> => {
    if (!cardId) return false;
    try {
      const r = await api.memory.remove(cardId, id);
      if (isApiError(r)) {
        setMemError(r.error);
        return false;
      }
      setMemories(prev => {
        const target = prev.find(x => x.id === id);
        if (target?.confidence === 'mid') setMemoryUncertain(n => Math.max(0, n - 1));
        return prev.filter(x => x.id !== id);
      });
      setMemoryTotal(t => Math.max(0, t - 1));
      return true;
    } catch (e) {
      setMemError(String(e));
      return false;
    }
  }, [cardId]);

  const restoreMemory = useCallback(async (id: number): Promise<boolean> => {
    if (!cardId) return false;
    try {
      const r = await api.memory.restore(cardId, id);
      if (isApiError(r)) {
        setMemError(r.error);
        return false;
      }
      await loadMemory();
      return !!r.restored;
    } catch (e) {
      setMemError(String(e));
      return false;
    }
  }, [cardId, loadMemory]);

  const promoteFact = useCallback(async (note: EntityNote, line: string): Promise<boolean> => {
    if (!chatId) return false;
    try {
      const r = await api.vault.promote({ chat: chatId, category: note.category, name: note.name, line });
      if (isApiError(r) || r.ok === false) {
        setMemError(r.error || '确认失败');
        return false;
      }
      setEntityNotes(prev => prev.map(n => (
        n.category === note.category && n.name === note.name
          ? { ...n, pending: n.pending.filter(x => x !== line), memory: [...n.memory, line] }
          : n
      )));
      setPendingCount(c => Math.max(0, c - 1));
      return true;
    } catch (e) {
      setMemError(String(e));
      return false;
    }
  }, [chatId]);

  const evolveNotes = useCallback(async (): Promise<number> => {
    if (!chatId) return 0;
    try {
      const r = await api.vault.evolve(chatId);
      if (isApiError(r) || r.ok === false) {
        setMemError(r.error || '整理失败');
        return 0;
      }
      // 后端已经改过 md，重新拉一遍笔记，演化轨迹和事实行都以磁盘为准
      const n = await api.vault.notes(chatId);
      if (!isApiError(n)) {
        setEntityNotes(n.notes || []);
        setPendingCount(n.pending || 0);
      }
      return r.actions || 0;
    } catch (e) {
      setMemError(String(e));
      return 0;
    }
  }, [chatId]);

  const exportMemory = useCallback(async (): Promise<boolean> => {
    if (!cardId) return false;
    try {
      const r = await api.memory.exportAll(cardId);
      if (isApiError(r)) {
        setMemError(r.error);
        addToast('error', `导出记忆失败：${r.error}`);
        return false;
      }
      // 长期记忆只存在全局库里，导出来的是唯一一份能带走的副本
      const blob = new Blob([JSON.stringify(r, null, 2)], { type: 'application/json' });
      const url = URL.createObjectURL(blob);
      const a = document.createElement('a');
      const day = new Date().toISOString().slice(0, 10);
      a.href = url;
      a.download = `${cardId || 'memories'}-${day}.json`;
      a.click();
      URL.revokeObjectURL(url);
      addToast('success', `已导出 ${r.total ?? 0} 条记忆`);
      return true;
    } catch (e) {
      const msg = e instanceof Error ? e.message : String(e);
      setMemError(msg);
      addToast('error', `导出记忆失败：${msg}`);
      return false;
    }
  }, [cardId, addToast]);

  return {
    data: { memories, memoryTotal, memoryUncertain, entityNotes, pendingCount, unprocessed, stateText },
    actions: { setStateText, loadMemory, saveState, removeMemory, restoreMemory, promoteFact, evolveNotes, exportMemory, clearMemory },
    status: {
      isLoading: loading,
      error: memError,
      success: memSuccess,
    },
  };
}
