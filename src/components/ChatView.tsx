import React from 'react';
import { Bot, Check, Copy, History, Pencil, Plus, RefreshCw, Trash2, X } from 'lucide-react';
import type { Card, Message } from '../api/client';
import { usePersona } from '../hooks/useConnectionContext';

export type ChatViewProps = {
  messages: Message[];
  card: Card | undefined;
  busy: boolean;
  loading: boolean;
  cardId: string;
  newChat: () => void;
  regenerate: () => void;
  onEdit: (id: number, content: string) => Promise<boolean>;
  onDelete: (id: number) => void;
  onSwipe: (id: number) => void;
  swipeCount: (id: number) => number;
};

export function ChatView({
  messages,
  card,
  busy,
  loading,
  cardId,
  newChat,
  regenerate,
  onEdit,
  onDelete,
  onSwipe,
  swipeCount,
}: ChatViewProps) {
  const { persona } = usePersona();
  const log = React.useRef<HTMLDivElement>(null);
  const [editing, setEditing] = React.useState<{ index: number; draft: string } | null>(null);
  const initials = (name: string) => name.trim().slice(0, 1).toUpperCase() || 'AI';

// 库里存的是 UTC（datetime('now')），显示时转本地时间
const timeOf = (iso?: string) => {
  if (!iso) return '';
  const d = new Date(`${iso.replace(' ', 'T')}Z`);
  if (Number.isNaN(d.getTime())) return iso.slice(11, 16);
  return d.toLocaleTimeString('zh-CN', { hour: '2-digit', minute: '2-digit', hour12: false });
};

  // 只在新增消息时吸附到底部，避免编辑态或回看时被打断
  const lastCount = React.useRef(0);
  React.useEffect(() => {
    if (messages.length !== lastCount.current) {
      lastCount.current = messages.length;
      log.current?.scrollTo({ top: log.current.scrollHeight, behavior: 'smooth' });
    }
  }, [messages]);

  const saveEdit = async (id: number | undefined) => {
    if (!editing || !id) return;
    const ok = await onEdit(id, editing.draft);
    if (ok) setEditing(null);
  };

  return (
    <div className="conversation" ref={log}>
      {!messages.length && (
        <div className="empty-chat">
          <div className="empty-orbit"><Bot size={34} /></div>
          <h1>和 {card?.name || '角色'} 开始故事</h1>
          <p>开场白、Persona 与世界信息会自动进入上下文。</p>
          <button disabled={busy || loading || !cardId} onClick={newChat}>
            <Plus size={17} />新建对话
          </button>
        </div>
      )}

      {messages.map((m, i) => {
        const isLast = i === messages.length - 1;
        const isEditing = editing?.index === i;
        const oldVersions = m.id ? swipeCount(m.id) : 0;
        return (
          <article key={m.id ?? `live-${i}`} className={`message ${m.role}`}>
            <span className={`avatar ${m.role === 'user' ? 'user' : ''}`}>
              {m.role === 'user' ? initials(persona.name) : initials(card?.name || '')}
            </span>
            <div className="message-body">
              <div className="message-meta">
                <strong>{m.role === 'user' ? persona.name : card?.name}</strong>
                <span>{m.role === 'user' ? 'Persona' : '角色'}</span>
                {m.created_at && <em className="msg-time">{timeOf(m.created_at)}</em>}
                {!!oldVersions && (
                  <button className="swipe-chip" title="回看上一条被替换的回复" onClick={() => m.id && onSwipe(m.id)}>
                    <History size={12} />{oldVersions} 个旧版本
                  </button>
                )}
              </div>

              {isEditing ? (
                <div className="msg-editor">
                  <textarea
                    value={editing.draft}
                    autoFocus
                    rows={Math.min(12, Math.max(3, editing.draft.split('\n').length))}
                    onChange={e => setEditing({ index: i, draft: e.target.value })}
                    onKeyDown={e => {
                      if (e.key === 'Escape') setEditing(null);
                      if (e.key === 'Enter' && (e.ctrlKey || e.metaKey)) { e.preventDefault(); void saveEdit(m.id); }
                    }}
                  />
                  <div className="msg-editor-actions">
                    <button className="ghost" onClick={() => setEditing(null)}><X size={13} />取消</button>
                    <button className="primary sm" onClick={() => void saveEdit(m.id)}><Check size={13} />保存（Ctrl+Enter）</button>
                  </div>
                </div>
              ) : (
                <div className="message-content">
                  {m.content || (busy && isLast ? <span className="typing"><i /><i /><i /></span> : '')}
                </div>
              )}

              {m.content && !isEditing && (
                <div className="message-actions">
                  <button title="复制" aria-label="复制" onClick={() => navigator.clipboard.writeText(m.content)}>
                    <Copy size={14} />
                  </button>
                  {m.id && (
                    <button title="编辑这条" aria-label="编辑这条" onClick={() => setEditing({ index: i, draft: m.content })}>
                      <Pencil size={13} />
                    </button>
                  )}
                  {m.id && (
                    <button
                      title="删除这条"
                      aria-label="删除这条"
                      className="danger"
                      onClick={() => {
                        if (window.confirm('删除这条消息？剧情里它会消失，但记忆不会自动回滚。')) onDelete(m.id!);
                      }}
                    >
                      <Trash2 size={13} />
                    </button>
                  )}
                  {m.role === 'assistant' && isLast && (
                    <button title="重生成" aria-label="重生成" disabled={busy || loading} onClick={regenerate}>
                      <RefreshCw size={14} />
                    </button>
                  )}
                </div>
              )}
            </div>
          </article>
        );
      })}
    </div>
  );
}
