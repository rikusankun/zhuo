import React from 'react';
import { Bot, Check, Copy, History, Pencil, Plus, RefreshCw, Trash2, X } from 'lucide-react';
import type { Card, EntityNote, Message } from '../api/client';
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
  /** H2 溯源：当前会话的实体笔记。回复里出现这些名字时，名字可以点开笔记。 */
  notes?: EntityNote[];
};

const initials = (name: string) => name.trim().slice(0, 1).toUpperCase() || 'AI';

// 库里存的是 UTC（datetime('now')），显示时转本地时间
const timeOf = (iso?: string) => {
  if (!iso) return '';
  const d = new Date(`${iso.replace(' ', 'T')}Z`);
  if (Number.isNaN(d.getTime())) return iso.slice(11, 16);
  return d.toLocaleTimeString('zh-CN', { hour: '2-digit', minute: '2-digit', hour12: false });
};

/** offsets 是每条的累计起点（升序）。返回最后一个起点 <= v 的下标。 */
function lowerBound(offsets: number[], v: number): number {
  let lo = 0;
  let hi = offsets.length - 1;
  while (lo < hi) {
    const mid = (lo + hi + 1) >> 1;
    if (offsets[mid] <= v) lo = mid;
    else hi = mid - 1;
  }
  return lo;
}

/**
 * H2 溯源：把回复正文里的实体名渲染成可点的标签。
 * 只认笔记里真实存在的名字，别的字一个都不动。
 */
