export type ApiError = { error: string };
export type ApiResult<T> = T | ApiError;

export type Card = { id: string; name: string; description: string; first_mes: string; mes_example?: string };
export type Chat = {
  id: string;
  card: string;
  title: string;
  created_at: string;
  updated_at: string;
};
export type CardOverrides = {
  mes_example?: string;
  system_prompt?: string;
  post_history?: string;
  description?: string;
};
export type Message = {
  id?: number;
  role: 'user' | 'assistant' | 'system';
  content: string;
  created_at?: string;
};
export type Memory = {
  id: number;
  summary: string;
  /** 去掉〔待确认〕标记后的展示文本 */
  display?: string;
  created_at: string;
  source_round: number;
  confidence?: 'high' | 'mid';
  /** B2 引证：模型抽取时引用的原文一句（q） */
  evidence?: string;
  /** B2 引证位置：卷1#12 */
  evidence_ref?: string;
};
/** B2 注入台账：一轮里真正喂给模型的一个条目 */
export type InjectionEntry = {
  channel: string;
  hit_key: string;
  title: string;
  chars: number;
};
export type InjectionRound = {
  round: number;
  created_at: string;
  entries: InjectionEntry[];
};
export type MemorySource = {
  ok?: boolean;
  found?: boolean;
  summary?: string;
  display?: string;
  evidence?: string;
  evidence_ref?: string;
  source_round?: number;
  created_at?: string;
  error?: string;
};
/** 一本实体笔记：md 里的「记忆」「待确认」「演化」三区 */
export type DoctorFinding = { check: string; path: string; message: string };
export type DoctorReport = { ok: boolean; files: number; findings: DoctorFinding[] };

export type EntityNote = {
  category: string;
  name: string;
  memory: string[];
  pending: string[];
  /** 演化轨迹：合并 / 纠错 / 晋升 / 归档 的记录（带日期） */
  evolution?: string[];
};
export type Connection = {
  provider: string;
  base_url: string;
  api_key: string;
  model: string;
  summary_model: string;
  summary_base_url: string;
  summary_num_gpu: number | null;
  num_gpu: number | null;
  temperature: number;
  max_tokens: number;
  top_p: number;
  frequency_penalty: number;
  presence_penalty: number;
  repetition_penalty: number;
  context_tokens?: number | null;
};
export type Model = { id: string; displayName: string };
export type Lore = { id: string; keys: string; content: string; enabled: boolean };
export type RegexScript = {
  script_name?: string;
  scriptName?: string;
  find_regex?: string;
  findRegex?: string;
  replace_string?: string;
  replaceString?: string;
  placement?: number[];
  disabled?: boolean;
  prompt_only?: boolean;
  promptOnly?: boolean;
};
export type CompatibilityAsset = 'worldbook' | 'preset' | 'regex';
export type ChatImage = {
  url: string;
  mime: string;
};
export type ChatInput = {
  card: string;
  chat_id: string;
  message: string;
  display_message: string;
  regenerate?: boolean;
  persona: { name: string; description: string };
  lore_entries: Lore[];
  model?: string;
  images?: ChatImage[];
};

async function requestJson<T>(path: string, init?: RequestInit): Promise<ApiResult<T>> {
  const response = await fetch(path, init);
  let payload: unknown;
  try {
    payload = await response.json();
  } catch {
    if (response.ok) throw new Error(`Invalid JSON response (HTTP ${response.status})`);
  }
  if (!response.ok) {
    const message =
      typeof payload === 'object' &&
      payload !== null &&
      'error' in payload &&
      typeof payload.error === 'string'
        ? payload.error
        : `HTTP ${response.status}`;
    // 统一按「返回值里带 error」交给调用方，而不是 throw：调用方一律用 isApiError 判分支，
    // 这样后端把失败从 200 改成 4xx/5xx 时，前端不需要跟着改控制流。
    return { error: message } as ApiResult<T>;
  }
  return payload as ApiResult<T>;
}

function jsonBody(method: string, body: unknown): RequestInit {
  return {
    method,
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(body),
  };
}

export function isApiError<T extends object>(result: ApiResult<T>): result is ApiError {
  return typeof result === 'object' && result !== null && 'error' in result;
}

