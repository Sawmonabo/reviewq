const paths = {
  inbox: "M4 6h16v12H4z M4 12h5l1 2h4l1-2h5",
  plug: "M8 15 5 18a2 2 0 0 0 3 3l3-3m-6-8 8 8m-6-6 4-4a3 3 0 0 1 4 0l2 2a3 3 0 0 1 0 4l-4 4m1-11 3-3m1 7 3-3",
  board: "M3 4h18v16H3zm6 0v16m6-16v16",
  automation: "M4 7h16v13H4zm8 0V4m-3 8h.01m6 0h.01m-6 4h6",
  palette:
    "M21 12a9 9 0 1 0-9 9 2.3 2.3 0 0 0 1.7-3.9 1.4 1.4 0 0 1 1-2.4h2.7A3.6 3.6 0 0 0 21 12ZM7 11h.01m3-4h.01m5 0h.01m3 4h.01",
  close: "m6 6 12 12M18 6 6 18",
  more: "M4 12h.01 M12 12h.01 M20 12h.01",
  search: "M15.7 15.7 20 20 M17 11a6 6 0 1 1-12 0 6 6 0 0 1 12 0Z",
  history: "M3 4v5h5 M3.8 8a9 9 0 1 1-.6 6 M12 7v5l3 2",
  refresh: "M20 7v5h-5 M4 17v-5h5 M5.4 8A7 7 0 0 1 17 6l3 6 M4 12l3 6a7 7 0 0 0 11.6-2",
  calendar: "M4 6h16v15H4z M8 3v6m8-6v6M4 11h16M8 15h2m4 0h2m-8 3h2",
  back: "m11 5-7 7 7 7M4 12h16",
  chevron: "m6 9 6 6 6-6",
  chevronLeft: "m14 6-6 6 6 6",
  chevronRight: "m10 6 6 6-6 6",
  file: "M6 3h12a1 1 0 0 1 1 1v16a1 1 0 0 1-1 1H6a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1Zm3 6h6m-6 5h6",
  folder: "M3 8V5h8l3 3h7v12H3V8Zm0 0h11",
  external: "M13 4h7v7m0-7-9 9 M10 5H5v14h14v-5",
  download: "M12 4v10m-4-4 4 4 4-4M5 16v4h14v-4",
  check: "m5 12 4 4L19 6",
  filters:
    "M3 7h7m4 0h7M3 17h11m4 0h3 M14 7a2 2 0 1 1-4 0 2 2 0 1 1 4 0Z M18 17a2 2 0 1 1-4 0 2 2 0 1 1 4 0Z",
  clearFilters: "M3 4h18l-7 7v1M10 11 3 4m7 7v8l4-2m2-3 5 5m0-5-5 5",
  warning: "m12 3 10 17H2zm0 6v5m0 3h.01",
  send: "M12 20V4m-6 6 6-6 6 6",
  terminal: "M4 5h16v14H4z m3 4 3 3-3 3m5 0h4",
  system: "M3 4h18v12H3z M8 20h8 M12 16v4",
} as const;

export function Icon({
  name,
  size = 16,
}: {
  readonly name: keyof typeof paths;
  readonly size?: number;
}) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth={name === "more" ? 4 : 1.65}
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d={paths[name]} />
    </svg>
  );
}
