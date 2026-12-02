/** What the lines read so far leave open: a fenced code block, a list or a footnote. */
export interface BlockContext {
  readonly inFencedCode: boolean;
  readonly fenceChar?: string | undefined;
  readonly fenceLength?: number | undefined;
  readonly inList: boolean;
  readonly listOrdered?: boolean | undefined;
  readonly listIndent?: number | undefined;
  readonly listMayEnd?: boolean | undefined;
  readonly inFootnote?: boolean | undefined;
}
