import { createContext, useContext, useState, useEffect, type ReactNode } from 'react';
import {
  activePersona,
  readPersonaState,
  writePersonaState,
  type PersonaState,
} from '../lib/personaStore';
import type { Connection } from '../api/client';

// 1. 空白默认值：首启不预填任何厂商、端点或模型，由用户在设置面板手动连接
export type Persona = { id: string; name: string; description: string };

const DEFAULT_CONNECTION: Connection = { 
  provider: 'openai_compatible',
  base_url: '', 
  api_key: '', 
  model: '', 
  summary_model: '',
  summary_base_url: '',
  summary_num_gpu: null, 
  num_gpu: 0,
  temperature: 0.8, 
  max_tokens: 1024, 
  top_p: 1.0, 
  frequency_penalty: 0.0, 
  presence_penalty: 0.0, 
  repetition_penalty: 1.0
};

// 人设的读写只在 `lib/personaStore` 一处：以前「面板改的列表」和「发给模型的单个人设」
// 是两套 key，各写各的，所以面板里改完永远不生效。

// 2. 创建 Context（注意：这里必须定义，否则 Provider 无法工作）
const PersonaContext = createContext<{ 
  persona: Persona;
  personas: Persona[];
  setPersona: (p: { name: string; description: string }) => void;
  selectPersona: (id: string) => void;
  createPersona: (name?: string) => void;
  deletePersona: (id: string) => void;
} | null>(null);

const ConnectionContext = createContext<{ 
  connection: Connection; 
  setConnection: (c: Connection) => void; 
} | null>(null);

// 3. 自包含型 PersonaProvider（支持多身份切换）
// 状态来自 personaStore：读的时候顺带把旧的两套 key 迁移成规范格式。
export function PersonaProvider({ children }: { children: ReactNode }) {
  const [state, setState] = useState<PersonaState>(readPersonaState);
  const { personas } = state;
  const persona = activePersona(state);

  useEffect(() => {
    writePersonaState(state);
  }, [state]);

  const setPersona = (p: { name: string; description: string }) => {
    setState(s => ({
      ...s,
      personas: s.personas.map(x => x.id === activePersona(s).id ? { ...x, name: p.name, description: p.description } : x),
    }));
  };

  const selectPersona = (id: string) => {
    setState(s => (s.personas.some(p => p.id === id) ? { ...s, activeId: id } : s));
  };

  const createPersona = (name?: string) => {
    const id = `p-${Date.now()}`;
    setState(s => ({
      activeId: id,
      personas: [...s.personas, { id, name: name || '新身份', description: '' }],
    }));
  };

  const deletePersona = (id: string) => {
    setState(s => {
      if (s.personas.length <= 1) return s;
      const next = s.personas.filter(x => x.id !== id);
      // 删掉的正好是当前项：落到剩下的第一项，别留一个指向空处的指针
      const active = next.some(p => p.id === s.activeId) ? s.activeId : next[0].id;
      return { activeId: active, personas: next };
    });
  };

  return (
    <PersonaContext.Provider value={{ persona, personas, setPersona, selectPersona, createPersona, deletePersona }}>
      {children}
    </PersonaContext.Provider>
  );
}

// 4. 自包含型 ConnectionProvider
export function ConnectionProvider({ children }: { children: ReactNode }) {
  const [connection, setConnection] = useState<Connection>(DEFAULT_CONNECTION);
  
  // 可选：在这里添加从 API 或 localStorage 加载连接配置的逻辑
  // useEffect(() => { ... }, []);
  
  return (
    <ConnectionContext.Provider value={{ connection, setConnection }}>
      {children}
    </ConnectionContext.Provider>
  );
}

// 5. 配套 Consumer Hooks（这就是 UserMenu.tsx 报错缺失的部分）
export function usePersona() {
  const ctx = useContext(PersonaContext);
  if (!ctx) throw new Error('usePersona must be used within a PersonaProvider');
  return ctx;
}

export function useConnection() {
  const ctx = useContext(ConnectionContext);
  if (!ctx) throw new Error('useConnection must be used within a ConnectionProvider');
  return ctx;
}