function Mentioned({
  text,
  notes,
  onOpen,
}: {
  text: string;
  notes: EntityNote[];
  onOpen: (name: string) => void;
}) {
  const names = React.useMemo(() => {
    const seen = new Set<string>();
    for (const n of notes) {
      const name = n.name.trim();
      if (name.length >= 2) seen.add(name);
    }
    return [...seen].sort((a, b) => b.length - a.length);
  }, [notes]);
  if (!names.length) return <>{text}</>;

  const hits: { at: number; len: number; name: string }[] = [];
  for (const name of names) {
    let at = text.indexOf(name);
    while (at !== -1) {
      hits.push({ at, len: name.length, name });
      at = text.indexOf(name, at + name.length);
    }
  }
  if (!hits.length) return <>{text}</>;
  hits.sort((a, b) => a.at - b.at || b.len - a.len);

  const out: React.ReactNode[] = [];
  let cursor = 0;
  let key = 0;
  for (const h of hits) {
    if (h.at < cursor) continue; // 长名优先，重叠的短名跳过
    if (h.at > cursor) out.push(text.slice(cursor, h.at));
    out.push(
      <button key={key++} className="mention" title={`打开笔记「${h.name}」`} onClick={() => onOpen(h.name)}>
        {h.name}
      </button>,
    );
    cursor = h.at + h.len;
  }
  if (cursor < text.length) out.push(text.slice(cursor));
  return <>{out}</>;
}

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
  notes: EntityNote[];
  onOpenNote: (name: string) => void;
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
  notes,
  onOpenNote,
}: RowProps) {
  const isAssistant = m.role !== 'user';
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
            {m.content ? (
              isAssistant ? (
                <Mentioned text={m.content} notes={notes} onOpen={onOpenNote} />
              ) : (
                m.content
              )
            ) : (
              (busy && isLast ? <span className="typing"><i /><i /><i /></span> : '')
            )}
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

/** 正在流入的回复：占位气泡让位给它，随着 token 长高（虚拟列表量出真实高度）。 */
function StreamingRow({ partnerName, text }: { partnerName: string; text: string }) {
  return (
    <article className="message assistant streaming">
      <span className="avatar">{initials(partnerName)}</span>
      <div className="message-body">
        <div className="message-meta">
          <strong>{partnerName}</strong>
          <span>角色</span>
        </div>
        <div className="message-content">
          {text}
          <span className="caret" />
        </div>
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
  notes = [],
}: ChatViewProps) {
  const { persona } = usePersona();
  const log = React.useRef<HTMLDivElement>(null);
  const [editing, setEditing] = React.useState<{ index: number; draft: string } | null>(null);
  const [openNote, setOpenNote] = React.useState<EntityNote | null>(null);

  // ---- H4 虚拟滚动：只渲染可视区附近的行 ----
  // 每条消息量出来的真实高度（长文、编辑中、流式中都会变，变了就重排）
  const [heights, setHeights] = React.useState<number[]>([]);
  const measure = React.useRef(new Map<number, HTMLDivElement>());
  const scrollRaf = React.useRef(0);
  const [range, setRange] = React.useState({ top: 0, height: 800 });

  // 没量过的行用已量行的平均高度估算；全没量过先按 130px 估
  const average = React.useMemo(() => {
    const measured = heights.filter(h => h > 0);
    return measured.length
      ? measured.reduce((a, b) => a + b, 0) / measured.length
      : 130;
  }, [heights]);

  // 每条消息的累计起点（升序），最后一位是总高
  const offsets = React.useMemo(() => {
    const list = new Array<number>(messages.length + 1);
    let acc = 0;
    for (let i = 0; i < messages.length; i++) {
      list[i] = acc;
      acc += heights[i] && heights[i] > 0 ? heights[i] : average;
    }
    list[messages.length] = acc;
    return { list, total: acc };
  }, [messages.length, heights, average]);

  // 可视区：上下各多渲染 6 条当缓冲，滚快一点也不露白
  const overscan = 6;
  const first = messages.length
    ? Math.max(0, lowerBound(offsets.list, range.top) - overscan)
    : 0;
  const last = messages.length
    ? Math.min(messages.length, lowerBound(offsets.list, range.top + range.height) + overscan + 1)
    : 0;

  // 渲染完后量一量这轮画出来的行，高度变了就重排一次（收敛后不再动）
  React.useLayoutEffect(() => {
    let changed = false;
    const next = heights.slice();
    for (let i = first; i < last; i++) {
      const el = measure.current.get(i);
      if (!el) continue;
      const h = el.offsetHeight;
      if (h > 0 && next[i] !== h) {
        next[i] = h;
        changed = true;
      }
    }
    if (changed) setHeights(next);
  });

  const onScroll = React.useCallback(() => {
    if (scrollRaf.current) return;
    scrollRaf.current = requestAnimationFrame(() => {
      scrollRaf.current = 0;
      const el = log.current;
      if (!el) return;
      setRange({ top: el.scrollTop, height: el.clientHeight });
    });
  }, []);

  // 只在新增消息时吸附到底部，避免编辑态或回看时被打断
  const lastCount = React.useRef(0);
  React.useEffect(() => {
    if (messages.length !== lastCount.current) {
      lastCount.current = messages.length;
      const el = log.current;
      if (el) el.scrollTo({ top: el.scrollHeight, behavior: 'smooth' });
    }
  }, [messages.length]);

  // 容器高度第一次量出来后，把可视区高度对准它（初始按 800 估）
  React.useEffect(() => {
    const el = log.current;
    if (el) setRange(r => ({ ...r, height: el.clientHeight }));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const openNoteByName = React.useCallback(
    (name: string) => {
      setOpenNote(notes.find(n => n.name === name) ?? null);
    },
    [notes],
  );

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
    <div className="conversation" ref={log} onScroll={onScroll}>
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

      <div className="vlist" style={{ height: offsets.total }}>
        {messages.slice(first, last).map((m, offset) => {
          const i = first + offset;
          const isLast = i === messages.length - 1;
          // 已经开始流入文字：占位气泡让位给流式气泡，避免出现两个空壳
          const showStreaming =
            busy && isLast && !m.content && m.role === 'assistant' && !!streaming;
          return (
            <div
              key={m.id ?? `live-${i}`}
              className="vrow"
              style={{ transform: `translateY(${offsets.list[i]}px)` }}
              ref={el => {
                if (el) measure.current.set(i, el);
                else measure.current.delete(i);
              }}
            >
              <ErrorBoundary fallback={<BrokenMessage partnerName={partnerName} />}>
                {showStreaming ? (
                  <StreamingRow partnerName={partnerName} text={streaming} />
                ) : (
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
                    notes={notes}
                    onOpenNote={openNoteByName}
                  />
                )}
              </ErrorBoundary>
            </div>
          );
        })}
      </div>

      {/* H2 溯源：点名字打开的笔记（「角色/苏菲.md」的只读视图） */}
      {openNote && (
        <div className="sheet-backdrop note-backdrop" onClick={() => setOpenNote(null)}>
          <div
            className="note-viewer"
            role="dialog"
            aria-modal="true"
            aria-label="实体笔记"
            onClick={e => e.stopPropagation()}
          >
            <div className="note-viewer-head">
              <strong>{openNote.category}/{openNote.name}.md</strong>
              <button onClick={() => setOpenNote(null)}><X size={16} /></button>
            </div>
            <div className="note-viewer-body">
              {openNote.memory.map((line, n) => (
                <div key={`m${n}`} className="note-line">
                  <em>第 {n + 1} 条</em>
                  <span>{line}</span>
                </div>
              ))}
              {openNote.pending.map((line, n) => (
                <div key={`p${n}`} className="note-line pending">
                  <em>待确认 {n + 1}</em>
                  <span>{line}</span>
                </div>
              ))}
              {!openNote.memory.length && !openNote.pending.length && (
                <p className="note-empty">这篇笔记还没有内容</p>
              )}
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
