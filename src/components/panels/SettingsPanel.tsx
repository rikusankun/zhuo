import React from 'react';
import { BookOpen, Check, Database, FileDown, RefreshCw, Settings, SlidersHorizontal, Sparkles } from 'lucide-react';
import type { Connection, Model } from '../../api/client';
import { api } from '../../api/client';

export type SettingsPanelProps = {
  connection: Connection;
  setConnection: (c: Connection) => void;
  visibleModels: Model[];
  modelFilter: string;
  setModelFilter: (v: string) => void;
  connectionStatus: 'idle' | 'testing' | 'ok' | 'error';
  modelsLoading: boolean;
  saved: boolean;
  normalizeBaseUrl: (url: string) => string;
  testConnection: () => Promise<void>;
  refreshModels: () => Promise<void>;
  saveConnection: (next?: Connection, announce?: boolean) => Promise<boolean>;
  changeNumGpu: (v: number | null) => void;
  importAsset: (kind: 'worldbook' | 'preset' | 'regex', file?: File) => Promise<void>;
  exportCard: (format: 'json' | 'png') => Promise<void>;
  compat: { worldbook: number; regex: number };
};

const PROVIDERS: { id: string; name: string; baseUrl: string | null; defaultModel: string }[] = [
  { id: 'ollama', name: 'Ollama（本地）', baseUrl: 'http://127.0.0.1:11434', defaultModel: '' },
  // llama-server 是 token 级前缀缓存，prompt 追加几个字只算几个字；
  // Ollama 只认完全相同的 prompt，多一个字就整段重算。用 scripts/start-llama-server.ps1 拉起。
  { id: 'llamacpp', name: 'llama.cpp（本地，首字最快）', baseUrl: 'http://127.0.0.1:8080', defaultModel: '' },
  { id: 'openai', name: 'OpenAI', baseUrl: 'https://api.openai.com/v1', defaultModel: 'gpt-4o' },
  { id: 'anthropic', name: 'Anthropic', baseUrl: 'https://api.anthropic.com/v1', defaultModel: 'claude-3-5-sonnet-20241022' },
  { id: 'google', name: 'Google', baseUrl: 'https://generativelanguage.googleapis.com/v1', defaultModel: 'gemini-1.5-pro' },
  { id: 'openrouter', name: 'OpenRouter', baseUrl: 'https://openrouter.ai/api/v1', defaultModel: '' },
  { id: 'deepseek', name: 'DeepSeek', baseUrl: 'https://api.deepseek.com/v1', defaultModel: 'deepseek-chat' },
  { id: 'moonshot', name: 'Moonshot', baseUrl: 'https://api.moonshot.cn/v1', defaultModel: 'moonshot-v1' },
  { id: 'aliyun', name: '阿里云', baseUrl: 'https://dashscope.aliyuncs.com/compatible-mode/v1', defaultModel: 'qwen-turbo' },
  { id: 'baidu', name: '百度文心', baseUrl: 'https://aip.baidubce.com/rpc/2.0/ai_custom/v1/wenxinworkshop/chat', defaultModel: '' },
  { id: 'tencent', name: '腾讯云', baseUrl: 'https://api.lkeapi.tencentcloudapi.com/v1', defaultModel: '' },
  { id: 'custom', name: '自定义地址', baseUrl: null, defaultModel: '' },
];

function Field({ label, value, set, password = false, onBlur, placeholder }: { label: string; value: string; set: (v: string) => void; password?: boolean; onBlur?: (v: string) => void; placeholder?: string }) {
  const [visible, setVisible] = React.useState(false);
  return (
    <label>
      {label}
      <div className="field-row">
        <input
          type={password && !visible ? 'password' : 'text'}
          value={value}
          placeholder={placeholder}
          onChange={e => set(e.target.value)}
          onBlur={e => onBlur && onBlur(e.target.value)}
        />
        {password && (
          <button
            type="button"
            onClick={() => setVisible(!visible)}
            className="toggle"
            aria-label={visible ? '隐藏密钥' : '显示密钥'}
            title={visible ? '隐藏' : '显示'}
          >
            {visible ? '隐藏' : '显示'}
          </button>
        )}
      </div>
    </label>
  );
}

