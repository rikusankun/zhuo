import { useCallback, useEffect, useRef, useState } from 'react';
import { api, isApiError, type Chat, type ChatInput, type Message, type RegexScript } from '../api/client';
import { consumeChatStream, type ContextUsage } from '../api/sse';
import { applyRegex } from '../lib/regex';
import { useToast } from './useToast';
import type { HookReturn } from './types';

export type UseConversationData = {
  chats: Chat[];
  chatId: string;
  messages: Message[];
  input: string;
  busy: boolean;
  loading: boolean;
  usage: number | null;
  promptChars: number | null;
  promptTokens: number | null;
  /** 本轮上下文填充明细（窗口 / 各块 token / 生成预留）。 */
  contextUsage: ContextUsage | null;
  /** 正在流入的最新一段文字。单独存放，避免每个 token 都把整段历史重渲染一遍。 */
  streamText: string;
  abort: React.MutableRefObject<AbortController | null>;
};

export type UseConversationActions = {
  setInput: (v: string) => void;
  newChat: () => Promise<void>;
  deleteChat: (id: string) => Promise<void>;
  renameChat: (id: string, title: string) => Promise<void>;
  selectChat: (id: string) => void;
  send: (override?: string, regenerate?: boolean, model?: string) => Promise<void>;
  regenerate: () => void;
  editMessage: (id: number, content: string) => Promise<boolean>;
  deleteMessage: (id: number) => Promise<boolean>;
  cycleSwipe: (id: number) => void;
  swipeCount: (id: number) => number;
  exportChat: (id: string, title: string) => Promise<void>;
  importChat: (file?: File | null) => Promise<void>;
};

