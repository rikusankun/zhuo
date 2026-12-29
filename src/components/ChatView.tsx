import React from 'react';
import { Bot, Check, Copy, History, Pencil, Plus, RefreshCw, Trash2, X } from 'lucide-react';
import type { Card, Message } from '../api/client';
import { usePersona } from '../hooks/useConnectionContext';
import ErrorBoundary from './ErrorBoundary';

export type ChatViewProps = {
  messages: Message[];
  card: Card | undefined;
  busy: boolean;
  loading: boolean;
  /** 正在流入的文字；和历史分开存，避免每个 token 重渲染全部消息 */
  streaming: string;
  cardId: string;
  newChat: () => void;
  regenerate: () => void;
  onEdit: (id: number, content: string) => Promise<boolean>;
  onDelete: (id: number) => void;
  onSwipe: (id: number) => void;
  swipeCount: (id: number) => number;
};

const initials = (name: string) => name.trim().slice(0, 1).toUpperCase() || 'AI';

// 库里存的是 UTC（datetime('now')），显示时转本地时间
const timeOf = (iso?: string) => {
  if (!iso) return '';
  const d = new Date(`${iso.replace(' ', 'T')}Z`);
  if (Number.isNaN(d.getTime())) return iso.slice(11, 16);
  return d.toLocaleTimeString('zh-CN', { hour: '2-digit', minute: '2-digit', hour12: false });
};

/** 一屏最多渲染多少条；再往前的折叠起来，点一下才展开 */
const WINDOW = 60;

type RowProps = {
  message: Message;
  index: number;
  isLast: boolean;
  isEditing: boolean;
  draft: string;
  partnerName: string;
  personaName: string;
  oldVersions: number;
  busy: boolean;
  loading: boolean;
  regenerate: () => void;
  onStartEdit: (index: number, draft: string) => void;
  onDraftChange: (index: number, draft: string) => void;
  onCancelEdit: () => void;
  onCommitEdit: (id: number | undefined) => void;
  onDelete: (id: number) => void;
  onSwipe: (id: number) => void;
};

const MessageRow = React.memo(function MessageRow({
  message: m,
  index: i,
  isLast,
  isEditing,
  draft,
  partnerName,
  personaName,
  oldVersions,
  busy,
  loading,
  regenerate,
  onStartEdit,
  onDraftChange,
  onCancelEdit,
  onCommitEdit,
  onDelete,
  onSwipe,
}: RowProps) {
  return (
    <article className={`message ${m.role}`}>
      <span className={`avatar ${m.role === 'user' ? 'user' : ''}`}>
        {m.role === 'user' ? initials(personaName) : initials(partnerName)}
      </span>
      <div className="message-body">
        <div className="message-meta">
          <strong>{m.role === 'user' ? personaName : partnerName}</strong>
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
              value={draft}
              autoFocus
              rows={Math.min(12, Math.max(3, draft.split('\n').length))}
              onChange={e => onDraftChange(i, e.target.value)}
              onKeyDown={e => {
                if (e.key === 'Escape') onCancelEdit();
                if (e.key === 'Enter' && (e.ctrlKey || e.metaKey)) { e.preventDefault(); onCommitEdit(m.id); }
              }}
            />
            <div className="msg-editor-actions">
              <button className="ghost" onClick={onCancelEdit}><X size={13} />取消</button>
              <button className="primary sm" onClick={() => onCommitEdit(m.id)}><Check size={13} />保存（Ctrl+Enter）</button>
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
              <button title="编辑这条" aria-label="编辑这条" onClick={() => onStartEdit(i, m.content)}>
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
});

/** 一条消息渲染崩了，只占掉这一条的位置，不拖垮整页（数据还在库里） */
function BrokenMessage({ partnerName }: { partnerName: string }) {
  return (
    <article className="message assistant">
      <span className="avatar">{initials(partnerName)}</span>
      <div className="message-body">
        <div className="message-meta">
          <strong>{partnerName}</strong>
          <span>角色</span>
        </div>
        <div className="message-content broken-msg">这条消息渲染出错了（内容还在库里，刷新可恢复）。</div>
      </div>
    </article>
  );
}

export function ChatView({
  messages,
  card,
  busy,
  loading,
  streaming,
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
  const [limit, setLimit] = React.useState(WINDOW);
  const pendingScroll = React.useRef<{ top: number; height: number } | null>(null);

  // 只在新增消息时吸附到底部，避免编辑态或回看时被打断
  const lastCount = React.useRef(0);
  React.useEffect(() => {
    if (messages.length !== lastCount.current) {
      lastCount.current = messages.length;
      log.current?.scrollTo({ top: log.current.scrollHeight, behavior: 'smooth' });
    }
  }, [messages]);

  // 展开更早的消息时，补偿滚动位置，视线别跳
  React.useLayoutEffect(() => {
    const box = log.current;
    const saved = pendingScroll.current;
    if (!box || !saved) return;
    pendingScroll.current = null;
    box.scrollTop = box.scrollHeight - saved.top - box.clientHeight + saved.height;
  }, [limit]);

  const start = Math.max(0, messages.length - limit);
  const hidden = start;

  const saveEdit = async (id: number | undefined) => {
    if (!editing || !id) return;
    const ok = await onEdit(id, editing.draft);
    if (ok) setEditing(null);
  };

  const startEdit = React.useCallback((index: number, draft: string) => {
    setEditing({ index, draft });
  }, []);
  const draftChange = React.useCallback((index: number, draft: string) => {
    setEditing({ index, draft });
  }, []);
  const cancelEdit = React.useCallback(() => setEditing(null), []);

  const partnerName = card?.name || '';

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

      {hidden > 0 && (
        <button
          className="ghost show-earlier"
          onClick={() => {
            const box = log.current;
            if (box) pendingScroll.current = { top: box.scrollHeight, height: box.scrollTop };
            setLimit(v => v + Math.max(WINDOW * 2, hidden));
          }}
        >
          <History size={14} />展开更早的 {hidden} 条
        </button>
      )}

      {messages.slice(start).map((m, offset) => {
        const i = start + offset;
        const isLast = i === messages.length - 1;
        // 已经开始流入文字：占位气泡让位给下面的流式气泡，避免出现两个空壳
        if (busy && isLast && !m.content && m.role === 'assistant' && streaming) return null;
        return (
          <ErrorBoundary key={m.id ?? `live-${i}`} fallback={<BrokenMessage partnerName={partnerName} />}>
            <MessageRow
              message={m}
              index={i}
              isLast={isLast}
              isEditing={editing?.index === i}
              draft={editing?.index === i ? editing.draft : ''}
              partnerName={partnerName}
              personaName={persona.name}
              oldVersions={m.id ? swipeCount(m.id) : 0}
              busy={busy}
              loading={loading}
              regenerate={regenerate}
              onStartEdit={startEdit}
              onDraftChange={draftChange}
              onCancelEdit={cancelEdit}
              onCommitEdit={id => void saveEdit(id)}
              onDelete={onDelete}
              onSwipe={onSwipe}
            />
          </ErrorBoundary>
        );
      })}

      {/* 正在流入的回复单独成条，只有它在变 */}
      {busy && !!streaming && (
        <article className="message assistant streaming">
          <span className="avatar">{initials(partnerName)}</span>
          <div className="message-body">
            <div className="message-meta">
              <strong>{partnerName}</strong>
              <span>角色</span>
            </div>
            <div className="message-content">
              {streaming}
              <span className="caret" />
            </div>
          </div>
        </article>
      )}
    </div>
  );
}
