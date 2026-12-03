import type { ReactNode } from "react";
import { providers } from "../../api/providers";
import { pages } from "./settings-pages";
import type { Page } from "./settings-pages";

export function SettingsPage({
  page,
  active,
  action,
  children,
}: {
  readonly page: Page;
  readonly active: Page;
  readonly action?: ReactNode;
  readonly children: ReactNode;
}) {
  const heading = pages.find(({ id }) => id === page);
  const description =
    typeof heading?.description === "function"
      ? heading.description(providers())
      : heading?.description;
  return (
    <section
      className="settings-page"
      id={`settings-page-${page}`}
      role="tabpanel"
      tabIndex={0}
      aria-labelledby={`settings-tab-${page}`}
      hidden={page !== active}
    >
      <header className="settings-page-heading">
        <div>
          <h3>{heading?.title}</h3>
          <p className="meta">{description}</p>
        </div>
        {action}
      </header>
      {children}
    </section>
  );
}
