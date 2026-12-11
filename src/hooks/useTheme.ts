import { useCallback, useEffect, useState } from 'react';

/** 三态：跟随系统 / 夜 / 日。存的是「用户的选择」，不是当前生效的那一个。 */
export type ThemeMode = 'system' | 'night' | 'day';
export type ResolvedTheme = 'night' | 'day';

const STORAGE_KEY = 'zhuo-theme';
const LIGHT_QUERY = '(prefers-color-scheme: light)';

export function readThemeMode(): ThemeMode {
  // `?theme=day` 直接落在这一屏：截图、演示、排查配色时不用先点进设置
  try {
    const forced = new URLSearchParams(window.location.search).get('theme');
    if (forced === 'day' || forced === 'night') return forced;
  } catch {
    // 非浏览器环境（测试里跑）没有 location，忽略
  }
  try {
    const saved = localStorage.getItem(STORAGE_KEY);
    if (saved === 'day' || saved === 'night' || saved === 'system') return saved;
  } catch {
    // 隐私模式禁用 localStorage：当作跟随系统，不报错
  }
  return 'system';
}

function systemTheme(): ResolvedTheme {
  if (typeof window === 'undefined' || !window.matchMedia) return 'night';
  return window.matchMedia(LIGHT_QUERY).matches ? 'day' : 'night';
}

export function resolveTheme(mode: ThemeMode): ResolvedTheme {
  return mode === 'system' ? systemTheme() : mode;
}

/**
 * 主题只落到 `<html data-theme>`，样式表靠 token 自己变。
 *
 * 不在 JS 里改颜色：两套主题的每个颜色都在 CSS 顶部定义过一次，
 * 这里只负责「现在是哪一套」，组件层不需要知道有主题这回事。
 */
export function useTheme() {
  const [mode, setModeState] = useState<ThemeMode>(readThemeMode);

  useEffect(() => {
    document.documentElement.dataset.theme = resolveTheme(mode);
    if (mode !== 'system' || !window.matchMedia) return;
    const mq = window.matchMedia(LIGHT_QUERY);
    const onChange = () => {
      document.documentElement.dataset.theme = resolveTheme('system');
    };
    mq.addEventListener?.('change', onChange);
    return () => mq.removeEventListener?.('change', onChange);
  }, [mode]);

  const setMode = useCallback((next: ThemeMode) => {
    setModeState(next);
    try {
      localStorage.setItem(STORAGE_KEY, next);
    } catch {
      // 存不下也只是下次回到跟随系统，不影响本次切换
    }
  }, []);

  return { mode, theme: resolveTheme(mode), setMode };
}