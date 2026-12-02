import type { ReactNode } from "react";

export function Policy({
  title,
  description,
  notice,
  children,
}: {
  readonly title: string;
  readonly description: string;
  readonly notice?: ReactNode;
  readonly children: ReactNode;
}) {
  return (
    <div className="settings-policy">
      <div>
        <strong>{title}</strong>
        <p className="meta">{description}</p>
        {notice}
      </div>
      {children}
    </div>
  );
}