export const api = {
  cards: {
    list: () => requestJson<Card[]>('/api/cards'),
    create: (card: {
      name: string;
      description: string;
      first_mes: string;
      system_prompt: string;
    }) => requestJson<{ ok: boolean; card: Card }>('/api/cards', jsonBody('POST', card)),
    delete: (id: string) =>
      requestJson<{ ok: boolean }>(`/api/cards/${encodeURIComponent(id)}`, {
        method: 'DELETE',
      }),
    import: (filename: string, data: string) =>
      requestJson<{ card: Card }>(
        '/api/cards/import',
        jsonBody('POST', { filename, data }),
      ),
    importAll: (files: { filename: string; data: string }[]) =>
      requestJson<{
        ok: boolean;
        total: number;
        created: number;
        imported: { filename: string; id: string; name: string; created: boolean }[];
        failed: { filename: string; error: string }[];
      }>('/api/cards/import-many', jsonBody('POST', { files })),
    export: (id: string, format: 'json' | 'png') =>
      requestJson<{ filename: string; mime: string; data: string }>(
        `/api/cards/${encodeURIComponent(id)}/export?format=${format}`,
      ),
    overrides: {
      get: (id: string) =>
        requestJson<CardOverrides>(`/api/cards/${encodeURIComponent(id)}/overrides`),
      put: (id: string, data: CardOverrides) =>
        requestJson<{ ok?: boolean }>(
          `/api/cards/${encodeURIComponent(id)}/overrides`,
          jsonBody('PUT', data),
        ),
    },
  },
  chats: {
    list: (card: string) =>
      requestJson<Chat[]>(`/api/chats?card=${encodeURIComponent(card)}`),
    create: (card: string) =>
      requestJson<Chat>('/api/chats', jsonBody('POST', { card })),
    delete: (id: string) =>
      requestJson<{ ok: boolean }>(`/api/chats/${encodeURIComponent(id)}`, {
        method: 'DELETE',
      }),
    rename: (id: string, title: string) =>
      requestJson<{ ok: boolean }>(
        `/api/chats/${encodeURIComponent(id)}`,
        jsonBody('PATCH', { title }),
      ),
  },
  history: {
    get: (chat: string) =>
      requestJson<Message[]>(`/api/history?chat=${encodeURIComponent(chat)}`),
  },
  messages: {
    update: (chat: string, id: number, content: string) =>
      requestJson<{ ok?: boolean }>(
        `/api/messages/${id}`,
        jsonBody('PATCH', { chat, content }),
      ),
    remove: (chat: string, id: number) =>
      requestJson<{ ok?: boolean }>(
        `/api/messages/${id}?chat=${encodeURIComponent(chat)}`,
        { method: 'DELETE' },
      ),
  },
  recap: {
    get: (chat: string) =>
      requestJson<{ summary?: string }>(`/api/recap?chat=${encodeURIComponent(chat)}`),
    put: (chat: string, text: string) =>
      requestJson<{ ok?: boolean; summary?: string }>('/api/recap', jsonBody('PUT', { chat, text })),
    rebuild: (card: string, chat: string) =>
      requestJson<{ ok?: boolean; summary?: string }>(
        '/api/recap/rebuild',
        jsonBody('POST', { card, chat }),
      ),
  },
  ollama: {
    warmup: () => requestJson<{ ok: boolean; model?: string }>('/api/warmup', jsonBody('POST', {})),
  },
  vault: {
    get: () =>
      requestJson<{ path?: string; default_path?: string; exists?: boolean; files?: number; messages?: number; chats?: number; books?: { name: string; entries: number }[] }>(
        '/api/vault',
      ),
    setPath: (path: string) =>
      requestJson<{ ok?: boolean; error?: string }>('/api/vault', jsonBody('PUT', { path })),
    exportAll: () =>
      requestJson<{ ok?: boolean; chats?: number; messages?: number; error?: string }>(
        '/api/vault/export',
        jsonBody('POST', {}),
      ),
    importAll: () =>
      requestJson<{
        ok?: boolean;
        files?: number;
        inserted?: number;
        updated?: number;
        skipped?: number;
        unmatched?: string[];
        failed?: string[];
        error?: string;
      }>('/api/vault/import', jsonBody('POST', {})),
    notes: (chat: string) =>
      requestJson<{
        ok?: boolean;
        book?: string;
        notes?: EntityNote[];
        pending?: number;
        error?: string;
      }>(`/api/vault/notes?chat=${encodeURIComponent(chat)}`),
    promote: (payload: { chat: string; category: string; name: string; line: string }) =>
      requestJson<{ ok?: boolean; error?: string }>('/api/vault/promote', jsonBody('POST', payload)),
    // B7 书库体检：纯只读扫描五类问题
    doctor: (chat: string) =>
      requestJson<{ ok?: boolean; book?: string; report?: DoctorReport; error?: string }>(
        `/api/vault/doctor?chat=${encodeURIComponent(chat)}`,
      ),
    // B7 生成正史：已了线索 ≥3 条后手动触发
    history: (chat: string) =>
      requestJson<{ ok?: boolean; book?: string; history?: string; error?: string }>(
        '/api/vault/history',
        jsonBody('POST', { chat }),
      ),
    // 记忆自进化：合并近义事实、同槽位纠错、待确认晋升，动作写进笔记的「演化」区
    evolve: (chat: string) =>
      requestJson<{
        ok?: boolean;
        actions?: number;
        notes?: { category: string; name: string; actions: string[] }[];
        error?: string;
      }>('/api/vault/evolve', jsonBody('POST', { chat })),
    // 长期记忆只存在全局库里。库被删了、换机器了，就靠 Markdown 现场重搭一遍：
    // 会话索引、正文、长期记忆都能重建，幂等（同一条事实不会写出两行）。
    rebuild: () =>
      requestJson<{
        ok?: boolean;
        index?: { created?: number; chats?: number; skipped?: number };
        import?: { files?: number; inserted?: number; updated?: number; unmatched?: number; failed?: number };
        memories?: { books?: number; inserted?: number; unmatched?: number; failed?: number };
        error?: string;
      }>('/api/vault/rebuild', jsonBody('POST', {})),
  },
  compatibility: {
    get: () => requestJson<{
      regex_scripts?: RegexScript[];
      worldbook?: { entries?: unknown[] };
    }>('/api/compatibility'),
    import: (kind: CompatibilityAsset, filename: string, data: string) =>
      requestJson<{
        connection?: Connection;
        entries?: number;
        scripts?: RegexScript[];
      }>(`/api/compatibility/${kind}`, jsonBody('POST', { filename, data })),
    importChat: (card: string, filename: string, data: string, title = '') =>
      requestJson<{
        ok: boolean;
        chat: { id: string; title: string; card: string };
        messages: number;
        skipped: number;
        empty: number;
      }>('/api/compatibility/chat', jsonBody('POST', { card, filename, data, title })),
  },
  connection: {
    get: () =>
      requestJson<{ connection?: Connection }>('/api/connection'),
    save: (connection: Connection) =>
      requestJson<{ ok: boolean }>('/api/connection', jsonBody('PUT', connection)),
    models: (payload: { provider: string; base_url: string; api_key: string }) =>
      requestJson<{ models?: string[]; error?: string }>('/api/connection/models', jsonBody('POST', payload)),
  },
  chat: {
    stream: async (
      input: ChatInput,
      signal: AbortSignal,
      extraHeaders?: Record<string, string>,
    ): Promise<ReadableStream<Uint8Array>> => {
      const base = jsonBody('POST', input);
      const response = await fetch(
        '/api/chat',
        {
          ...base,
          // extraHeaders 只能叠加，不能整个替换——否则丢 Content-Type，
          // 后端 Json 提取器直接拒 415（E6 断线重连时就栽在这）。
          headers: { ...(base.headers as Record<string, string>), ...extraHeaders },
          signal,
        },
      );
      if (!response.ok || !response.body) {
        throw new Error(`HTTP ${response.status}`);
      }
      return response.body;
    },
  },
  summary: {
    run: (card: string, chat: string) =>
      requestJson<{ ok?: boolean; summary?: string; skipped?: string; error?: string }>(
        '/api/summarize',
        jsonBody('POST', { card, chat, force: true }),
      ),
  },
  memory: {
    list: (card: string) =>
      requestJson<{ memories?: Memory[]; total?: number; uncertain?: number; unprocessed?: number }>(
        `/api/memories?card=${encodeURIComponent(card)}&limit=100`,
      ),
    remove: (card: string, id: number) =>
      requestJson<{ ok?: boolean }>(
        `/api/memories/${id}?card=${encodeURIComponent(card)}`,
        { method: 'DELETE' },
      ),
    // 导出一条角色的全部长期记忆，交给浏览器存成 JSON：
    // 库坏了、换机器了，这是唯一一份能带走的备份。
    exportAll: (card: string) =>
      requestJson<{ ok?: boolean; card?: string; total?: number; memories?: Memory[]; error?: string }>(
        `/api/memories/export?card=${encodeURIComponent(card)}`,
      ),
    // B2 面板来源：按注入台账里的 hit_key（事实键）回查这条记忆的引证原文与位置。
    source: (card: string, key: string) =>
      requestJson<MemorySource>(
        `/api/memories/source?card=${encodeURIComponent(card)}&key=${encodeURIComponent(key)}`,
      ),
    // B6 恢复：把一条带 `@废` 标记的记忆复活。
    restore: (card: string, id: number) =>
      requestJson<{ ok?: boolean; restored?: boolean; error?: string }>(
        '/api/memories/restore',
        jsonBody('POST', { card, id }),
      ),
  },
  injections: {
    // B2 注入台账：最近几轮真正喂给模型的条目与字数（只读）。
    list: (chat: string, limit = 20) =>
      requestJson<{ ok?: boolean; chat?: string; rounds?: InjectionRound[]; error?: string }>(
        `/api/injections?chat=${encodeURIComponent(chat)}&limit=${limit}`,
      ),
  },
  state: {
    get: (card: string) =>
      requestJson<{ state?: Record<string, unknown> | null }>(
        `/api/state?card=${encodeURIComponent(card)}`,
      ),
    save: (card: string, state: object) =>
      requestJson<{ ok: boolean }>('/api/state', jsonBody('PUT', { card, state })),
  },
};
