import React, { useState, useEffect } from 'react';
import { Square, Send, Image as ImageIcon, X as XIcon, Cpu } from 'lucide-react';
import type { ContextUsage } from '../api/sse';
import { usePersona } from '../hooks/useConnectionContext';

export type ChatComposerProps = {
  input: string;
  setInput: (v: string) => void;
  busy: boolean;
  loading: boolean;
  cardId: string;
  chatId: string;
  send: (override?: string, regenerate?: boolean, model?: string) => void;
  abort: React.RefObject<AbortController | null>;
  promptChars: number | null;
  promptTokens: number | null;
  usage: number | null;
  /** 本轮上下文填充明细：窗口多大、各块各占多少 token。 */
  contextUsage?: ContextUsage | null;
  loreHits: (text: string) => import('../api/client').Lore[];
  connection?: { provider?: string; base_url?: string; model?: string; context_tokens?: number | null };
};

const shortModel = (model?: string) => {
  if (!model) return '未配置模型';
  return (model.split('/').pop() || model).split(':')[0];
};

export function ChatComposer({
  input,
  setInput,
  busy,
  loading,
  cardId,
  chatId,
  send,
  abort,
  promptChars,
  promptTokens,
  usage,
  contextUsage,
  connection,
}: ChatComposerProps) {
  const { persona } = usePersona();
  const [images, setImages] = useState<{ url: string; mime: string }[]>([]);
  const [ctxOpen, setCtxOpen] = useState(false);

  const handleImageChange = (e: React.ChangeEvent<HTMLInputElement>) => {
    const files = e.target.files;
    if (!files) return;
    for (const file of Array.from(files)) {
      if (!file.type.startsWith('image/')) continue;
      const reader = new FileReader();
      reader.onload = () => {
        setImages(prev => [...prev, { url: reader.result as string, mime: file.type }]);
        e.target.value = ''; // 重置输入，允许重复选择同一文件
      };
      reader.readAsDataURL(file);
    }
  };

  const removeImage = (index: number) => {
    setImages(prev => prev.filter((_, i) => i !== index));
  };

  const hasContent = input.trim().length > 0 || images.length > 0;

  // 发送后 input 被 useConversation 清空，同步清空图像状态
  useEffect(() => {
    if (input === '' && images.length > 0) {
      setImages([]);
    }
  }, [input, images]);
  // 提示词预算与后端 prompt::budget_chars 对齐：窗口 − 生成预留 512，封顶 2560 token，
  // 再按 1.45 字/token 折成字符上限。条形图的分母用「提示词预算」而不是模型总窗口，
  // 这样「填了多少」直接对应「还能不能再塞」。
  const ctx = contextUsage;
  const windowTokens = ctx?.window_tokens ?? (connection?.context_tokens ?? 3072);
  const budgetTokens = ctx?.budget_tokens ?? Math.min(Math.max(windowTokens - 512, 0), 2560);
  const budgetChars = Math.max(1200, Math.floor((budgetTokens * 100) / 145));
  const usedTokens = ctx ? Math.min(ctx.input_tokens, budgetTokens) : 0;
  const freeTokens = ctx ? Math.max(0, budgetTokens - usedTokens) : 0;
  const usedPct = budgetTokens ? (usedTokens / budgetTokens) * 100 : 0;
  const share = (tokens: number) => (budgetTokens ? `${(tokens / budgetTokens) * 100}%` : '0%');

  return (
    <div className="composer-wrap">
      {ctx && (
        <div className="ctx-meter">
          <button
            type="button"
            className="ctx-head"
            onClick={() => setCtxOpen(v => !v)}
            aria-expanded={ctxOpen}
            title="这一轮到底塞了什么、各占多少 token"
          >
            <span className="ctx-title">上下文</span>
            <span className="ctx-bar">
              {ctx.blocks.map((b, i) => (
                <i
                  key={b.label}
                  className={`ctx-seg seg-${i % 6}`}
                  style={{ width: share(b.tokens) }}
                  title={`${b.label}：${b.tokens} tokens`}
                />
              ))}
              <i
                className="ctx-seg seg-free"
                style={{ width: share(freeTokens) }}
                title={`预算内还空着：${freeTokens} tokens`}
              />
            </span>
            <span className="ctx-num">
              {usedTokens.toLocaleString()} / {budgetTokens.toLocaleString()} tok
            </span>
            <span className={`ctx-pct ${usedPct > 90 ? 'hot' : ''}`}>{usedPct.toFixed(0)}%</span>
            {usage ? <span className="ctx-real">服务端实报 {usage}</span> : null}
            <span className="ctx-toggle">{ctxOpen ? '收起' : '明细'}</span>
          </button>
          {ctxOpen && (
            <div className="ctx-detail">
              {ctx.blocks.map((b, i) => (
                <div className="ctx-row" key={b.label}>
                  <i className={`ctx-dot seg-${i % 6}`} />
                  <span className="ctx-row-label">{b.label}</span>
                  <span className="ctx-row-chars">{b.chars.toLocaleString()} 字</span>
                  <span className="ctx-row-tokens">{b.tokens.toLocaleString()} tok</span>
                  <span className="ctx-row-pct">{share(b.tokens)}</span>
                </div>
              ))}
              <div className="ctx-row muted">
                <i className="ctx-dot seg-free" />
                <span className="ctx-row-label">预算内还空着</span>
                <span className="ctx-row-chars">—</span>
                <span className="ctx-row-tokens">{freeTokens.toLocaleString()} tok</span>
                <span className="ctx-row-pct">{share(freeTokens)}</span>
              </div>
              <div className="ctx-foot">
                <div>
                  提示词 {promptChars ?? ctx.prompt_chars ?? 0} 字（上限 {budgetChars} 字） · 模型窗口{' '}
                  {windowTokens.toLocaleString()} tok · 回复预留 {ctx.reserve_tokens} tok
                </div>
                <div>
                  {usage
                    ? `本轮服务端实报 ${usage} tokens（输入 + 输出，以上为发出前的本机估算）`
                    : '服务端真实用量等这轮回复结束'}
                </div>
              </div>
            </div>
          )}
        </div>
      )}
      {!ctx && (promptChars !== null || usage) && (
        <div className="usage">
          {promptChars !== null && (
            <>
              提示词 {promptChars}/{budgetChars} 字
              {promptTokens !== null ? ` · 估算 ${promptTokens} tokens` : ''}
            </>
          )}
          {promptChars !== null && usage ? ' · ' : ''}
          {usage && `本轮 ${usage} tokens`}
        </div>
      )}
      <div className="composer">
        <textarea
          rows={1}
          value={input}
          disabled={busy || loading || !cardId}
          onChange={e => setInput(e.target.value)}
          onKeyDown={e => {
            if (e.key === 'Enter' && !e.shiftKey && !e.nativeEvent.isComposing) {
              e.preventDefault();
              if (images.length > 0) {
                setInput(input + images.map(img => `\n![Image](${img.url})`).join(''));
              }
              send(undefined, false, undefined);
            }
          }}
          placeholder={chatId ? `以 ${persona.name} 的身份说话，或输入动作…` : '新建对话并发送消息…'}
        />
        {images.length > 0 && (
          <div className="image-preview">
            {images.map((img, i) => (
              <div key={i} className="image-preview-item">
                <img src={img.url} alt="preview" />
                <button
                  type="button"
                  className="image-preview-remove"
                  onClick={() => removeImage(i)}
                  aria-label="移除图像"
                >
                  <XIcon size={14} />
                </button>
              </div>
            ))}
          </div>
        )}
        <div className="composer-bar">
          <label className="chip image-upload" title="添加图像">
            <ImageIcon size={13} />
            <span>图像</span>
            <input type="file" accept="image/*" multiple onChange={handleImageChange} style={{ display: 'none' }} />
          </label>
          <span className="chip model-chip" title={connection?.model || '未配置模型'}>
            <Cpu size={13} />
            <span>{shortModel(connection?.model)}</span>
          </span>
          <div className="composer-grow" />
          <span className="composer-hint-inline">Enter 发送 · Shift + Enter 换行</span>
          <button
            className={`send ${busy ? 'stop' : ''}`}
            onClick={() => {
              if (busy) {
                abort.current?.abort();
              } else if (connection?.provider && connection?.base_url) {
                if (images.length > 0) {
                  setInput(input + images.map(img => `\n![Image](${img.url})`).join(''));
                }
                send(undefined, false, undefined);
              }
            }}
            disabled={!busy && (!hasContent || loading || !cardId || !connection?.provider || !connection?.base_url)}
          >
            {busy ? <Square size={17} /> : <Send size={18} />}
          </button>
        </div>
      </div>
    </div>
  );
}
