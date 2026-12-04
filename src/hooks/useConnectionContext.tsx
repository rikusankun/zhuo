import { createContext, useContext, useState, useEffect, type ReactNode } from 'react';
import { readPersona, saveLocal } from '../lib/storage';
import type { Connection } from '../api/client';

// 1. 空白默认值：首启不预填任何厂商、端点或模型，由用户在设置面板手动连接
export type Persona = { id: string; name: string; description: string };

const DEFAULT_PERSONA: Persona = { id: 'p-default', name: '用户', description: '' };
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

const PERSONAS_KEY = 'zhuo.personas';
const ACTIVE_PERSONA_KEY = 'zhuo.persona.active';

function loadPersonas(): Persona[] {
  try {
    const raw = localStorage.getItem(PERSONAS_KEY);
    if (raw) {
      const arr = JSON.parse(raw) as Persona[];
      if (Array.isArray(arr) && arr.length) {
        return arr.map((p, i) => ({
          id: p.id || `p-${i}`,
          name: p.name || '用户',
          description: p.description || '',
        }));
      }
    }
    const legacy = readPersona();
    if (legacy && (legacy.name || legacy.description)) {
      return [{ id: 'p-default', name: legacy.name, description: legacy.description }];
    }
  } catch { /* 存储损坏就回默认 */ }
  return [DEFAULT_PERSONA];
}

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
export function PersonaProvider({ children }: { children: ReactNode }) {
  const [personas, setPersonas] = useState<Persona[]>(loadPersonas);
  const [activeId, setActiveId] = useState<string>(() => {
    try {
      const saved = localStorage.getItem(ACTIVE_PERSONA_KEY);
      if (saved) return saved;
    } catch { /* ignore */ }
    return personas[0]?.id || 'p-default';
  });

  const persona = personas.find(p => p.id === activeId) || personas[0] || DEFAULT_PERSONA;

  useEffect(() => {
    saveLocal(PERSONAS_KEY, personas);
  }, [personas]);

  useEffect(() => {
    saveLocal(ACTIVE_PERSONA_KEY, activeId);
  }, [activeId]);

  const setPersona = (p: { name: string; description: string }) => {
    setPersonas(list => list.map(x => x.id === persona.id ? { ...x, name: p.name, description: p.description } : x));
  };

  const selectPersona = (id: string) => {
    if (personas.some(p => p.id === id)) setActiveId(id);
  };

  const createPersona = (name?: string) => {
    const id = `p-${Date.now()}`;
    setPersonas(list => [...list, { id, name: name || '新身份', description: '' }]);
    setActiveId(id);
  };

  const deletePersona = (id: string) => {
    setPersonas(list => {
      if (list.length <= 1) return list;
      const next = list.filter(x => x.id !== id);
      if (id === activeId) setActiveId(next[0].id);
      return next;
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