import { useEffect, useLayoutEffect, useState } from "react";

export const palettes = ["blue", "violet"] as const;
export const modes = ["system", "light", "dark"] as const;
export const spacings = ["regular", "compact"] as const;
const STORAGE_KEY = "reviewq.v1.appearance";
const COLOR_QUERY = "(prefers-color-scheme: dark)";

export type Appearance = {
  readonly palette: (typeof palettes)[number];
  readonly mode: (typeof modes)[number];
  readonly spacing: (typeof spacings)[number];
};

// The appearance before any is saved.
const DEFAULT_APPEARANCE: Appearance = { palette: "blue", mode: "dark", spacing: "regular" };

export function useAppearance() {
  const [appearance, setAppearance] = useState(readAppearance);

  useEffect(() => {
    function refresh(event: StorageEvent) {
      if (event.key === STORAGE_KEY || event.key === null) setAppearance(readAppearance());
    }
    window.addEventListener("storage", refresh);
    return () => window.removeEventListener("storage", refresh);
  }, []);

  useLayoutEffect(() => {
    const system = window.matchMedia(COLOR_QUERY);
    function apply() {
      const { dataset } = document.documentElement;
      dataset.palette = appearance.palette;
      dataset.theme =
        appearance.mode === "system" ? (system.matches ? "dark" : "light") : appearance.mode;
      dataset.density = appearance.spacing;
    }
    apply();
    if (appearance.mode === "system") system.addEventListener("change", apply);
    return () => system.removeEventListener("change", apply);
  }, [appearance]);

  return {
    appearance,
    change: (next: Appearance) => {
      setAppearance(next);
      try {
        localStorage.setItem(STORAGE_KEY, JSON.stringify(next));
      } catch {
        // Keep the chosen appearance for the current page when storage is disabled.
      }
    },
  };
}

function readAppearance(): Appearance {
  try {
    const saved: unknown = JSON.parse(localStorage.getItem(STORAGE_KEY) ?? "null");
    if (!saved || typeof saved !== "object") return DEFAULT_APPEARANCE;
    return {
      palette: choice(palettes, "palette" in saved && saved.palette, DEFAULT_APPEARANCE.palette),
      mode: choice(modes, "mode" in saved && saved.mode, DEFAULT_APPEARANCE.mode),
      spacing: choice(spacings, "spacing" in saved && saved.spacing, DEFAULT_APPEARANCE.spacing),
    };
  } catch {
    return DEFAULT_APPEARANCE;
  }
}

function choice<T extends string>(values: readonly T[], value: unknown, fallback: T): T {
  return values.find((item) => item === value) ?? fallback;
}
