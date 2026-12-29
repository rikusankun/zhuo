import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { Brain, Menu, Moon, Settings, Sun, UserRound, X } from 'lucide-react';
import { api, isApiError, type Card } from './api/client';
// 注意：这里只导入 Hook，不要在这里调用
import { 
  useConversation, useConnectionConfig, useModelManager, 
  useAssetManager, useCharacter, useContext, useMemory, usePersona,
  ToastProvider, useToast, PersonaProvider, ConnectionProvider, useTheme
} from './hooks';
import { Sidebar } from './components/Sidebar';
import { ChatView } from './components/ChatView';
import { ChatComposer } from './components/ChatComposer';
import { SettingsPanel, ContextPanel, MemoryPanel } from './components/panels';

const initials = (name: string) => name.trim().slice(0, 1).toUpperCase() || 'AI';

// qwen3-abliterated:30b-a3b-instruct-2507-q4_K_M → 主行 qwen3-abliterated，副行 30b-a3b
const splitModel = (model?: string) => {
  if (!model) return { name: '未配置模型', tag: '' };
  const tail = model.split('/').pop() || model;
  const [name, tag = ''] = tail.split(':');
  const shortTag = tag.split('-').slice(0, 2).join('-');
  return { name, tag: shortTag };
};

// ✅ 真正的 App 逻辑放在这个内部组件里
function AppContent() {
  // 现在安全了，因为 AppContent 会被包在 ToastProvider 里面
  const { addToast, removeToast, toasts } = useToast();
  
  const [search, setSearch] = useState('');
  const [mobile, setMobile] = useState(false);
  const [panel, setPanel] = useState<'context' | 'settings' | 'memory' | null>(null);
  const [createDialog, setCreateDialog] = useState(false);
  const fileInput = useRef<HTMLInputElement>(null);
  const sheetRef = useRef<HTMLDivElement>(null);
  const wasOpen = useRef(false);

  // 所有 Hook 调用都在这里
  const { data: { connection, saved }, actions: { normalizeBaseUrl, saveConnection, changeNumGpu } } = useConnectionConfig();
  const { data: { connectionStatus, modelFilter, visibleModels }, actions: { setModelFilter, testConnection, refreshModels }, status: { isLoading: modelsLoading } } = useModelManager(connection);
  const { data: { cards, cardId, newRole }, actions: { setCards, setCardId, setNewRole, createCard, deleteCard: characterDeleteCard, importCard } } = useCharacter();
  const { mode: themeMode, theme: activeTheme, setMode: setThemeMode } = useTheme();
  const { data: { lore, loreHits: contextLoreHits }, actions: { setLore } } = useContext();
  // 人设只认 PersonaProvider 的当前身份：面板里改的就是发给模型的，不再有两份存储
  const { persona: activePersona } = usePersona();
  const { data: { compat, regexScripts }, actions: { importAsset, exportCard } } = useAssetManager({ connection, cardId });
  const context = useMemo(() => ({
    persona: { name: activePersona.name, description: activePersona.description },
    lore_entries: lore,
  }), [activePersona.name, activePersona.description, lore]);
  const { data: { chats, chatId, messages, input, busy, loading, usage, promptChars, promptTokens, contextUsage, streamText, abort }, actions: { selectChat, setInput, newChat, deleteChat, renameChat, send, regenerate, editMessage, deleteMessage, cycleSwipe, swipeCount, exportChat, importChat } } = useConversation(cardId, context, regexScripts);
  const { data: { memories, memoryTotal, memoryUncertain, entityNotes, pendingCount, unprocessed, stateText }, actions: { setStateText, loadMemory, saveState, removeMemory, restoreMemory, promoteFact, evolveNotes, exportMemory } } = useMemory(cardId, chatId);

  const [summarizing, setSummarizing] = useState(false);
  const handleSummarize = useCallback(async () => {
    if (!cardId || !chatId || summarizing) return;
    setSummarizing(true);
    try {
      const r = await api.summary.run(cardId, chatId);
      if (isApiError(r)) addToast('error', r.error);
      else if (r.ok) addToast('success', r.summary ? `已整理：${r.summary}` : '已整理');
      else addToast('info', r.skipped || '这次没有可整理的内容');
      await loadMemory();
    } catch (e) {
      addToast('error', String(e));
    } finally {
      setSummarizing(false);
    }
  }, [cardId, chatId, summarizing, loadMemory]);

  const handleDeleteCard = useCallback(async (item: Card) => {
    await characterDeleteCard(item);
    if (cardId === item.id) { 
      const next = cards.find(x => x.id !== item.id); 
      setCardId(next?.id || ''); 
      setPanel(null); 
    }
  }, [cardId, setCardId, cards, setPanel, characterDeleteCard]);

  const card = cards.find(x => x.id === cardId);
  const closeToast = (id: string) => removeToast(id);

  useEffect(() => { 
    Promise.all([api.cards.list(), api.compatibility.get()])
      .then(([list]) => { 
        setCards(Array.isArray(list) ? list : []); 
        if (Array.isArray(list) && list[0]) setCardId(list[0].id); 
      })
      .catch(() => addToast('error', '无法连接后端，请先运行 npm run start。')); 
  }, []);

  // 提前把模型读进显存：读 18GB 权重比生成还慢，别让第一条消息等
  useEffect(() => { void api.ollama.warmup().catch(() => {}); }, []);

  useEffect(() => { 
    if (!panel) { 
      if (wasOpen.current) { wasOpen.current = false; document.querySelector<HTMLElement>('.persona-card')?.focus(); } 
      return; 
    } 
    wasOpen.current = true;
    const body = document.querySelector('.sheet-body');
    if (body) body.scrollTop = 0;

    const focusables = () => Array.from(
      sheetRef.current?.querySelectorAll<HTMLElement>('button, input, select, textarea, [href], [tabindex]:not([tabindex="-1"])') || []
    ).filter(el => !el.hasAttribute('disabled') && el.getClientRects().length > 0);

    focusables()[0]?.focus();

    const handleKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') { e.preventDefault(); setPanel(null); return; }
      if (e.key !== 'Tab') return;
      const list = focusables();
      if (!list.length) return;
      const active = document.activeElement as HTMLElement | null;
      if (e.shiftKey && (active === list[0] || !list.includes(active as HTMLElement))) {
        e.preventDefault(); list[list.length - 1].focus();
      } else if (!e.shiftKey && active === list[list.length - 1]) {
        e.preventDefault(); list[0].focus();
      }
    };
    document.addEventListener('keydown', handleKey); 
    return () => document.removeEventListener('keydown', handleKey); 
  }, [panel]);

  return (
    <div className="app-shell">
      <Sidebar 
        cards={cards} cardId={cardId} setCardId={setCardId} 
        search={search} setSearch={setSearch} 
        mobile={mobile} setMobile={setMobile} 
        busy={busy} newChat={newChat} setCreateDialog={setCreateDialog} 
        fileInput={fileInput} importCard={importCard} 
        deleteCard={handleDeleteCard} 
        chats={chats} chatId={chatId} selectChat={selectChat} 
        deleteChat={deleteChat} renameChat={renameChat} exportChat={exportChat} importChat={importChat} 
        openSettings={() => setPanel('settings')}
      />
      <main className="main-stage">
        <header className="topbar">
          <button className="icon-button mobile-menu" onClick={() => setMobile(true)}><Menu /></button>
          <div className="active-character">
            <span className="avatar">{initials(card?.name || '')}</span>
            <div><strong>{card?.name || '选择角色'}</strong><span><i /> {busy ? '正在生成' : '已连接'}</span></div>
          </div>
          <nav className="top-tabs" aria-label="主导航">
            <button className="on" onClick={() => setPanel(null)}>聊天</button>
            <button
              className={panel === 'memory' ? 'on' : ''}
              disabled={!cardId}
              onClick={() => setPanel('memory')}
            ><Brain size={14} />记忆</button>
            <button className={panel === 'context' ? 'on' : ''} disabled={!cardId} onClick={() => setPanel('context')}>上下文</button>
          </nav>
          <div className="top-actions">
            {card && (
              <div className="top-stats">
                <span>记忆 <b>{memoryTotal}</b></span>
                {promptTokens !== null && <span>上下文 <b>{promptTokens}</b> tok</span>}
              </div>
            )}
            <button
              className="text-button theme-toggle"
              title={activeTheme === 'day' ? '切到夜里' : '切到白天'}
              onClick={() => setThemeMode(activeTheme === 'day' ? 'night' : 'day')}
            >
              {activeTheme === 'day' ? <Moon size={15} /> : <Sun size={15} />}
              {activeTheme === 'day' ? '夜里' : '白天'}
            </button>
            <button className="text-button" onClick={() => setPanel('settings')}>
              <Settings size={15} />设置
            </button>
          </div>
        </header>
        
        {toasts.length > 0 && (
          <div className="toast-list">
            {toasts.map(t => (
              <div key={t.id} className={`status ${t.type === 'error' ? 'error' : t.type === 'success' ? 'success' : 'info'}`}>
                {t.message}
                <button onClick={() => closeToast(t.id)}><X size={14} /></button>
              </div>
            ))}
          </div>
        )}

        <ChatView
          messages={messages} card={card} busy={busy} loading={loading} streaming={streamText} cardId={cardId}
          newChat={newChat} regenerate={regenerate}
          onEdit={editMessage} onDelete={(id) => { void deleteMessage(id); }}
          onSwipe={cycleSwipe} swipeCount={swipeCount}
          notes={entityNotes}
        />
        <ChatComposer 
          input={input} setInput={setInput} busy={busy} loading={loading} 
          cardId={cardId} chatId={chatId} send={send} abort={abort} 
          promptChars={promptChars} promptTokens={promptTokens} usage={usage} contextUsage={contextUsage} 
          loreHits={contextLoreHits} 
          connection={connection}
        />
      </main>

      {panel && (
        <div className="sheet-backdrop">
          <div className="settings-sheet" role="dialog" aria-modal="true" aria-label="设置" ref={sheetRef}>
            <aside className="sheet-nav">
              <div className="sheet-brand">
                <span className="sheet-mark"><Settings size={15} /></span>
                <div><strong>设置</strong><em>ZHUO{(card?.name ? ' · ' + card.name : '')}</em></div>
              </div>
              <button className={panel === 'settings' ? 'on' : ''} onClick={() => setPanel('settings')}><Settings size={15} />连接与生成</button>
              <button className={panel === 'context' ? 'on' : ''} onClick={() => setPanel('context')}><UserRound size={15} />个性与上下文</button>
              <button className={panel === 'memory' ? 'on' : ''} onClick={() => setPanel('memory')}><Brain size={15} />记忆与状态</button>
              <div className="sheet-theme" role="group" aria-label="外观">
                <span>外观</span>
                <div className="theme-seg">
                  {([['night', '夜'], ['day', '日'], ['system', '跟随系统']] as const).map(([value, label]) => (
                    <button
                      key={value}
                      className={themeMode === value ? 'on' : ''}
                      aria-pressed={themeMode === value}
                      onClick={() => setThemeMode(value)}
                    >{label}</button>
                  ))}
                </div>
              </div>
              <div className="sheet-model" title={connection.model || '未配置模型'}>
                <span><i className={`sheet-dot ${connection.model ? 'ok' : ''}`} />{splitModel(connection.model).name}</span>
                <em>{[splitModel(connection.model).tag, connection.num_gpu != null ? `${connection.num_gpu} 层` : '自动层数', '本地'].filter(Boolean).join(' · ')}</em>
              </div>
            </aside>
            <section className="sheet-main">
              <div className="sheet-head">
                <div>
                  <strong>{panel === 'settings' ? '连接与生成' : panel === 'memory' ? '记忆与状态' : '上下文工作台'}</strong>
                  <span>{card?.name}</span>
                </div>
                <button onClick={() => setPanel(null)}><X size={18} /></button>
              </div>
              <div className="sheet-body">
          {panel === 'settings' && (
            <SettingsPanel 
              connection={connection} setConnection={saveConnection}
              visibleModels={visibleModels} modelFilter={modelFilter} setModelFilter={setModelFilter} 
              connectionStatus={connectionStatus} modelsLoading={modelsLoading} saved={saved} 
              normalizeBaseUrl={normalizeBaseUrl} testConnection={testConnection} 
              refreshModels={refreshModels} saveConnection={saveConnection} changeNumGpu={changeNumGpu} 
              importAsset={importAsset} exportCard={(format: 'json' | 'png') => exportCard(format)} 
              compat={compat} 
            />
          )}
          {panel === 'context' && <ContextPanel cardId={card?.id || ''} chatId={chatId} lore={lore} setLore={setLore} />}
          {panel === 'memory' && (
            <MemoryPanel 
              memories={memories} memoryTotal={memoryTotal} memoryUncertain={memoryUncertain} messagesLength={messages.length} 
              entityNotes={entityNotes} pendingCount={pendingCount} unprocessed={unprocessed}
              onSummarize={handleSummarize} summarizing={summarizing}
              onExport={exportMemory}
              onDoctor={async () => {
                if (!chatId) return null;
                const r = await api.vault.doctor(chatId);
                if (isApiError(r)) { addToast('error', r.error); return null; }
                const rep = r.report || { ok: true, files: 0, findings: [] };
                addToast(rep.findings.length > 0 ? 'info' : 'success', rep.findings.length > 0 ? `书库体检发现 ${rep.findings.length} 个问题` : '书库体检没发现问题');
                return rep;
              }}
              onHistory={async () => {
                if (!chatId) return;
                const r = await api.vault.history(chatId);
                if (isApiError(r)) addToast('error', r.error); else addToast('success', '正史已生成，可在书库「正史.md」里改');
              }}
              onEvolve={() => evolveNotes().then(n => {
                addToast(n > 0 ? 'success' : 'info', n > 0 ? `进化整理完成：${n} 个动作` : '没有需要整理的内容');
                return n;
              })}
              promoteFact={(note, line) => promoteFact(note, line).then(ok => { addToast(ok ? 'success' : 'error', ok ? '这条已确认' : '确认失败，请重试'); return ok; })}
              loadMemory={loadMemory} stateText={stateText} setStateText={setStateText} 
              removeMemory={(id) => { void removeMemory(id).then(ok => ok ? addToast('success', '已删除这条记忆') : addToast('error', '删除失败，请重试')); }}
              restoreMemory={(id) => { void restoreMemory(id).then(ok => ok ? addToast('success', '已恢复这条记忆') : addToast('error', '恢复失败，请重试')); }}
              saveState={() => saveState(stateText).then(r => r.ok ? addToast('success', '角色状态已保存') : addToast('error', r.error || '')).catch(e => addToast('error', String(e)))} 
            />
          )}
              </div>
            </section>
          </div>
        </div>
      )}

      {createDialog && (
        <div className="create-modal-backdrop">
          <form className="create-modal form-stack" onSubmit={e => { e.preventDefault(); void createCard(); }}>
            <div className="create-modal-head">
              <div><strong>新建角色</strong><span>创建一个本地角色卡</span></div>
              <button type="button" onClick={() => setCreateDialog(false)}><X size={18} /></button>
            </div>
            <label>角色名称<input autoFocus required maxLength={100} value={newRole.name} onChange={e => setNewRole({ ...newRole, name: e.target.value })} /></label>
            <label>角色背景<textarea rows={3} value={newRole.description} onChange={e => setNewRole({ ...newRole, description: e.target.value })} /></label>
            <label>开场白<textarea rows={3} value={newRole.first_mes} onChange={e => setNewRole({ ...newRole, first_mes: e.target.value })} /></label>
            <label>角色指令<textarea rows={4} value={newRole.system_prompt} onChange={e => setNewRole({ ...newRole, system_prompt: e.target.value })} /></label>
            <div className="create-modal-actions">
              <button type="button" className="secondary" onClick={() => setCreateDialog(false)}>取消</button>
              <button type="submit" className="primary" disabled={!newRole.name.trim()}>创建角色</button>
            </div>
          </form>
        </div>
      )}
      {mobile && <button className="backdrop" onClick={() => setMobile(false)} />}
    </div>
  );
}

// ✅ 外层组件只负责提供 Context，不碰业务逻辑
export default function App() {
  return (
    <ToastProvider>
      <PersonaProvider>
        <ConnectionProvider>
          <AppContent />
        </ConnectionProvider>
      </PersonaProvider>
    </ToastProvider>
  );
}