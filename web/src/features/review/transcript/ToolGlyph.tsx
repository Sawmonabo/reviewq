import type { ToolKind } from "../../../api/generated/transcripts";

const glyphs: Readonly<Record<ToolKind, string>> = {
  command: "M4 5h16v14H4z M7 9l3 3-3 3m6 0h4",
  read: "M2 12s4-7 10-7 10 7 10 7-4 7-10 7S2 12 2 12Z M15 12a3 3 0 1 1-6 0 3 3 0 0 1 6 0Z",
  search: "M16 10a6 6 0 1 1-12 0 6 6 0 0 1 12 0Zm-1 5 5 5",
  edit: "M13 3H5v18h14v-7M13 3v6h6m-9 7 7-7 3 3-7 7h-3Z",
  web: "M21 12a9 9 0 1 1-18 0 9 9 0 0 1 18 0Zm-18 0h18M12 3a9 9 0 0 0 0 18m0-18a9 9 0 0 1 0 18",
  image: "M3 4h18v16H3zM3 17l6-6 4 4 3-3 5 5M8 8h.01",
  agent: "M5 7h14v12H5z M12 3v4M2 12v4m20-4v4M9 16h6m-6-5h.01m6 0h.01",
  message: "M4 4h16v12H9l-5 4z M8 8h8m-8 4h5",
  question: "M4 4h16v12H9l-5 4z M10 8a2 2 0 0 1 4 0c0 2-2 1-2 3m0 2h.01",
  plan: "m3 7 2 2 3-4m3 2h10M3 15l2 2 3-4m3 2h10",
  plugin: "M8 3v5m8-5v5M6 8h12v4a6 6 0 0 1-6 6v4m0-4a6 6 0 0 1-6-6Z",
  other: "M14 4a6 6 0 0 0-7 7l-4 4a3 3 0 0 0 4 4l4-4a6 6 0 0 0 7-7l-4 4-4-4Z",
};

export function ToolGlyph({ kind }: { readonly kind: ToolKind }) {
  return (
    <span className="tool-icon" aria-hidden="true">
      <svg
        width="16"
        height="16"
        viewBox="0 0 24 24"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.6"
        strokeLinecap="round"
        strokeLinejoin="round"
      >
        <path d={glyphs[kind]} />
      </svg>
    </span>
  );
}
