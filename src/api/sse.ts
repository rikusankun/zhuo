/** 提示词里的一块：多少字、折成多少 token。 */
export type ContextBlock = { label: string; chars: number; tokens: number };

/** 本轮上下文填充明细：窗口多大、用了多少、给生成留了多少、各块占多少。 */
export type ContextUsage = {
  window_tokens: number;
  budget_tokens: number;
  reserve_tokens: number;
  input_tokens: number;
  prompt_chars?: number;
  blocks: ContextBlock[];
};

export type ChatEvent = {
  token?: string;
  processed?: string;
  raw_content?: string;
  error?: string;
  prompt_chars?: number;
  estimated_tokens?: number;
  usage?: { total_tokens?: number };
  context?: ContextUsage;
};

/** Decode complete SSE events, including split UTF-8 and a final frame without a newline.
 *  E6 断线可续：每个 `id:` 行会写进 `idBox`，客户端断线重连时把它当 `Last-Event-ID` 带回去。 */
export async function consumeChatStream(
  stream: ReadableStream<Uint8Array>,
  onEvent: (event: ChatEvent) => void,
  idBox: { value: string | null } = { value: null },
): Promise<void> {
  const reader = stream.getReader();
  const decoder = new TextDecoder();
  let buffer = '';
  let data: string[] = [];
  let finished = false;
  const dispatch = () => {
    if (!data.length) return;
    const raw = data.join('\n').trim();
    data = [];
    if (raw === '[DONE]') { finished = true; return; }
    if (!raw) return;
    const event: unknown = JSON.parse(raw);
    if (!event || typeof event !== 'object' || Array.isArray(event)) {
      throw new Error('无效的流式响应');
    }
    onEvent(event as ChatEvent);
  };
  const line = (value: string) => {
    if (value === '') dispatch();
    else if (value.startsWith('data:')) data.push(value.slice(5).replace(/^ /, ''));
    else if (value.startsWith('id:')) idBox.value = value.slice(3).replace(/^ /, '');
  };
  try {
    while (!finished) {
      const { done, value } = await reader.read();
      buffer += done ? decoder.decode() : decoder.decode(value, { stream: true });
      let boundary: number;
      while ((boundary = buffer.indexOf('\n')) !== -1 && !finished) {
        line(buffer.slice(0, boundary).replace(/\r$/, ''));
        buffer = buffer.slice(boundary + 1);
      }
      if (done) {
        if (buffer) line(buffer.replace(/\r$/, ''));
        dispatch();
        if (!finished) throw new Error('连接提前结束，请刷新对话确认保存状态');
        break;
      }
    }
  } finally {
    await reader.cancel().catch(() => {});
    reader.releaseLock();
  }
}
