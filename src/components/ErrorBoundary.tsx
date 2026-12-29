import React from 'react';

type Props = {
  fallback: React.ReactNode;
  children?: React.ReactNode;
};

type State = { broken: boolean };

/**
 * 渲染兜底：包住整页，崩了有交代不白屏；包住单条消息，坏一条只坏一条。
 * 内容本身不丢——消息在库里、记忆在盘上，刷新即恢复。
 */
export default class ErrorBoundary extends React.Component<Props, State> {
  state: State = { broken: false };

  static getDerivedStateFromError(): State {
    return { broken: true };
  }

  componentDidCatch(error: unknown, info: React.ErrorInfo) {
    console.error('[zhuo] 渲染出错，已就地兜底（数据未受影响）:', error, info.componentStack);
  }

  render() {
    return this.state.broken ? this.props.fallback : this.props.children;
  }
}
