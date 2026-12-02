import { initials } from "../../lib/initials";
import { formatActivityTime } from "../../lib/presentation";

export function ReviewPerson({
  name,
  role,
  updatedAt,
  arrow,
}: {
  readonly name?: string | undefined;
  readonly role: "Author" | "Assignee";
  readonly updatedAt?: string;
  readonly arrow: boolean;
}) {
  const label = name?.trim() || (role === "Author" ? "Not available" : "Unassigned");
  return (
    <div className="row-person" aria-label={`${role}: ${label}`}>
      <span className="avatar" aria-hidden="true">
        {(name && initials(name, "first-and-last-utf16")) || "—"}
      </span>
      <div className="row-person-name">
        <strong title={label}>{label}</strong>
        <small>
          {role}
          {updatedAt && ` · ${formatActivityTime(updatedAt)}`}
        </small>
      </div>
      {arrow && (
        <span className="row-arrow" aria-hidden="true">
          ›
        </span>
      )}
    </div>
  );
}