export function useConversation(
  cardId: string,
  context: Pick<ChatInput, 'persona' | 'lore_entries'>,
  regexScripts: RegexScript[],
): HookReturn<UseConversationData, UseConversationActions> {
  const { addToast } = useToast();
  
  // 状态定义
  const [chats, setChats] = useState<Chat[]>([]);
  const [chatId, setChatId] = useState<string>('');
  const [messages, setMessages] = useState<Message[]>([]);
  const [input, setInput] = useState<string>('');
  const [busy, setBusy] = useState<boolean>(false);
  const [loading, setLoading] = useState<boolean>(false);
  const [usage, setUsage] = useState<number | null>(null);
  const [promptChars, setPromptChars] = useState<number | null>(null);
  const [promptTokens, setPromptTokens] = useState<number | null>(null);
  const [contextUsage, setContextUsage] = useState<ContextUsage | null>(null);
  const [streamText, setStreamText] = useState<string>('');
  // 被重生成替换掉的旧回复，按消息 id 存：{ "12": ["旧版1", "旧版2"] }
  const [swipes, setSwipes] = useState<Record<string, string[]>>({});

  const swipeStoreKey = chatId ? `zhuo-swipes:${chatId}` : '';

  useEffect(() => {
    if (!swipeStoreKey) { setSwipes({}); return; }
    try {
      const raw = localStorage.getItem(swipeStoreKey);
      setSwipes(raw ? JSON.parse(raw) : {});
    } catch { setSwipes({}); }
  }, [swipeStoreKey]);

  const saveSwipes = useCallback((next: Record<string, string[]>) => {
    setSwipes(next);
    if (!swipeStoreKey) return;
    try { localStorage.setItem(swipeStoreKey, JSON.stringify(next)); } catch { /* 配额满就算了 */ }
  }, [swipeStoreKey]);
  
  // Refs 用于解决闭包陷阱和引用不稳定问题
  const abort = useRef<AbortController | null>(null);
  const locked = useRef(false);
  const streamRef = useRef('');
  const selection = useRef({ cardId, chatId });
  const historyVersion = useRef(0);
  
  // ✅ 核心修复：将易变的 regexScripts 存入 Ref，避免触发 Effect 死循环
  const regexRef = useRef(regexScripts);
  regexRef.current = regexScripts;

  // ✅ context ref 兜底：context 对象每次渲染新建，存入 ref 避免 send 重建
  const contextRef = useRef(context);
  contextRef.current = context;
  
  // 同步当前选中的卡片和对话 ID
  selection.current = { cardId, chatId };

  // ✅ 核心修复：稳定化的 display 函数，不依赖外部变量
  const display = useCallback((rows: Message[]) => 
    rows.map(m => m.role === 'assistant'
      ? { ...m, content: applyRegex(m.content, regexRef.current) } 
      : m), 
  []);

  // 初始化：加载角色卡下的对话列表
  useEffect(() => {
    let active = true;
    abort.current?.abort();
    setChats([]); 
    setChatId(''); 
    setMessages([]); 
    setInput('');
    setUsage(null); 
    setPromptChars(null); 
    setPromptTokens(null);
    streamRef.current = '';
    setStreamText('');
    setLoading(Boolean(cardId));
    
    if (cardId) {
      void api.chats.list(cardId).then(result => {
        if (!active) return;
        if (isApiError(result)) { addToast('error', result.error); return; }
        setChats(result); 
        setChatId(result[0]?.id || '');
      }).catch(e => { addToast('error', String(e)); })
        .finally(() => { if (active) setLoading(false); });
    } else {
      setLoading(false);
    }
    
    return () => { active = false; };
  }, [cardId, addToast]);

  // 加载历史消息：✅ 修复了因 regexScripts 引用变化导致的无限循环
  useEffect(() => {
    const version = ++historyVersion.current;
    if (locked.current) return;
    
    setMessages([]); 
    setUsage(null); 
    setPromptChars(null); 
    setPromptTokens(null);
    streamRef.current = '';
    setStreamText('');
    
    if (!chatId) {
      setLoading(false);
      return;
    }
    
    setLoading(true);
    void api.history.get(chatId).then(result => {
      if (version !== historyVersion.current) return;
      if (isApiError(result)) { addToast('error', result.error); return; }
      setMessages(display(result));
    }).catch(e => { 
      if (version === historyVersion.current) addToast('error', String(e)); 
    }).finally(() => { 
      if (version === historyVersion.current) setLoading(false); 
    });
    
    return () => { historyVersion.current++; };
  }, [chatId, addToast, display]);

  // 组件卸载时中止所有请求
  useEffect(() => () => { abort.current?.abort(); }, []);

  // 新建对话
  const newChat = useCallback(async () => {
    if (!cardId || locked.current || loading) return;
    const current = cardId;
    locked.current = true;
    setBusy(true);
    
    try {
      const result = await api.chats.create(current);
      if (isApiError(result)) { 
        addToast('error', result.error); 
        return; 
      }
      if (selection.current.cardId !== current) return;
      
      const stamp = new Date().toLocaleTimeString('zh-CN', { hour: '2-digit', minute: '2-digit' });
      const autoTitle = `新对话 ${stamp}`;
      const renamed = await api.chats.rename(result.id, autoTitle);
      const row = !isApiError(renamed) && renamed.ok ? { ...result, title: autoTitle } : result;
      setChats(rows => [row, ...rows]); 
      setChatId(result.id);
      addToast('success', '已创建新对话');
    } catch (e) { 
      addToast('error', String(e)); 
    } finally { 
      locked.current = false; 
      setBusy(false); 
    }
  }, [cardId, loading, addToast]);

  // 导入 SillyTavern 的聊天记录（.jsonl）到当前角色
  const importChat = useCallback(async (file?: File | null) => {
    if (!file || !cardId || locked.current) return;
    const current = cardId;
    locked.current = true;
    setBusy(true);
    try {
      const data = await new Promise<string>((resolve, reject) => {
        const reader = new FileReader();
        reader.onload = () => resolve(String(reader.result).split(',')[1] || '');
        reader.onerror = () => reject(reader.error ?? new Error('读取文件失败'));
        reader.readAsDataURL(file);
      });
      const result = await api.compatibility.importChat(current, file.name, data);
      if (isApiError(result)) {
        addToast('error', result.error);
        return;
      }
      if (selection.current.cardId !== current) return;
      const rows = await api.chats.list(current);
      if (!isApiError(rows)) setChats(rows);
      setChatId(result.chat.id);
      const extra = result.skipped + result.empty;
      addToast(
        'success',
        `已导入 ${result.messages} 条消息${extra ? `，跳过 ${extra} 条（旁白/空消息/坏行）` : ''}`,
      );
    } catch (e) {
      addToast('error', `导入聊天记录失败：${e instanceof Error ? e.message : String(e)}`);
    } finally {
      locked.current = false;
      setBusy(false);
    }
  }, [cardId, addToast]);

  // 删除对话
  const deleteChat = useCallback(async (id: string) => {
    if (locked.current || !confirm('删除这个对话及全部消息？此操作不可撤销。')) return;
    const current = cardId;
    
    try {
      const result = await api.chats.delete(id);
      if (isApiError(result)) { addToast('error', result.error); return; }
      if (!result.ok) { addToast('error', '对话不存在，请刷新'); return; }
      if (selection.current.cardId !== current) return;
      
      const next = chats.filter(row => row.id !== id);
      setChats(next);
      if (selection.current.chatId === id) setChatId(next[0]?.id || '');
    } catch (e) { 
      addToast('error', String(e)); 
    }
  }, [cardId, chats, addToast]);

  // 重命名对话
  const renameChat = useCallback(async (id: string, nextTitle: string) => {
    const title = nextTitle.trim();
    if (!title) return;
    
    try {
      const result = await api.chats.rename(id, title);
      if (isApiError(result)) { addToast('error', result.error); return; }
      if (!result.ok) { addToast('error', '对话不存在，请刷新'); return; }
      
      setChats(rows => rows.map(row => row.id === id ? { ...row, title } : row));
    } catch (e) { 
      addToast('error', String(e)); 
    }
  }, [addToast]);

  // ✅ 语义化的会话切换：生成中禁止切换，防止脏数据
  const selectChat = useCallback((id: string) => {
    if (locked.current) return;
    setChatId(id);
  }, []);

  // 发送消息 / 流式生成
  const send = useCallback(async (override?: string, regenerate = false, model?: string) => {
    const text = (override ?? input).trim();
    if (!text || !cardId || locked.current || loading) return;
    
    locked.current = true;
    historyVersion.current++;
    setBusy(true);
    
    const controller = new AbortController();
    abort.current = controller;
    const currentCard = cardId;
    let active = chatId;
    let previous = messages;
    let received = false;
    // E6 断线可续：请求体和最后收到的事件号在 catch 里还要用
    let payload: ChatInput | null = null;
    const lastEventId: { value: string | null } = { value: null };
    
    const isCurrent = () => 
      selection.current.cardId === currentCard && 
      selection.current.chatId === active;
    
    try {
      // 如果没有当前对话，自动创建一个
      if (!active) {
        const result = await api.chats.create(currentCard);
        if (isApiError(result)) { addToast('error', result.error); return; }
        if (selection.current.cardId !== currentCard || controller.signal.aborted) return;
        
        active = result.id;
        selection.current.chatId = active;
        setChats(rows => [result, ...rows]); 
        setChatId(active);
        
        const history = await api.history.get(active);
        if (isApiError(history)) { addToast('error', history.error); return; }
        previous = display(history);
      }
      
      if (!isCurrent() || controller.signal.aborted) return;
      if (!regenerate) setInput('');
      
      setUsage(null); 
      setPromptChars(null); 
      setPromptTokens(null);
      setContextUsage(null);
      streamRef.current = '';
      setStreamText('');
      
      // 乐观更新 UI
      setMessages(regenerate 
        ? [...previous.slice(0, -1), { role: 'assistant', content: '' }]
        : [...previous, { role: 'user', content: text }, { role: 'assistant', content: '' }]
      );
      
      // 发起 SSE 流式请求
      payload = { 
        card: currentCard, 
        chat_id: active,
        message: text, 
        display_message: text, 
        regenerate, 
        model,
        ...contextRef.current 
      };
      const stream = await api.chat.stream(payload, controller.signal);
      
      let streamError = '';
      await consumeChatStream(stream, event => {
        if (!isCurrent()) return;
        
        if (typeof event.prompt_chars === 'number') setPromptChars(event.prompt_chars);
        if (typeof event.estimated_tokens === 'number') setPromptTokens(event.estimated_tokens);
        if (event.context) setContextUsage(event.context);
        
        if (typeof event.token === 'string') {
          received = true;
          // 只更新这一小段，历史消息数组保持不动
          streamRef.current += event.token;
          setStreamText(streamRef.current);
        }
        
        // 应用正则替换：仅在尚未收到任何 token 时，才用 raw_content/processed 作为兜底。
        // 已收到 token 时，以 token 累积为准，避免 raw_content 覆盖已累积的内容导致“只显示一个字符”。
        if (!received && (typeof event.raw_content === 'string' || typeof event.processed === 'string')) {
          streamRef.current = applyRegex(event.processed ?? event.raw_content ?? '', regexRef.current);
          setStreamText(streamRef.current);
        }
        
        if (typeof event.usage?.total_tokens === 'number') setUsage(event.usage.total_tokens);
        if (event.error) streamError = event.error;
      }, lastEventId);
      
      if (streamError) throw new Error(streamError);
      if (isCurrent()) {
        addToast('success', '回复已保存');
        // 流结束后静默拉一次带 id 的历史，让编辑/删除/回溯可用
        void api.history.get(active).then(rows => {
          if (!isApiError(rows) && isCurrent()) setMessages(display(rows));
        }).catch(() => {});
        setStreamText('');
        streamRef.current = '';
      }
      
    } catch (e) {
      if (isCurrent()) {
        if ((e as Error).name === 'AbortError') addToast('info', '已停止生成');
        else {
          // E6 断线可续：已经收到过内容、也记过事件号，就先按断点补尾巴，
          // 而不是把半截回复当失败扔掉。
          const resumeId = lastEventId.value;
          if (received && resumeId && payload) {
            try {
              const resumeStream = await api.chat.stream(
                payload,
                controller.signal,
                { 'Last-Event-ID': resumeId },
              );
              let resumeError = '';
              await consumeChatStream(resumeStream, event => {
                if (!isCurrent()) return;
                if (typeof event.token === 'string') {
                  streamRef.current += event.token;
                  setStreamText(streamRef.current);
                }
                if (typeof event.usage?.total_tokens === 'number') setUsage(event.usage.total_tokens);
                if (event.error) resumeError = event.error;
              });
              if (resumeError) throw new Error(resumeError);
              if (isCurrent()) {
                addToast('success', '已续上，回复保存完整');
                void api.history.get(active).then(rows => {
                  if (!isApiError(rows) && isCurrent()) setMessages(display(rows));
                }).catch(() => {});
              }
              setStreamText('');
              streamRef.current = '';
              return; // 续传成功：整条回复完好，跳过下面的报错提示
            } catch (e2) {
              if (isCurrent()) addToast('error', `续传失败，回复可能不完整：${String(e2)}`);
              // 补不上就保当前已经显示出来的部分
              if (received && streamRef.current) {
                const partial = streamRef.current;
                setMessages(rows => rows.map((m, i) =>
                  i === rows.length - 1 ? { ...m, content: partial } : m));
              }
              setStreamText('');
              streamRef.current = '';
              return;
            }
          }
          addToast('error', String(e));
        }
        
        // 已经流出了一部分：留在气泡里，别凭空消失
        if (received && streamRef.current) {
          const partial = streamRef.current;
          setMessages(rows => rows.map((m, i) =>
            i === rows.length - 1 ? { ...m, content: partial } : m));
        } else if (!received) { 
          setMessages(previous); 
          if (!regenerate) setInput(text); 
        }
        setStreamText('');
        streamRef.current = '';
      }
    } finally {
      locked.current = false; 
      setBusy(false);
      if (abort.current === controller) abort.current = null;
    }
  }, [cardId, chatId, input, loading, messages, addToast, display]);

  // 重新生成最后一条回复（先把旧回复存进回溯池）
  const regenerate = useCallback(() => {
    const user = messages.at(-2);
    const last = messages.at(-1);
    if (user?.role === 'user' && last?.role === 'assistant') {
      if (last.id && last.content.trim()) {
        const key = String(last.id);
        const list = swipes[key] || [];
        saveSwipes({ ...swipes, [key]: [...list, last.content].slice(-8) });
      }
      void send(user.content, true);
    }
  }, [messages, send, swipes, saveSwipes]);

  // 编辑单条消息
  const editMessage = useCallback(async (id: number, content: string): Promise<boolean> => {
    const next = content.trim();
    if (!next || !chatId) return false;
    try {
      const r = await api.messages.update(chatId, id, next);
      if (isApiError(r) || !r.ok) {
        addToast('error', isApiError(r) ? r.error : '保存失败');
        return false;
      }
      setMessages(rows => rows.map(m => m.id === id ? { ...m, content: next } : m));
      addToast('success', '已修改这条消息');
      return true;
    } catch (e) {
      addToast('error', String(e));
      return false;
    }
  }, [chatId, addToast]);

  // 删除单条消息
  const deleteMessage = useCallback(async (id: number): Promise<boolean> => {
    if (!chatId) return false;
    try {
      const r = await api.messages.remove(chatId, id);
      if (isApiError(r) || !r.ok) {
        addToast('error', isApiError(r) ? r.error : '删除失败');
        return false;
      }
      setMessages(rows => rows.filter(m => m.id !== id));
      addToast('success', '已删除这条消息');
      return true;
    } catch (e) {
      addToast('error', String(e));
      return false;
    }
  }, [chatId, addToast]);

  // 切回被替换掉的旧回复（回溯一条）
  const cycleSwipe = useCallback((id: number) => {
    if (!chatId) return;
    const key = String(id);
    const list = swipes[key] || [];
    if (!list.length) return;
    const current = messages.find(m => m.id === id)?.content ?? '';
    const pick = list[list.length - 1];
    saveSwipes({ ...swipes, [key]: [...list.slice(0, -1), current].slice(-8) });
    setMessages(rows => rows.map(m => m.id === id ? { ...m, content: pick } : m));
    void api.messages.update(chatId, id, pick).catch(() => {});
  }, [chatId, messages, swipes, saveSwipes]);

  const swipeCount = useCallback(
    (id: number) => (swipes[String(id)] || []).length,
    [swipes],
  );

  // 导出单条会话为 SillyTavern 风格的 jsonl
  const exportChat = useCallback(async (id: string, title: string) => {
    try {
      const rows = await api.history.get(id);
      if (isApiError(rows)) { addToast('error', rows.error); return; }
      if (!rows.length) { addToast('info', '这段对话还没有消息'); return; }
      const body = rows
        .map(m => JSON.stringify({ role: m.role, content: m.content, created_at: m.created_at }))
        .join('\n');
      const blob = new Blob([body], { type: 'application/x-ndjson;charset=utf-8' });
      const url = URL.createObjectURL(blob);
      const a = document.createElement('a');
      a.href = url;
      a.download = `${(title || '对话').replace(/[\\/:*?"<>|]/g, '_')}.jsonl`;
      document.body.appendChild(a);
      a.click();
      a.remove();
      setTimeout(() => URL.revokeObjectURL(url), 1000);
      addToast('success', `已导出 ${rows.length} 条消息`);
    } catch (e) {
      addToast('error', String(e));
    }
  }, [addToast]);

  return {
    data: { 
      chats, chatId, messages, input, busy, loading, 
      usage, promptChars, promptTokens, contextUsage, streamText, abort 
    },
    actions: { 
      setInput, newChat, deleteChat, renameChat, selectChat, send, regenerate,
      editMessage, deleteMessage, cycleSwipe, swipeCount, exportChat, importChat,
    },
    status: {
      isLoading: busy || loading,
      error: null,
      success: null,
    },
  };
}