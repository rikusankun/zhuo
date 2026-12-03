import React, { useState, useEffect } from 'react';
import { Square, Send, Image as ImageIcon, X as XIcon, Cpu } from 'lucide-react';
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
  connection,
}: ChatComposerProps) {
  const { persona } = usePersona();
  const [images, setImages] = useState<{ url: string; mime: string }[]>([]);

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
  // 与后端 budget_chars 保持一致：context_tokens * 62 / 100，下限 1200
  const budgetChars = Math.max(1200, Math.floor(((connection?.context_tokens ?? 4096) * 62) / 100));
  return (
    <div className="composer-wrap">
      {(promptChars !== null || usage) && (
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
