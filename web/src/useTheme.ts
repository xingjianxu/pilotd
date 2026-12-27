import { useEffect, useState } from "react";

const storageKey = "pilotd.theme";
const darkMode = "(prefers-color-scheme: dark)";
type Theme = "light" | "dark";

function preference(): Theme | null {
  try {
    const value = localStorage.getItem(storageKey);
    if (value === "light" || value === "dark") return value;
  } catch {
    // A restricted browser may allow theme switching only within this tab.
  }
  return null;
}

export function useTheme() {
  const [selected, setSelected] = useState(preference);
  const [dark, setDark] = useState(() => window.matchMedia(darkMode).matches);
  const theme = selected ?? (dark ? "dark" : "light");

  useEffect(() => {
    if (selected) return;
    const media = window.matchMedia(darkMode);
    const update = () => setDark(media.matches);
    update();
    media.addEventListener("change", update);
    return () => media.removeEventListener("change", update);
  }, [selected]);

  useEffect(() => {
    document.documentElement.style.colorScheme = theme;
  }, [theme]);

  function toggleTheme() {
    const next = theme === "light" ? "dark" : "light";
    setSelected(next);
    try {
      localStorage.setItem(storageKey, next);
    } catch {
      // The in-memory choice still applies to this session.
    }
  }

  return { theme, toggleTheme };
}
