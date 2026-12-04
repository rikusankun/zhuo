import React, { useMemo, useState } from 'react';
import { Brain, RefreshCw, Search, Trash2 } from 'lucide-react';
import type { Memory } from '../../api/client';

export type MemoryPanelProps = {
  memories: Memory[];
  memoryTotal: number;
  memoryUncertain: number;
  messagesLength: number;
  loadMemory: () => void;
  removeMemory?: (id: number) => void;
  stateText: string;
  setStateText: (text: string) => void;
  saveState: () => void;
};

type Filter = 'all' | 'high' | 'mid';

const dayLabel = (created: string) => {
  const day = (created || '').slice(0, 10);
  if (!/^\d{4}-\d{2}-\d{2}$/.test(day)) return '更早';
  const now = new Date();
  const pad = (n: number) => String(n).padStart(2, '0');
  const today = `${now.getFullYear()}-${pad(now.getMonth() + 1)}-${pad(now.getDate())}`;
  const d = new Date(`${day}T00:00:00`);
  const y = new Date(now.getFullYear(), now.getMonth(), now.getDate() - 1);
  const yesterday = `${y.getFullYear()}-${pad(y.getMonth() + 1)}-${pad(y.getDate())}`;
  if (day === today) return '今天';
  if (day === yesterday) return '昨天';
  return `${d.getMonth() + 1} 月 ${d.getDate()} 日`;
};

export function MemoryPanel({ memories, memoryTotal, memoryUncertain, messagesLength, loadMemory, removeMemory, stateText, setStateText, saveState }: MemoryPanelProps) {
  const [query, setQuery] = useState('');
  const [filter, setFilter] = useState<Filter>('all');

  const groups = useMemo(() => {
    const q = query.trim();
    const matched = q ? memories.filter(x => (x.display ?? x.summary).includes(q)) : memories;
    const list = filter === 'all' ? matched : matched.filter(x => (x.confidence ?? 'high') === filter);
    // 待确认的单独成组，放在最上面：归属没核实过，看的时候得先知道
    const unsure = list.filter(x => x.confidence === 'mid');
    const rest = list.filter(x => x.confidence !== 'mid');
    const map = new Map<string, Memory[]>();
    for (const m of rest) {
      const key = dayLabel(m.created_at);
      map.set(key, [...(map.get(key) || []), m]);
    }
    return { list, unsure, entries: [...map.entries()] };
  }, [memories, query, filter]);

  const counts = useMemo(() => {
    const mid = memoryUncertain;
    return { all: memoryTotal, high: Math.max(0, memoryTotal - mid), mid };
  }, [memoryTotal, memoryUncertain]);

  return (
    <div className="panel-scroll form-stack">
      <div className="metric-row">
        <div><span>长期记忆</span><strong>{memoryTotal}</strong></div>
        <div><span>当前消息</span><strong>{messagesLength}</strong></div>
      </div>
      <div className="panel-section-title split">
        <span><Brain size={14} />记忆库{memoryTotal > memories.length ? `（已显示 ${memories.length} 条）` : ''}</span>
        <button onClick={loadMemory}><RefreshCw size={14} />刷新</button>
      </div>
      <div className="memory-tools">
        <label className="memory-search">
          <Search size={13} />
          <input value={query} onChange={e => setQuery(e.target.value)} placeholder="搜索记忆内容…" />
        </label>
        {query.trim() && <span className="memory-hit">{groups.list.length} 条匹配</span>}
      </div>
      <div className="memory-filters">
        {([['all', '全部'], ['high', '高置信'], ['mid', '待确认']] as [Filter, string][]).map(([key, label]) => (
          <button
            key={key}
            type="button"
            className={`memory-filter ${filter === key ? 'active' : ''} ${key === 'mid' && counts.mid ? 'warn' : ''}`}
            onClick={() => setFilter(key)}
          >
            {label}<em>{counts[key]}</em>
          </button>
        ))}
      </div>
      <div className="memory-list">
        {groups.unsure.length > 0 && (
          <div className="memory-group">
            <div className="memory-day unsure">待确认<em>{groups.unsure.length} 条 · 主体或对象没在原文出现</em></div>
            {groups.unsure.map(x => (
              <div className="memory-item unsure" key={x.id}>
                <p>{x.display ?? x.summary}<span className="memory-tag">待确认</span></p>
                <small>{x.source_round ? `自动提取 #${x.source_round}` : '手动添加'} · {x.created_at.slice(11, 16)}</small>
                {removeMemory && (
                  <button className="memory-del" title="删除这条记忆" aria-label="删除这条记忆" onClick={() => removeMemory(x.id)}>
                    <Trash2 size={13} />
                  </button>
                )}
              </div>
            ))}
          </div>
        )}
        {groups.entries.map(([day, items]) => (
          <div className="memory-group" key={day}>
            <div className="memory-day">{day}<em>{items.length} 条</em></div>
            {items.map(x => (
              <div className="memory-item" key={x.id}>
                <p>{x.display ?? x.summary}</p>
                <small>{x.source_round ? `自动提取 #${x.source_round}` : '手动添加'} · {x.created_at.slice(11, 16)}</small>
                {removeMemory && (
                  <button className="memory-del" title="删除这条记忆" aria-label="删除这条记忆" onClick={() => removeMemory(x.id)}>
                    <Trash2 size={13} />
                  </button>
                )}
              </div>
            ))}
          </div>
        ))}
        {!groups.list.length && <Empty icon={<Brain size={16} />} text={query.trim() ? '没有匹配的记忆' : filter === 'mid' ? '没有待确认的记忆' : '还没有长期记忆'} />}
      </div>
      <div className="panel-section-title">角色状态</div>
      <textarea className="code-editor" rows={8} value={stateText} onChange={e => setStateText(e.target.value)} />
      <button className="secondary wide" onClick={saveState}>保存角色状态</button>
    </div>
  );
}

function Empty({ icon, text }: { icon: React.ReactNode; text: string }) {
  return <div className="panel-empty compact">{icon}<p>{text}</p></div>;
}
