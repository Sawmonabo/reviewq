const READER_INPUTS = ["wheel", "touchstart", "pointerdown", "keydown"] as const;

/** Calls `cancel` on the reader's own scrolling, pointer or key input; returns the remover. */
export function onReaderInput(host: HTMLElement, cancel: () => void) {
  for (const input of READER_INPUTS) host.addEventListener(input, cancel, { passive: true });
  return () => {
    for (const input of READER_INPUTS) host.removeEventListener(input, cancel);
  };
}
