import { createContext, useCallback, useEffect, useState } from "react";

/** The user's choice: follow the operating system, or a fixed theme. */
export type ThemeSetting = "system" | "light" | "dark";
/** The theme in use once "system" is resolved. */
export type Theme = "light" | "dark";

const STORAGE_KEY = "openbse-theme";
const SYSTEM_DARK = "(prefers-color-scheme: dark)";

function storedSetting(): ThemeSetting {
  const v = typeof localStorage !== "undefined" ? localStorage.getItem(STORAGE_KEY) : null;
  return v === "light" || v === "dark" ? v : "system";
}

function resolve(setting: ThemeSetting): Theme {
  return setting === "system" ? systemTheme() : setting;
}

/** Put the theme on <html> so the CSS variables switch. */
export function applyTheme(theme: Theme) {
  document.documentElement.dataset.theme = theme;
}

/** Apply the saved theme before React renders, so the first paint is right. */
export function applyStoredTheme() {
  applyTheme(resolve(storedSetting()));
}

/**
 * The resolved theme, for components that read the CSS variables into a
 * canvas or 3D scene and must redraw when the theme changes.
 */
export const ThemeContext = createContext<Theme>("dark");

function systemTheme(): Theme {
  return window.matchMedia?.(SYSTEM_DARK).matches === false ? "light" : "dark";
}

/** The theme setting, saved between sessions, and the theme it resolves to. */
export function useThemeSetting() {
  const [setting, setSetting] = useState<ThemeSetting>(storedSetting);
  const [system, setSystem] = useState<Theme>(systemTheme);

  useEffect(() => {
    if (!window.matchMedia) return;
    const mq = window.matchMedia(SYSTEM_DARK);
    const update = () => setSystem(mq.matches ? "dark" : "light");
    mq.addEventListener("change", update);
    return () => mq.removeEventListener("change", update);
  }, []);

  const theme: Theme = setting === "system" ? system : setting;
  // Set during render, not in an effect: components below read the CSS
  // variables while rendering, so the attribute must already be in place.
  if (document.documentElement.dataset.theme !== theme) applyTheme(theme);

  const cycle = useCallback(() => {
    setSetting((s) => {
      const next: ThemeSetting = s === "system" ? "light" : s === "light" ? "dark" : "system";
      if (next === "system") localStorage.removeItem(STORAGE_KEY);
      else localStorage.setItem(STORAGE_KEY, next);
      return next;
    });
  }, []);

  return { setting, theme, cycle };
}
