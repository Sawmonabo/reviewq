import { useState } from "react";
import { savedValue, saveValue } from "../../lib/view-preferences";
import { pages } from "./settings-pages";
import type { Page } from "./settings-pages";

// The open settings page, kept for this tab.
export function useSettingsPage() {
  const [active, setActive] = useState(() => savedPage(savedValue("settings.page")));
  return {
    active,
    select: (page: Page) => {
      setActive(page);
      saveValue("settings.page", page);
    },
  };
}

function savedPage(value: unknown): Page {
  return pages.find(({ id }) => id === value)?.id ?? "connections";
}
