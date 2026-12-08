// 人设（Persona）的唯一存储口：读写都从这里走，别再散落到各处的 localStorage。
//
// 为什么单独一个模块：以前「当前人设」有两套存储——`zhuo.personas`（多身份列表，
// 「个性与上下文」面板改的是它）和 `zhuo.persona`（单个身份，发给模型的是它）。
// 两套各写各的，面板里改了人设，模型那边永远看不到，所以「改了永不生效」。
//
// 现在统一成一个 key：`zhuo.personas` 存 `{ activeId, personas }`。
// 旧 key 只在迁移时读一次，读完就清掉：
//   - `zhuo.personas` 是数组 → 旧的多身份列表格式，配合 `zhuo.persona.active` 取当前项；
//   - `zhuo.persona` 是对象 → 旧的单个人设（发给模型的那份），搬成列表里的一项。

export type Persona = { id: string; name: string; description: string };

/** 规范存储：当前项 + 全部人设 */
export type PersonaState = { activeId: string; personas: Persona[] };

/** 规范 key：唯一真源 */
export const PERSONAS_KEY = 'zhuo.personas';
/** 旧 key：多身份列表里的「当前项」指针，迁移后不再写 */
export const LEGACY_ACTIVE_KEY = 'zhuo.persona.active';
/** 旧 key：单个人设（发给模型的那份），迁移后不再写 */
export const LEGACY_SINGLE_KEY = 'zhuo.persona';

export const DEFAULT_PERSONA: Persona = { id: 'p-default', name: '用户', description: '' };

/** localStorage 的最小面：测试里塞个假的就能跑 */
export type StorageLike = {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem(key: string): void;
};

function browserStorage(): StorageLike | null {
  try {
    if (typeof window === 'undefined' || !window.localStorage) return null;
    return window.localStorage;
  } catch {
    // 隐私模式等场景下访问 localStorage 会直接抛
    return null;
  }
}

function safeGet(storage: StorageLike | null, key: string): string | null {
  if (!storage) return null;
  try {
    return storage.getItem(key);
  } catch {
    return null;
  }
}

function safeSet(storage: StorageLike | null, key: string, value: string): void {
  if (!storage) return;
  try {
    storage.setItem(key, value);
  } catch {
    // 配额满或被禁：人设存不下不该把界面搞崩
  }
}

function safeRemove(storage: StorageLike | null, key: string): void {
  if (!storage) return;
  try {
    storage.removeItem(key);
  } catch {
    /* 同上，删不掉就算了 */
  }
}

function parse(raw: string | null): unknown {
  if (!raw) return null;
  try {
    return JSON.parse(raw);
  } catch {
    return null;
  }
}

function sanitizePersona(value: unknown, index: number): Persona | null {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return null;
  const raw = value as Record<string, unknown>;
  const name = typeof raw.name === 'string' ? raw.name : '';
  const description = typeof raw.description === 'string' ? raw.description : '';
  const id = typeof raw.id === 'string' && raw.id.trim() ? raw.id.trim() : `p-${index}`;
  return { id, name, description };
}

/** 当前项指针失效（人设被删了）时，落到列表第一项 */
function pickActive(activeId: string, personas: Persona[]): string {
  if (!personas.length) return '';
  return personas.some(p => p.id === activeId) ? activeId : personas[0].id;
}

/**
 * 读人设，顺带做一次性迁移。
 *
 * 迁移顺序：新格式 → 旧数组格式 → 旧单个人设 → 默认。
 * 迁移只在「规范 key 里还没有规范格式」时发生，迁移完就写回规范 key 并清掉旧 key，
 * 所以这段逻辑跑一次和跑一百次结果一样。
 */
export function readPersonaState(storage: StorageLike | null = browserStorage()): PersonaState {
  const raw = safeGet(storage, PERSONAS_KEY);
  const parsed = parse(raw);

  // 已是规范格式：直接用，旧 key 一律不碰
  if (
    parsed &&
    typeof parsed === 'object' &&
    !Array.isArray(parsed) &&
    Array.isArray((parsed as { personas?: unknown }).personas)
  ) {
    const personas = ((parsed as { personas: unknown[] }).personas)
      .map(sanitizePersona)
      .filter((p): p is Persona => p !== null);
    const activeRaw = (parsed as { activeId?: unknown }).activeId;
    const activeId = typeof activeRaw === 'string' ? activeRaw : '';
    return { activeId: pickActive(activeId, personas), personas };
  }

  // 旧格式：数组 + 单独的 active 指针
  if (Array.isArray(parsed)) {
    const personas = parsed
      .map(sanitizePersona)
      .filter((p): p is Persona => p !== null);
    const list = personas.length ? personas : [DEFAULT_PERSONA];
    const activeRaw = safeGet(storage, LEGACY_ACTIVE_KEY) ?? '';
    const state: PersonaState = { activeId: pickActive(activeRaw, list), personas: list };
    writePersonaState(state, storage);
    safeRemove(storage, LEGACY_ACTIVE_KEY);
    return state;
  }

  // 没有列表：老版本可能只有单个人设，搬成列表里的一项
  const legacySingle = parse(safeGet(storage, LEGACY_SINGLE_KEY));
  let personas: Persona[];
  if (legacySingle && typeof legacySingle === 'object' && !Array.isArray(legacySingle)) {
    const raw = legacySingle as Record<string, unknown>;
    personas = [
      {
        id: DEFAULT_PERSONA.id,
        name: typeof raw.name === 'string' ? raw.name : DEFAULT_PERSONA.name,
        description: typeof raw.description === 'string' ? raw.description : '',
      },
    ];
  } else {
    personas = [DEFAULT_PERSONA];
  }
  const state: PersonaState = { activeId: personas[0].id, personas };
  writePersonaState(state, storage);
  safeRemove(storage, LEGACY_SINGLE_KEY);
  return state;
}

/** 写人设：只写规范 key */
export function writePersonaState(
  state: PersonaState,
  storage: StorageLike | null = browserStorage(),
): void {
  safeSet(storage, PERSONAS_KEY, JSON.stringify({ activeId: state.activeId, personas: state.personas }));
}

/** 当前人设（列表里指针指向的那一项） */
export function activePersona(state: PersonaState): Persona {
  return state.personas.find(p => p.id === state.activeId) ?? state.personas[0] ?? DEFAULT_PERSONA;
}
