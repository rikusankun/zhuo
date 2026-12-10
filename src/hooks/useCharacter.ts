import { useCallback, useRef, useState, type Dispatch, type SetStateAction } from 'react';
import { api, isApiError, type Card } from '../api/client';
import { useToast } from './useToast';
import type { HookReturn } from './types';

export type UseCharacterData = {
  cards: Card[];
  cardId: string;
  newRole: { name: string; description: string; first_mes: string; system_prompt: string };
};

export type UseCharacterActions = {
  setCards: (cards: Card[]) => void;
  setCardId: (id: string) => void;
  setNewRole: Dispatch<SetStateAction<UseCharacterData['newRole']>>;
  updateCardField: (field: keyof UseCharacterData['newRole'], value: string) => void;
  resetNewRole: () => void;
  createCard: () => Promise<void>;
  deleteCard: (item: Card) => Promise<void>;
  importCard: (files?: FileList | File[] | null) => Promise<void>;
};

export function useCharacter(): HookReturn<UseCharacterData, UseCharacterActions> {
  const { addToast } = useToast();
  const [cards, setCards] = useState<Card[]>([]);
  const [cardId, setCardId] = useState<string>('');
  const [newRole, setNewRole] = useState<{ name: string; description: string; first_mes: string; system_prompt: string }>({ name: '', description: '', first_mes: '', system_prompt: '' });
  const charRequest = useRef(0);
  const [charError, setCharError] = useState<string | null>(null);

  const createCard = useCallback(async () => {
    const version = ++charRequest.current;
    try {
      const result = await api.cards.create(newRole);
      if (version !== charRequest.current) return;
      if (isApiError(result)) {
        addToast('error', result.error);
        return;
      }
      setCards(a => [result.card, ...a]);
      setCardId(result.card.id);
      setNewRole({ name: '', description: '', first_mes: '', system_prompt: '' });
      addToast('success', `已创建角色：${result.card.name}`);
    } catch (e) {
      if (version === charRequest.current) {
        addToast('error', `创建角色失败：${String(e)}`);
      }
    }
  }, [newRole, addToast]);

  const deleteCard = useCallback(async (item: Card) => {
    if (!confirm(`删除角色“${item.name}”？\n\n这会永久删除角色卡文件，以及该角色的全部对话、消息、长期记忆、世界设定索引和角色状态。此操作不可撤销。`)) return;
    const version = ++charRequest.current;
    try {
      const result = await api.cards.delete(item.id);
      if (version !== charRequest.current) return;
      if (isApiError(result)) {
        addToast('error', result.error);
        return;
      }
      setCards(next => next.filter(x => x.id !== item.id));
      addToast('success', `已删除角色：${item.name}`);
    } catch (e) {
      if (version === charRequest.current) {
        addToast('error', `删除角色失败：${String(e)}`);
      }
    }
  }, [addToast]);

  const importCard = useCallback(async (files?: FileList | File[] | null) => {
    const list = files ? Array.from(files) : [];
    if (!list.length) return;
    const version = ++charRequest.current;
    setCharError(null);
    const readAsBase64 = (file: File) =>
      new Promise<string>((resolve, reject) => {
        const reader = new FileReader();
        reader.onload = () => resolve(String(reader.result).split(',')[1] || '');
        reader.onerror = () => {
          // reader.error 有时是 null，或是个没有 message 的 DOMException，兜个底
          const err = reader.error;
          reject(err && err.message ? err : new Error('读取文件失败'));
        };
        reader.readAsDataURL(file);
      });

    // 一次拖一屋子卡：走批量端点，逐张报告结果，不因为一张坏卡就整批失败
    if (list.length > 1) {
      try {
        const payload = await Promise.all(
          list.map(async file => ({ filename: file.name, data: await readAsBase64(file) })),
        );
        const x = await api.cards.importAll(payload);
        if (version !== charRequest.current) return;
        if (isApiError(x)) {
          setCharError(String(x.error));
          addToast('error', String(x.error));
          return;
        }
        const fresh = await api.cards.list();
        if (version !== charRequest.current) return;
        if (!isApiError(fresh)) setCards(fresh);
        const first = x.imported[0];
        if (first) setCardId(first.id);
        if (x.failed.length) {
          setCharError(x.failed.map(f => `${f.filename}：${f.error}`).join('；'));
          addToast('error', `${x.created} 张已导入，${x.failed.length} 张没成`);
        } else {
          addToast('success', `已导入 ${x.created} 张角色卡`);
        }
      } catch (e) {
        if (version === charRequest.current) {
          const msg = e instanceof Error ? e.message : String(e);
          setCharError(msg);
          addToast('error', `批量导入失败：${msg}`);
        }
      }
      return;
    }

    const file = list[0];
    // FileReader 与上传整体包 try/catch：读文件失败（磁盘、权限、文件被占用）
    // 和上传失败走同一条提示路径，之前这里抛出后没人接，界面上一声不吭。
    try {
      const data = await readAsBase64(file);
      const x = await api.cards.import(file.name, data);
      if (version !== charRequest.current) return;
      if (isApiError(x)) {
        setCharError(String(x.error));
        addToast('error', String(x.error));
        return;
      }
      setCards(a => (a.some(v => v.id === x.card.id) ? a : [...a, x.card]));
      setCardId(x.card.id);
      addToast('success', `已导入角色：${x.card.name}`);
    } catch (e) {
      if (version === charRequest.current) {
        const msg = e instanceof Error ? e.message : String(e);
        setCharError(msg);
        addToast('error', `导入角色失败：${msg}`);
      }
    }
  }, [addToast]);

  const updateCardField = useCallback((field: keyof UseCharacterData['newRole'], value: string) => {
    setNewRole(prev => ({ ...prev, [field]: value }));
  }, []);

  const resetNewRole = useCallback(() => {
    setNewRole({ name: '', description: '', first_mes: '', system_prompt: '' });
  }, []);

  return {
    data: { cards, cardId, newRole },
    actions: { setCards, setCardId, setNewRole, updateCardField, resetNewRole, createCard, deleteCard, importCard },
    status: { isLoading: false, error: charError, success: null },
  };
}
