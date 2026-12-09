import { useContext, useMemo } from "react";
import { ThemeContext } from "./theme";

/**
 * Chart colours from the editor's theme variables on `:root`, so ECharts
 * (which draws on a canvas and can't use `var(--…)`) follows the theme.
 * The fallbacks are the dark theme's values.
 */
export interface ChartTheme {
  text: string;
  secondary: string;
  muted: string;
  border: string;
  panel: string;
  background: string;
  accent: string;
  accentDim: string;
  green: string;
  yellow: string;
  red: string;
  cyan: string;
  magenta: string;
  orange: string;
  teal: string;
  sky: string;
  ice: string;
  pink: string;
  gold: string;
  olive: string;
  /** Lines drawn along the edges of 3D surfaces */
  edge3d: string;
}

export function chartTheme(): ChartTheme {
  const cs = getComputedStyle(document.documentElement);
  const v = (name: string, fallback: string) => cs.getPropertyValue(name).trim() || fallback;
  return {
    text: v("--text-primary", "#c0caf5"),
    secondary: v("--text-secondary", "#9aa5ce"),
    muted: v("--text-muted", "#565f89"),
    border: v("--border", "#2f3146"),
    panel: v("--bg-secondary", "#1f2033"),
    background: v("--bg-primary", "#1a1b26"),
    accent: v("--accent", "#7aa2f7"),
    accentDim: v("--accent-dim", "#3d59a1"),
    green: v("--green", "#9ece6a"),
    yellow: v("--yellow", "#e0af68"),
    red: v("--red", "#f7768e"),
    cyan: v("--cyan", "#7dcfff"),
    magenta: v("--magenta", "#bb9af7"),
    orange: v("--orange", "#ff9e64"),
    teal: v("--teal", "#73daca"),
    sky: v("--sky", "#2ac3de"),
    ice: v("--ice", "#b4f9f8"),
    pink: v("--pink", "#ff007c"),
    gold: v("--gold", "#d4a95a"),
    olive: v("--olive", "#73a35a"),
    edge3d: v("--edge-3d", "#1a1b26"),
  };
}

/** Distinct series colours, theme colours first, for multi-line charts. */
export function seriesPalette(t: ChartTheme): string[] {
  return [
    t.accent, t.green, t.red, t.yellow, t.cyan,
    t.magenta, t.orange, t.teal, t.text, t.sky,
    t.ice, t.pink, t.gold, t.olive,
    // Beyond 14 series: fixed mid-tones that read on light and dark backgrounds
    "#82aaff", "#ff5370", "#f78c6c", "#c3e88d", "#89ddff", "#c792ea",
  ];
}

/** `color` at the given opacity; hex colours become rgba, others are returned unchanged. */
export function withAlpha(color: string, alpha: number): string {
  const m = /^#([0-9a-f]{3}|[0-9a-f]{6})$/i.exec(color.trim());
  if (!m) return color;
  let hex = m[1];
  if (hex.length === 3) hex = hex.split("").map((c) => c + c).join("");
  const n = parseInt(hex, 16);
  return `rgba(${(n >> 16) & 255}, ${(n >> 8) & 255}, ${n & 255}, ${alpha})`;
}

/** The chart colours for the theme in use; recomputed when the theme changes. */
export function useChartTheme(): ChartTheme {
  const theme = useContext(ThemeContext);
  return useMemo(() => {
    void theme;
    return chartTheme();
  }, [theme]);
}
