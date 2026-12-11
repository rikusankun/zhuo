import { useEffect, useRef, useState } from 'react';
import { Download, MessageCircle, Pencil, Plus, Trash2, Upload } from 'lucide-react';
import type { Chat } from '../api/client';

export type ChatListProps = {
  chats: Chat[];
  chatId: string;
  selectChat: (id: string) => void;
  busy: boolean;
  cardId: string;
  newChat: () => void;
  deleteChat: (id: string) => void;
  renameChat: (id: string, title: string) => void;
  exportChat: (id: string, title: string) => void;
  importChat: (file?: File | null) => Promise<void>;
};

export function ChatList({
  chats,
  chatId,
  selectChat,
  busy,
  cardId,
  newChat,
  deleteChat,
  renameChat,
  exportChat,
  importChat,
}: ChatListProps) {
  const [editingId, setEditingId] = useState<string | null>(null);
  const [draft, setDraft] = useState('');
  const cancelRef = useRef(false);
  const inputRef = useRef<HTMLInputElement>(null);
  const chatFileRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    if (editingId) inputRef.current?.select();
  }, [editingId]);

  const startEdit = (chat: Chat) => {
    if (busy) return;
    cancelRef.current = false;
    setDraft(chat.title);
    setEditingId(chat.id);
  };

  const commit = (id: string, current: string) => {
    if (cancelRef.current) {
      cancelRef.current = false;
      setEditingId(null);
      return;
    }
    const next = draft.trim();
    setEditingId(null);
    if (next && next !== current) renameChat(id, next);
  };

  return (
    <>
      <div className="section-label">
        <span>对话</span>
        <div className="section-actions">
          <button
            title={cardId ? '导入 SillyTavern 聊天记录 (.jsonl)' : '先选一个角色，再导入聊天记录'}
            disabled={busy || !cardId}
            onClick={() => chatFileRef.current?.click()}
          >
            <Upload size={15} />
          </button>
          <button disabled={busy || !cardId} onClick={() => newChat()}><Plus size={15} /></button>
        </div>
      </div>
      <input
        ref={chatFileRef}
        hidden
        type="file"
        accept=".jsonl,application/jsonl,application/json,text/plain"
        onChange={e => { void importChat(e.target.files?.[0]); e.currentTarget.value = ''; }}
      />
      <div className="chat-list">
        {chats.map(x => (
          <div key={x.id} className={`chat-row ${chatId === x.id ? 'selected' : ''}`}>
            {editingId === x.id ? (
              <input
                ref={inputRef}
                className="chat-rename"
                value={draft}
                onChange={e => setDraft(e.target.value)}
                onBlur={() => commit(x.id, x.title)}
                onKeyDown={e => {
                  if (e.key === 'Enter') { e.preventDefault(); e.currentTarget.blur(); }
                  if (e.key === 'Escape') { cancelRef.current = true; e.currentTarget.blur(); }
                }}
              />
            ) : (
              <button disabled={busy} onDoubleClick={() => startEdit(x)} onClick={() => { selectChat(x.id); }}>
                <MessageCircle size={15} /><span>{x.title}</span>
              </button>
            )}
            {editingId !== x.id && (
              <button className="row-rename" disabled={busy} title="重命名对话" onClick={() => startEdit(x)}><Pencil size={13} /></button>
            )}
            <button className="row-export" disabled={busy} title="导出为 jsonl" aria-label="导出对话" onClick={() => exportChat(x.id, x.title)}><Download size={13} /></button>
            <button className="row-delete" disabled={busy} title="删除对话" onClick={() => deleteChat(x.id)}><Trash2 size={14} /></button>
          </div>
        ))}
        {!chats.length && <button className="empty-cta" disabled={busy || !cardId} onClick={() => newChat()}><Plus size={16} />开始第一段对话</button>}
      </div>
    </>
  );
}
