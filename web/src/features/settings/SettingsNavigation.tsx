import { useEffect } from "react";
import type { KeyboardEvent } from "react";
import { Icon } from "../../components/Icon";
import { pages } from "./settings-pages";
import type { Page } from "./settings-pages";

export function SettingsNavigation({
  active,
  onSelect,
}: {
  readonly active: Page;
  readonly onSelect: (page: Page) => void;
}) {
  useEffect(() => {
    const frame = requestAnimationFrame(() => {
      document.getElementById(`settings-tab-${active}`)?.scrollIntoView({
        block: "nearest",
        inline: "nearest",
      });
    });
    return () => cancelAnimationFrame(frame);
  }, [active]);

  function navigate(event: KeyboardEvent<HTMLDivElement>) {
    const current = pages.findIndex(({ id }) => id === active);
    const last = pages.length - 1;
    let next: number;
    switch (event.key) {
      case "ArrowUp":
      case "ArrowLeft":
        next = current === 0 ? last : current - 1;
        break;
      case "ArrowDown":
      case "ArrowRight":
        next = current === last ? 0 : current + 1;
        break;
      case "Home":
        next = 0;
        break;
      case "End":
        next = last;
        break;
      default:
        return;
    }
    event.preventDefault();
    const id = pages[next]?.id;
    if (!id) return;
    onSelect(id);
    document.getElementById(`settings-tab-${id}`)?.focus();
  }

  return (
    <div className="settings-sidebar">
      <div
        className="settings-tabs"
        role="tablist"
        aria-label="Settings pages"
        onKeyDown={navigate}
      >
        {pages.map(({ id, title, icon, group }) => (
          <div role="presentation" key={id}>
            {group && (
              <p className="settings-tab-group" aria-hidden="true">
                {group}
              </p>
            )}
            <button
              type="button"
              role="tab"
              id={`settings-tab-${id}`}
              aria-selected={active === id}
              aria-controls={`settings-page-${id}`}
              tabIndex={active === id ? 0 : -1}
              onClick={() => onSelect(id)}
            >
              <Icon name={icon} size={17} />
              {title}
            </button>
          </div>
        ))}
      </div>
    </div>
  );
}