export function SettingsPanel({
  connection,
  setConnection,
  visibleModels,
  modelFilter,
  setModelFilter,
  connectionStatus,
  modelsLoading,
  saved,
  normalizeBaseUrl,
  testConnection,
  refreshModels,
  saveConnection,
  changeNumGpu,
  importAsset,
  exportCard,
  compat,
}: SettingsPanelProps) {
  const worldInput = React.useRef<HTMLInputElement>(null);
  const presetInput = React.useRef<HTMLInputElement>(null);
  const regexInput = React.useRef<HTMLInputElement>(null);
  const [vault, setVault] = React.useState<{ path?: string; default_path?: string; files?: number; messages?: number; books?: { name: string; entries: number }[] } | null>(null);
  const [vaultNote, setVaultNote] = React.useState('');
  const [exporting, setExporting] = React.useState(false);
  const [importing, setImporting] = React.useState(false);
  const [rebuilding, setRebuilding] = React.useState(false);
  const [vaultPath, setVaultPath] = React.useState('');
  const [vaultSaving, setVaultSaving] = React.useState(false);

  React.useEffect(() => {
    let alive = true;
    void api.vault.get().then(v => {
      if (!alive || 'error' in v) return;
      setVault(v);
      setVaultPath(v.path ?? '');
    }).catch(() => {});
    return () => { alive = false; };
  }, []);

  const saveVaultPath = async () => {
    if (vaultSaving) return;
    const next = vaultPath.trim();
    if (!next) return;
    setVaultSaving(true);
    setVaultNote('切换目录中…');
    try {
      const r = await api.vault.setPath(next);
      if ('error' in r) {
        setVaultNote(r.error ?? '切换失败');
      } else {
        const info = await api.vault.get().catch(() => null);
        if (info && !('error' in info)) {
          setVault(info);
          setVaultPath(info.path ?? next);
        }
        setVaultNote(`已切到 ${next}，点下面「导出全部对话」把内容铺进去`);
      }
    } catch {
      setVaultNote('切换失败');
    } finally {
      setVaultSaving(false);
    }
  };

  const exportVault = async () => {
    if (exporting) return;
    setExporting(true);
    setVaultNote('导出中…');
    try {
      const r = await api.vault.exportAll();
      const info = await api.vault.get().catch(() => null);
      if (info && !('error' in info)) setVault(info);
      if ('error' in r) setVaultNote(r.error ?? '导出失败');
      else setVaultNote(`已写入 ${r.messages ?? 0} 条消息`);
    } catch {
      setVaultNote('导出失败');
    } finally {
      setExporting(false);
    }
  };

  const importVault = async () => {
    if (importing) return;
    setImporting(true);
    setVaultNote('读取 Markdown 中…');
    try {
      const r = await api.vault.importAll();
      const info = await api.vault.get().catch(() => null);
      if (info && !('error' in info)) setVault(info);
      if ('error' in r) {
        setVaultNote(r.error ?? '回灌失败');
      } else if (!r.inserted && !r.updated) {
        setVaultNote('没有发现 Markdown 里的新内容');
      } else {
        const tail = r.unmatched?.length ? `，${r.unmatched.length} 本认不出对应对话` : '';
        setVaultNote(`已补回 ${r.inserted ?? 0} 条、更新 ${r.updated ?? 0} 条${tail}`);
      }
    } catch {
      setVaultNote('回灌失败');
    } finally {
      setImporting(false);
    }
  };

  const rebuildVault = async () => {
    if (rebuilding) return;
    setRebuilding(true);
    setVaultNote('按 Markdown 重建索引与记忆…');
    try {
      const r = await api.vault.rebuild();
      const info = await api.vault.get().catch(() => null);
      if (info && !('error' in info)) setVault(info);
      if ('error' in r) {
        setVaultNote(r.error ?? '重建失败');
      } else {
        const chats = r.index?.chats ?? 0;
        const msgs = r.import?.inserted ?? 0;
        const facts = r.memories?.inserted ?? 0;
        const failed = (r.import?.failed ?? 0) + (r.memories?.failed ?? 0);
        const tail = failed ? `，${failed} 个文件读不了` : '';
        setVaultNote(`重建完成：${chats} 个会话、补回 ${msgs} 条消息、${facts} 条记忆${tail}`);
      }
    } catch {
      setVaultNote('重建失败');
    } finally {
      setRebuilding(false);
    }
  };

  return (
    <div className="panel-scroll form-stack">
      <div className="panel-section-title">服务连接</div>
      <label>
        服务类型
        <select value={connection.provider} onChange={e => {
          const pid = e.target.value;
          const p = PROVIDERS.find(x => x.id === pid);
          setConnection({ ...connection, provider: pid, base_url: p?.baseUrl ?? '' });
        }}>
          <option value="">请选择服务类型</option>
          {PROVIDERS.map(p => (
            <option key={p.id} value={p.id}>{p.name}</option>
          ))}
        </select>
      </label>
      <Field label="接口地址（Base URL）" value={connection.base_url ?? ''} set={v => setConnection({ ...connection, base_url: v })} onBlur={v => setConnection({ ...connection, base_url: normalizeBaseUrl(v) })} />
      <Field
        label="API Key"
        value={connection.api_key === '••••••••' ? '' : (connection.api_key ?? '')}
        placeholder={connection.api_key === '••••••••' ? '已保存，留空则不修改' : ''}
        set={v => setConnection({ ...connection, api_key: v })}
        password
      />
      <div className="connection-bar">
        <span className={`dot ${connectionStatus}`}>{connectionStatus === 'idle' ? '未测试' : connectionStatus === 'testing' ? '测试中…' : connectionStatus === 'ok' ? '连接正常' : '连接失败'}</span>
        <button type="button" className="ghost test-conn" onClick={testConnection} disabled={connectionStatus === 'testing'} title="测试连接">
          <RefreshCw size={13} />{connectionStatus === 'testing' ? '测试中' : '测试连接'}
        </button>
      </div>
      <button className="primary wide" onClick={refreshModels} disabled={modelsLoading || !connection.base_url || !connection.provider}><RefreshCw size={16} />{modelsLoading ? '正在读取模型…' : '刷新本地模型列表'}</button>
      <input value={modelFilter} onChange={e => setModelFilter(e.target.value)} placeholder="搜索模型…" className="model-filter" />
      {connection.provider === 'openai' ? (
        <>
          <Field label="主聊天模型" value={connection.model} set={v => setConnection({ ...connection, model: v })} />
          <Field label="后台记忆提取模型（留空跟随主模型）" value={connection.summary_model} set={v => setConnection({ ...connection, summary_model: v })} />
        </>
      ) : (
        <>
          <label>
            主聊天模型
            <select value={connection.model} onChange={e => void saveConnection({ ...connection, model: e.target.value }, false)}>
              {!visibleModels.some(m => m.id === connection.model) && <option value={connection.model}>{connection.model}</option>}
              {visibleModels.map(model => <option key={model.id} value={model.id}>{model.displayName}</option>)}
            </select>
          </label>
          <label>
            后台记忆提取模型
            <select value={connection.summary_model} onChange={e => void saveConnection({ ...connection, summary_model: e.target.value }, false)}>
              <option value="">跟随主聊天模型（不额外加载权重）</option>
              {!visibleModels.some(m => m.id === connection.summary_model) && connection.summary_model && <option value={connection.summary_model}>{connection.summary_model}</option>}
              {visibleModels.map(model => <option key={model.id} value={model.id}>{model.displayName}</option>)}
            </select>
          </label>
          <label>
            后台模型地址（留空跟随主模型）
            <input value={connection.summary_base_url} onChange={e => setConnection({ ...connection, summary_base_url: e.target.value })} placeholder="http://127.0.0.1:11434" />
          </label>
          <label>
            后台模型显存层数
            <b>{connection.summary_model ? (connection.summary_num_gpu ? `${connection.summary_num_gpu} 层` : '纯 CPU') : '跟随主模型'}</b>
            <input type="range" min="0" max="99" step="1" value={connection.summary_num_gpu ?? 0} disabled={!connection.summary_model} onChange={e => void saveConnection({ ...connection, summary_num_gpu: Number(e.target.value) }, false)} />
          </label>
        </>
      )}
      <label>
        显存分配层数
        <b>{connection.num_gpu === null ? '自动（推荐）' : `${connection.num_gpu} 层`}</b>
        <input type="range" min="0" max="99" step="1" value={connection.num_gpu ?? 0} onChange={e => changeNumGpu(Number(e.target.value))} />
        <button type="button" onClick={() => changeNumGpu(null)} disabled={connection.num_gpu === null} className="ghost auto-gpu">自动</button>
      </label>
      <small className="settings-help">6GB 显卡建议 12 层；12GB 以上可尝试 99 层。后台提取模型留空时完全跟随主模型，只有一份权重在显存里；主模型走云端时，才需要单独填本地模型与层数。</small>
      <div className="panel-section-title">生成参数</div>
      <label>
        温度（temperature）
        <b>{connection.temperature.toFixed(2)}</b>
        <input type="range" min="0" max="2" step="0.05" value={connection.temperature} onChange={e => setConnection({ ...connection, temperature: Number(e.target.value) })} />
      </label>
      <label>
        Top P（核采样）
        <input type="number" min="0" max="1" step="0.05" value={Math.round(connection.top_p * 100) / 100} onChange={e => setConnection({ ...connection, top_p: Number(e.target.value) })} />
      </label>
      <label>
        频率惩罚
        <input type="number" min="-2" max="2" step="0.1" value={Math.round(connection.frequency_penalty * 100) / 100} onChange={e => setConnection({ ...connection, frequency_penalty: Number(e.target.value) })} />
      </label>
      <label>
        存在惩罚
        <input type="number" min="-2" max="2" step="0.1" value={Math.round(connection.presence_penalty * 100) / 100} onChange={e => setConnection({ ...connection, presence_penalty: Number(e.target.value) })} />
      </label>
      <label>
        重复惩罚
        <input type="number" min="0" max="2" step="0.05" value={Math.round(connection.repetition_penalty * 100) / 100} onChange={e => setConnection({ ...connection, repetition_penalty: Number(e.target.value) })} />
      </label>
      <label>
        上下文窗口（tokens）
        <select value={connection.context_tokens ?? 4096} onChange={e => setConnection({ ...connection, context_tokens: Number(e.target.value) })}>
          <option value={2048}>2048 · 省显存</option>
          <option value={4096}>4096 · 默认</option>
          <option value={8192}>8192 · 记得更多</option>
          <option value={16384}>16384 · 长剧情</option>
        </select>
      </label>
      <small className="settings-help">窗口越大，能记住的对话越多，但显存/内存占用也越高。改完需要重启模型才生效。</small>
      <label>
        最大输出长度（tokens）
        <input type="number" value={connection.max_tokens} onChange={e => setConnection({ ...connection, max_tokens: Number(e.target.value) })} />
      </label>
      <button className="primary wide save-btn" onClick={() => void saveConnection()}>{saved ? <Check size={16} /> : <Settings size={16} />}{saved ? '已保存' : '保存设置'}</button>
      <small className="settings-help auto-save-note">改动会在 0.8 秒后自动写入，这里只是立刻写一遍。</small>
      <small className="settings-help">重复惩罚 1.0–1.1 就能压住复读；频率/存在惩罚一般留 0。</small>
      <div className="panel-section-title">SillyTavern 资产</div>
      <input ref={worldInput} hidden type="file" accept=".json" onChange={e => { importAsset('worldbook', e.target.files?.[0]); e.currentTarget.value = ''; }} />
      <input ref={presetInput} hidden type="file" accept=".json" onChange={e => { importAsset('preset', e.target.files?.[0]); e.currentTarget.value = ''; }} />
      <input ref={regexInput} hidden type="file" accept=".json" onChange={e => { importAsset('regex', e.target.files?.[0]); e.currentTarget.value = ''; }} />
      <div className="compat-grid">
        <button onClick={() => worldInput.current?.click()}><BookOpen size={16} />导入世界书<small>{compat.worldbook} 条</small></button>
        <button onClick={() => presetInput.current?.click()}><SlidersHorizontal size={16} />导入预设</button>
        <button onClick={() => regexInput.current?.click()}><RefreshCw size={16} />导入 Regex<small>{compat.regex} 条</small></button>
        <button onClick={() => exportCard('json')}><Database size={16} />导出 V2 JSON</button>
        <button onClick={() => exportCard('png')}><Sparkles size={16} />导出 V2 PNG</button>
      </div>
      <div className="panel-section-title">Markdown 库（一本书 = 一条对话）</div>
      <label>
        文件夹
        <div className="field-row">
          <input
            value={vaultPath}
            placeholder={vault?.default_path ?? 'D:\\我的库'}
            onChange={e => setVaultPath(e.target.value)}
            title={vault?.path ?? ''}
          />
          <button onClick={() => void saveVaultPath()} disabled={vaultSaving}>
            {vaultSaving ? '切换中…' : '改到这儿'}
          </button>
        </div>
      </label>
      <small className="settings-help">填绝对路径，比如 `D:\我的库\zhuo`。可以是任何位置，不必在项目里；用 Obsidian 打开这个文件夹就行。</small>
      <small className="settings-help">
        {vault
          ? `当前：${vault.path ?? ''} · ${vault.books?.length ?? 0} 本书 · ${vault.messages ?? 0} 条消息`
          : '读取中'}
      </small>
      <div className="compat-grid">
        <button onClick={() => void exportVault()} disabled={exporting}>
          <Database size={16} />{exporting ? '导出中…' : '导出全部对话'}
        </button>
        <button onClick={() => void importVault()} disabled={importing}>
          <FileDown size={16} />{importing ? '读取中…' : '从 Markdown 补回'}
        </button>
        <button onClick={() => void rebuildVault()} disabled={rebuilding}>
          <RefreshCw size={16} />{rebuilding ? '重建中…' : '重建索引与记忆'}
        </button>
      </div>
      {vaultNote && <small className="settings-help">{vaultNote}</small>}
      <small className="settings-help">在 Obsidian 里改过、补写过的正文，点「从 Markdown 补回」会合并进索引（只增不删，认不出对应对话的书会跳过）。启动时也会自动补一次。</small>
      <small className="settings-help">每条对话是一个文件夹（一本书）：正文/ 放剧情，角色/ 道具/ 地点/ 事件/ 设定/ 放这个世界的东西，摘要/ 放折叠后的提要。删对话时书会移进 _回收站/，不会直接删掉。</small>
    </div>
  );
}
