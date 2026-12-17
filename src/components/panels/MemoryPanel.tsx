import React, { useMemo, useState } from 'react';
import { Brain, Check, Download, RefreshCw, Search, Trash2 } from 'lucide-react';
import type { DoctorReport, EntityNote, Memory } from '../../api/client';

export type MemoryPanelProps = {
  memories: Memory[];
  memoryTotal: number;
  memoryUncertain: number;
  messagesLength: number;
  loadMemory: () => void;
  removeMemory?: (id: number) => void;
  /** B6：恢复一条被重生成撤销（带 `@废`）的记忆 */
  restoreMemory?: (id: number) => void;
  stateText: string;
  setStateText: (text: string) => void;
  saveState: () => void;
  /** 当前这本书的实体笔记 */
  entityNotes?: EntityNote[];
  /** 待确认事实条数（按条算） */
  pendingCount?: number;
  /** 还没整理的对话条数 */
  unprocessed?: number;
  /** 把一条待确认事实确认进记忆区 */
  promoteFact?: (note: EntityNote, line: string) => Promise<boolean>;
  /** 手动触发一次搬运 */
  onSummarize?: () => Promise<void>;
  summarizing?: boolean;
  /** 跑一轮记忆自进化整理（合并 / 纠错 / 晋升），返回动作条数 */
  onEvolve?: () => Promise<number>;
  /** 导出这个角色的长期记忆 */
  onExport?: () => Promise<boolean>;
  /** B7 书库体检（只读） */
  onDoctor?: () => Promise<DoctorReport | null>;
  /** B7 手动生成/覆盖正史 */
  onHistory?: () => Promise<void>;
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

export function MemoryPanel({ memories, memoryTotal, memoryUncertain, messagesLength, loadMemory, removeMemory, restoreMemory, stateText, setStateText, saveState, entityNotes = [], pendingCount = 0, unprocessed = 0, promoteFact, onSummarize, summarizing = false, onEvolve, onExport, onDoctor, onHistory }: MemoryPanelProps) {
  const [query, setQuery] = useState('');
  const [filter, setFilter] = useState<Filter>('all');
  const [busyLine, setBusyLine] = useState('');
  const [evolving, setEvolving] = useState(false);
  const [doctorReport, setDoctorReport] = useState<DoctorReport | null>(null);
  const [checking, setChecking] = useState(false);
  const [historyBusy, setHistoryBusy] = useState(false);
  // B5 隐瞒项：默认折叠，点开后还要再确认一次才展开（防自己点开被剧透）
  const [secretAsks, setSecretAsks] = useState<Record<string, boolean>>({});
  const [secretShown, setSecretShown] = useState<Record<string, boolean>>({});

  const groups = useMemo(() => {
    const q = query.trim();
    const matched = q ? memories.filter(x => (x.display ?? x.summary).includes(q) || x.summary.includes(q)) : memories;
    const list = filter === 'all' ? matched : matched.filter(x => (x.confidence ?? 'high') === filter);
    const secrets = list.filter(isSecretMemory);
    const voided = list.filter(x => !isSecretMemory(x) && isVoidedMemory(x));
    const visible = list.filter(x => !isSecretMemory(x) && !isVoidedMemory(x));
    // 待确认的单独成组，放在最上面：归属没核实过，看的时候得先知道
    const unsure = visible.filter(x => x.confidence === 'mid');
    const rest = visible.filter(x => x.confidence !== 'mid');
    const map = new Map<string, Memory[]>();
    for (const m of rest) {
      const key = dayLabel(m.created_at);
      map.set(key, [...(map.get(key) || []), m]);
    }
    return { list, secrets, voided, unsure, entries: [...map.entries()] };
  }, [memories, query, filter]);

  const counts = useMemo(() => {
    // 待确认按「事实条数」算：md 里 `## 待确认` 的行 + 旧记忆块里带〔待确认〕标记的
    const mid = pendingCount + memoryUncertain;
    return { all: memoryTotal + pendingCount, high: memoryTotal, mid };
  }, [memoryTotal, memoryUncertain, pendingCount]);

  return (
    <div className="panel-scroll form-stack">
      <div className="metric-row">
        <div><span>长期记忆</span><strong>{memoryTotal}</strong></div>
        <div><span>当前消息</span><strong>{messagesLength}</strong></div>
      </div>
      <div className="memory-actions">
        <button className="secondary" disabled={summarizing || !onSummarize} onClick={() => { void onSummarize?.(); }}>
          <RefreshCw size={13} />{summarizing ? '搬运中，可能要几十秒…' : '立即整理'}
        </button>
        <span>手动跑一轮搬运，不管攒够没攒够</span>
      </div>
      {onEvolve && (
        <div className="memory-actions">
          <button
            className="secondary"
            disabled={evolving}
            title="合并近义事实、同槽位纠错、待确认晋升，动作写进笔记的「演化」区"
            onClick={async () => {
              setEvolving(true);
              try { await onEvolve(); } finally { setEvolving(false); }
            }}
          >
            <RefreshCw size={13} />{evolving ? '进化整理中…' : '自进化整理'}
          </button>
          <span>合并重复、纠正旧状态、自动晋升，可在 Obsidian「演化」区回看</span>
        </div>
      )}
      {(onDoctor || onHistory) && (
        <div className="memory-actions">
          {onDoctor && (
            <button
              className="secondary"
              disabled={checking}
              onClick={async () => {
                setChecking(true);
                try { setDoctorReport(await onDoctor()); } finally { setChecking(false); }
              }}
            >
              <Check size={13} />{checking ? '体检中…' : '书库体检'}
            </button>
          )}
          {onHistory && (
            <button
              className="secondary"
              disabled={historyBusy}
              onClick={async () => {
                setHistoryBusy(true);
                try { await onHistory(); } finally { setHistoryBusy(false); }
              }}
            >
              {historyBusy ? '写正史中…' : '生成正史'}
            </button>
          )}
          <span>体检只读不改文件；正史需至少 3 条已了线索</span>
        </div>
      )}
      {doctorReport && (
        <div className="memory-note">
          {doctorReport.findings.length === 0
            ? `书库体检通过：扫描 ${doctorReport.files} 份笔记，没发现问题。`
            : `书库体检发现 ${doctorReport.findings.length} 个问题：`}
          {doctorReport.findings.map((f, i) => (
            <div key={`${f.check}-${i}`}>· [{f.check}] {f.message}</div>
          ))}
        </div>
      )}
      {unprocessed > 0 && (
        <div className="memory-note">
          还有 <strong>{unprocessed}</strong> 条对话没整理，攒够轮数会自动搬运。
        </div>
      )}
      {entityNotes.length > 0 && (
        <>
          <div className="panel-section-title"><span>实体档案</span><em>写在这本书的 Markdown 里</em></div>
          <div className="memory-list">
            {entityNotes.map(note => {
              const secretLines = note.memory.filter(line => perspectiveOf(line) === '瞒');
              const visibleMemory = note.memory.filter(line => perspectiveOf(line) !== '瞒');
              const noteKey = `note:${note.category}/${note.name}`;
              return (
              <div className="memory-group" key={noteKey}>
                <div className="memory-day">{note.name}<em>{note.category} · 记忆 {note.memory.length} 条{note.pending.length > 0 ? ` · 待确认 ${note.pending.length}` : ''}</em></div>
                {note.pending.map(line => (
                  <div className="memory-item unsure" key={line}>
                    <p>{factText(line)}<span className="memory-tag">待确认</span></p>
                    {promoteFact && (
                      <button
                        className="memory-ok"
                        title="确认这条事实"
                        aria-label="确认这条事实"
                        disabled={busyLine === line}
                        onClick={async () => {
                          setBusyLine(line);
                          await promoteFact(note, line);
                          setBusyLine('');
                        }}
                      >
                        <Check size={13} />
                      </button>
                    )}
                  </div>
                ))}
                {visibleMemory.length > 0 && (
                  <details className="memory-more">
                    <summary>查看已确认的 {visibleMemory.length} 条</summary>
                    {visibleMemory.map(line => {
                      const p = perspectiveOf(line);
                      return (
                        <div className="memory-item" key={line}>
                          <p>{factText(line)}{p && <span className="memory-tag">{p}</span>}</p>
                        </div>
                      );
                    })}
                  </details>
                )}
                {secretLines.length > 0 && (
                  <SecretFold
                    id={noteKey}
                    count={secretLines.length}
                    asking={!!secretAsks[noteKey]}
                    shown={!!secretShown[noteKey]}
                    onAsk={() => setSecretAsks(s => ({ ...s, [noteKey]: true }))}
                    onCancel={() => setSecretAsks(s => ({ ...s, [noteKey]: false }))}
                    onConfirm={() => {
                      setSecretAsks(s => ({ ...s, [noteKey]: false }));
                      setSecretShown(s => ({ ...s, [noteKey]: true }));
                    }}
                  >
                    {secretLines.map(line => (
                      <div className="memory-item secret" key={line}>
                        <p>{factText(line)}<span className="memory-tag secret">瞒</span></p>
                      </div>
                    ))}
                  </SecretFold>
                )}
                {(note.evolution?.length ?? 0) > 0 && (
                  <details className="memory-more">
                    <summary>演化轨迹 {note.evolution!.length} 条</summary>
                    {note.evolution!.map((line, i) => (
                      <div className="memory-item" key={`${i}-${line}`}><p>{line}</p></div>
                    ))}
                  </details>
                )}
              </div>
              );
            })}
          </div>
        </>
      )}
      <div className="panel-section-title split">
        <span><Brain size={14} />记忆库{memoryTotal > memories.length ? `（已显示 ${memories.length} 条）` : ''}</span>
        <button onClick={loadMemory}><RefreshCw size={14} />刷新</button>
        {onExport && <button onClick={() => void onExport()} title="把这条角色的长期记忆存成 JSON"><Download size={14} />导出</button>}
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
        {groups.secrets.length > 0 && (
          <div className="memory-group">
            <div className="memory-day secret">隐瞒项<em>{groups.secrets.length} 条 · 永不注入提示词</em></div>
            <SecretFold
              id="memories"
              count={groups.secrets.length}
              asking={!!secretAsks.memories}
              shown={!!secretShown.memories}
              onAsk={() => setSecretAsks(s => ({ ...s, memories: true }))}
              onCancel={() => setSecretAsks(s => ({ ...s, memories: false }))}
              onConfirm={() => {
                setSecretAsks(s => ({ ...s, memories: false }));
                setSecretShown(s => ({ ...s, memories: true }));
              }}
            >
              {groups.secrets.map(x => (
                <div className="memory-item secret" key={x.id}>
                  <p>{factText(x.display ?? x.summary)}<span className="memory-tag secret">瞒</span></p>
                  <small>{x.source_round ? `自动提取 #${x.source_round}` : '手动添加'} · {x.created_at.slice(11, 16)}</small>
                  {x.evidence && (
                    <small className="memory-evidence">
                      「{x.evidence}」{x.evidence_ref ? ` · ${x.evidence_ref}` : ''}
                    </small>
                  )}
                  {removeMemory && (
                    <button className="memory-del" title="删除这条记忆" aria-label="删除这条记忆" onClick={() => removeMemory(x.id)}>
                      <Trash2 size={13} />
                    </button>
                  )}
                </div>
              ))}
            </SecretFold>
          </div>
        )}
        {groups.voided.length > 0 && (
          <div className="memory-group">
            <details className="memory-more memory-voided">
              <summary>已作废 {groups.voided.length} 条（重生成撤销，可恢复）</summary>
              {groups.voided.map(x => (
                <div className="memory-item voided" key={x.id}>
                  <p>{factText(stripVoid(x.display ?? x.summary))}</p>
                  <small>{stripVoid(x.summary).includes('@废:') ? '' : (x.summary.match(/@废:([^@]*)$/)?.[1] || '已作废')}</small>
                  {restoreMemory && (
                    <button className="memory-ok memory-restore" title="恢复这条记忆" aria-label="恢复这条记忆" onClick={() => restoreMemory(x.id)}>
                      恢复
                    </button>
                  )}
                </div>
              ))}
            </details>
          </div>
        )}
        {groups.unsure.length > 0 && (
          <div className="memory-group">
            <div className="memory-day unsure">待确认<em>{groups.unsure.length} 条 · 原文里找不到对应的证据句</em></div>
            {groups.unsure.map(x => (
              <div className="memory-item unsure" key={x.id}>
                <p>{x.display ?? x.summary}<span className="memory-tag">待确认</span></p>
                <small>{x.source_round ? `自动提取 #${x.source_round}` : '手动添加'} · {x.created_at.slice(11, 16)}</small>
                {x.evidence && (
                  <small className="memory-evidence">
                    「{x.evidence}」{x.evidence_ref ? ` · ${x.evidence_ref}` : ''}
                  </small>
                )}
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
                {x.evidence && (
                  <small className="memory-evidence">
                    「{x.evidence}」{x.evidence_ref ? ` · ${x.evidence_ref}` : ''}
                  </small>
                )}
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

/** `[身份] 苏菲 担任 恋人 #角色` → `苏菲 担任 恋人`；只负责展示，回传后端要原始行 */
const factText = (line: string) =>
  line
    .replace(/^(?:\[[^\]]*\]\s*)+/, '')
    .replace(/\s*#\S+\s*$/, '')
    .trim();

/** 读一行事实开头的视角标签（B5）：知 / 信 / 瞒；没有返回 null */
const perspectiveOf = (line: string): '知' | '信' | '瞒' | null => {
  const m = line.trim().replace(/^-\s+/, '').match(/^\[(知|信|瞒)\]/);
  return (m ? m[1] : null) as '知' | '信' | '瞒' | null;
};

const isSecretMemory = (m: Memory) => /^\s*\[瞒\]/.test(m.summary || '');

/** B6：被重生成撤销的旧记忆，summary 行尾带 `@废:第N轮重写` */
const isVoidedMemory = (m: Memory) => (m.summary || '').includes('@废:');

const stripVoid = (text: string) => text.replace(/\s*@废:[^@]*$/, '').trim();

type SecretFoldProps = {
  id: string;
  count: number;
  asking: boolean;
  shown: boolean;
  onAsk: () => void;
  onCancel: () => void;
  onConfirm: () => void;
  children: React.ReactNode;
};

/** B5 隐瞒项折叠区：默认只显示一把锁；点开先问一句，确认后才把内容摆出来 */
function SecretFold({ count, asking, shown, onAsk, onCancel, onConfirm, children }: SecretFoldProps) {
  if (shown) {
    return <div className="memory-secret opened">{children}</div>;
  }
  if (!asking) {
    return (
      <div className="memory-secret">
        <button type="button" className="secondary secret-reveal" onClick={onAsk}>
          查看隐瞒的 {count} 条（防剧透）
        </button>
      </div>
    );
  }
  return (
    <div className="memory-secret confirming">
      <p className="memory-secret-warn">确认后才显示，内容可能直接剧透剧情。</p>
      <div className="memory-secret-actions">
        <button type="button" className="secondary secret-confirm" onClick={onConfirm}>确认查看</button>
        <button type="button" className="secondary" onClick={onCancel}>算了</button>
      </div>
    </div>
  );
}

function Empty({ icon, text }: { icon: React.ReactNode; text: string }) {
  return <div className="panel-empty compact">{icon}<p>{text}</p></div>;
}
