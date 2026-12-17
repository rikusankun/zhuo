import React, { useEffect, useState } from 'react';
import { BookOpen, Plus, RefreshCw, Save, Trash2, UserPlus } from 'lucide-react';
import {
  api,
  isApiError,
  type CardOverrides,
  type InjectionRound,
  type Lore,
  type MemorySource,
} from '../../api/client';
import { usePersona } from '../../hooks/useConnectionContext';
import { useToast } from '../../hooks/useToast';

export type ContextPanelProps = {
  cardId: string;
  chatId: string;
  lore: Lore[];
  setLore: React.Dispatch<React.SetStateAction<Lore[]>>;
};

export function ContextPanel({ cardId, chatId, lore, setLore }: ContextPanelProps) {
  const { persona, personas, setPersona, selectPersona, createPersona, deletePersona } = usePersona();
  const { addToast } = useToast();
  const [overrides, setOverrides] = useState<CardOverrides>({});
  const [savingOverrides, setSavingOverrides] = useState(false);
  const [recap, setRecap] = useState('');
  const [savingRecap, setSavingRecap] = useState(false);
  // B2 注入台账：最近几轮真正喂给模型的条目；点「看原文」回查记忆的引证出处
  const [ledgerRounds, setLedgerRounds] = useState<InjectionRound[]>([]);
  const [ledgerRound, setLedgerRound] = useState<number | null>(null);
  const [ledgerLoading, setLedgerLoading] = useState(false);
  const [source, setSource] = useState<{
    key: string;
    loading: boolean;
    data?: MemorySource;
    error?: string;
  } | null>(null);

  const loadLedger = async (chat: string) => {
    if (!chat) { setLedgerRounds([]); setLedgerRound(null); return; }
    setLedgerLoading(true);
    try {
      const r = await api.injections.list(chat, 8);
      if (isApiError(r)) return;
      const rounds = r.rounds ?? [];
      setLedgerRounds(rounds);
      setLedgerRound(prev => (rounds.some(x => x.round === prev) ? prev : rounds[0]?.round ?? null));
    } catch {
      // 台账只是说明信息，取不到不打扰用户
    } finally {
      setLedgerLoading(false);
    }
  };

  useEffect(() => {
    setSource(null);
    setLedgerRounds([]);
    setLedgerRound(null);
    if (!chatId) return;
    void loadLedger(chatId);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [chatId]);

  const openSource = async (key: string) => {
    if (!cardId || !key) return;
    setSource({ key, loading: true });
    try {
      const r = await api.memory.source(cardId, key);
      if (isApiError(r)) { setSource({ key, loading: false, error: r.error }); return; }
      setSource({ key, loading: false, data: r });
    } catch (e) {
      setSource({ key, loading: false, error: String(e) });
    }
  };

  useEffect(() => {
    setRecap('');
    if (!chatId) return;
    let active = true;
    void api.recap.get(chatId)
      .then(r => { if (active && !isApiError(r)) setRecap(r.summary ?? ''); })
      .catch(() => {});
    return () => { active = false; };
  }, [chatId]);

  const rebuildRecap = async () => {
    if (!cardId || !chatId) return;
    setSavingRecap(true);
    try {
      const r = await api.recap.rebuild(cardId, chatId);
      if (isApiError(r)) { addToast('error', r.error); return; }
      setRecap(r.summary ?? '');
      addToast('success', '已把最近剧情压缩成前情提要');
    } catch (e) {
      addToast('error', String(e));
    } finally {
      setSavingRecap(false);
    }
  };

  const clearRecap = async () => {
    if (!chatId) return;
    setRecap('');
    try {
      const r = await api.recap.put(chatId, '');
      if (isApiError(r)) { addToast('error', r.error); return; }
      addToast('success', '前情提要已清空，之后会重新生成');
    } catch (e) {
      addToast('error', String(e));
    }
  };

  const saveRecap = async () => {
    if (!chatId) return;
    setSavingRecap(true);
    try {
      const r = await api.recap.put(chatId, recap);
      if (isApiError(r)) { addToast('error', r.error); return; }
      addToast('success', recap.trim() ? '前情提要已保存' : '前情提要已清空');
    } catch (e) {
      addToast('error', String(e));
    } finally {
      setSavingRecap(false);
    }
  };

  useEffect(() => {
    setOverrides({});
    if (!cardId) return;
    let active = true;
    void api.cards.overrides.get(cardId)
      .then(r => { if (active && !isApiError(r)) setOverrides(r); })
      .catch(() => {});
    return () => { active = false; };
  }, [cardId]);

  const saveOverrides = async () => {
    if (!cardId) return;
    setSavingOverrides(true);
    try {
      const r = await api.cards.overrides.put(cardId, overrides);
      if (isApiError(r)) { addToast('error', r.error); return; }
      addToast('success', '角色补充设定已保存，下一轮对话生效');
    } catch (e) {
      addToast('error', String(e));
    } finally {
      setSavingOverrides(false);
    }
  };

  const patch = (field: keyof CardOverrides, value: string) =>
    setOverrides(prev => ({ ...prev, [field]: value }));

  return (
    <div className="panel-scroll form-stack">
      <div className="panel-section-title split">
        <span>当前 Persona</span>
        <div className="persona-tools">
          <select value={persona.id} onChange={e => selectPersona(e.target.value)} aria-label="切换身份">
            {personas.map(p => <option key={p.id} value={p.id}>{p.name || '未命名'}</option>)}
          </select>
          <button title="新建身份" onClick={() => createPersona()}><UserPlus size={14} />新建</button>
          {personas.length > 1 && (
            <button className="danger-icon" title="删除当前身份" onClick={() => deletePersona(persona.id)}><Trash2 size={13} /></button>
          )}
        </div>
      </div>
      <Field label="名称" value={persona.name} set={v => setPersona({ ...persona, name: v })} />
      <label>
        描述
        <textarea rows={5} value={persona.description} onChange={e => setPersona({ ...persona, description: e.target.value })} placeholder="身份、外观、说话方式和背景…" />
      </label>
      <div className="panel-section-title split">
        <span><BookOpen size={14} />World Info</span>
        <button onClick={() => setLore((a: Lore[]) => [...a, { id: crypto.randomUUID(), keys: '', content: '', enabled: true }])}><Plus size={15} />条目</button>
      </div>
      {lore.map(x => (
        <div className="lore-card" key={x.id}>
          <div className="lore-top">
            <button className={`switch ${x.enabled ? 'on' : ''}`} onClick={() => setLore((a: Lore[]) => a.map((v: Lore) => v.id === x.id ? { ...v, enabled: !v.enabled } : v))}><i /></button>
            <span>{x.enabled ? '已启用' : '已停用'}</span>
            <button className="danger-icon" onClick={() => setLore((a: Lore[]) => a.filter((v: Lore) => v.id !== x.id))}><Trash2 size={14} /></button>
          </div>
          <input value={x.keys} onChange={e => setLore((a: Lore[]) => a.map((v: Lore) => v.id === x.id ? { ...v, keys: e.target.value } : v))} placeholder="触发词，用逗号分隔" />
          <textarea rows={4} value={x.content} onChange={e => setLore((a: Lore[]) => a.map((v: Lore) => v.id === x.id ? { ...v, content: e.target.value } : v))} placeholder="命中后注入的世界设定…" />
        </div>
      ))}
      {!lore.length && <Empty icon={<BookOpen size={18} />} text="暂无 World Info 条目" />}
      <div className="panel-section-title">前情提要（自动压缩）</div>
      <small className="settings-help">
        每聊一段主模型会把更早的剧情压成这一段，随对话一起发给它，长对话不会断层。也可以自己改，改完下一轮生效；清空后会重新生成。
      </small>
      <textarea
        className="recap-box"
        rows={8}
        value={recap}
        onChange={e => setRecap(e.target.value)}
        placeholder="还没有前情提要。多聊几轮、配好摘要模型后会自动出现。"
      />
      <div className="recap-actions">
        <small>{recap.trim().length} / 600 字</small>
        <button
          className="secondary sm"
          disabled={savingRecap || !cardId || !chatId}
          onClick={() => void rebuildRecap()}
        >
          <RefreshCw size={13} />{savingRecap ? '压缩中…' : '立即压缩'}
        </button>
        <button className="secondary sm" disabled={savingRecap || !recap.trim()} onClick={() => void clearRecap()}>清空</button>
        <button className="primary sm" disabled={savingRecap} onClick={() => void saveRecap()}>
          <Save size={13} />{savingRecap ? '保存中…' : '保存'}
        </button>
      </div>
      <div className="panel-section-title split">
        <span>本轮注入了什么</span>
        <button
          className="secondary sm"
          disabled={ledgerLoading || !chatId}
          onClick={() => void loadLedger(chatId)}
        >
          <RefreshCw size={12} />{ledgerLoading ? '读取中…' : '刷新'}
        </button>
      </div>
      <small className="settings-help">
        每一轮真正喂给模型的条目和字数；记忆条目能点「看原文」回到当时的引证出处。台账只记本地，不改提示词。
      </small>
      {(() => {
        const current = ledgerRounds.find(r => r.round === ledgerRound) ?? ledgerRounds[0];
        if (!current) {
          return <Empty icon={<BookOpen size={18} />} text="还没有注入台账，聊一轮后会出现在这里" />;
        }
        const total = current.entries.reduce((sum, e) => sum + (e.chars || 0), 0);
        return (
          <div className="ledger-box">
            {ledgerRounds.length > 1 && (
              <div className="ledger-rounds">
                {ledgerRounds.map(r => (
                  <button
                    key={r.round}
                    className={`ledger-round ${r.round === current.round ? 'active' : ''}`}
                    onClick={() => { setLedgerRound(r.round); setSource(null); }}
                  >
                    #{r.round}
                  </button>
                ))}
              </div>
            )}
            <div className="ledger-list">
              {current.entries.map((e, i) => (
                <div className="ledger-item" key={`${e.channel}-${e.hit_key}-${i}`}>
                  <div className="ledger-row">
                    <span className="ledger-channel">{e.channel}</span>
                    <span className="ledger-title">{e.title || '（未命名）'}</span>
                    <span className="ledger-chars">{e.chars} 字</span>
                    {e.channel === '检索命中' && e.hit_key && cardId && (
                      <button
                        className="ledger-source-btn"
                        onClick={() => void openSource(e.hit_key)}
                      >
                        看原文
                      </button>
                    )}
                  </div>
                  {source && source.key === e.hit_key && (
                    <div className="ledger-source">
                      {source.loading && '查找出处…'}
                      {!source.loading && source.error && `查不到：${source.error}`}
                      {!source.loading && !source.error && source.data && (
                        source.data.found ? (
                          <>
                            <div className="ledger-quote">
                              {source.data.evidence ? `「${source.data.evidence}」` : '这条记忆没有留下原文引证'}
                            </div>
                            <small>
                              {source.data.evidence_ref || '未记录位置'}
                              {source.data.source_round ? ` · 第 ${source.data.source_round} 条消息` : ''}
                              {source.data.display ? ` · ${source.data.display}` : ''}
                            </small>
                          </>
                        ) : '没找到这条记忆的出处（可能已被合并或删除）'
                      )}
                    </div>
                  )}
                </div>
              ))}
            </div>
            <small className="ledger-total">共 {current.entries.length} 条 · {total} 字</small>
          </div>
        );
      })()}
      <div className="panel-section-title">角色补充设定</div>
      <small className="settings-help">这些字段会覆盖导入角色卡里的同名内容，不改动卡文件；留空就用卡里的。</small>
      <label>
        示例对话（语气锚）
        <textarea
          rows={4}
          value={overrides.mes_example ?? ''}
          onChange={e => patch('mes_example', e.target.value)}
          placeholder={'每行一条，开头写 {{char}}: 或 {{user}}:，会作为语气样本喂给模型'}
        />
      </label>
      <label>
        角色系统提示
        <textarea
          rows={3}
          value={overrides.system_prompt ?? ''}
          onChange={e => patch('system_prompt', e.target.value)}
          placeholder="这个角色必须遵守的规则，例如说话习惯、禁止事项…"
        />
      </label>
      <label>
        后置指令
        <textarea
          rows={2}
          value={overrides.post_history ?? ''}
          onChange={e => patch('post_history', e.target.value)}
          placeholder="放在对话末尾的提醒，例如“保持苏菲的冷淡语气”"
        />
      </label>
      <label>
        角色描述补充
        <textarea
          rows={2}
          value={overrides.description ?? ''}
          onChange={e => patch('description', e.target.value)}
          placeholder="原卡没写全的外貌、背景、关系…"
        />
      </label>
      <button className="primary wide" disabled={savingOverrides} onClick={() => void saveOverrides()}>
        <Save size={15} />{savingOverrides ? '保存中…' : '保存角色补充设定'}
      </button>
    </div>
  );
}

function Field({ label, value, set }: { label: string; value: string; set: (v: string) => void }) {
  return <label>{label}<input type="text" value={value} onChange={e => set(e.target.value)} /></label>;
}

function Empty({ icon, text }: { icon: React.ReactNode; text: string }) {
  return <div className="panel-empty compact">{icon}<p>{text}</p></div>;
}
