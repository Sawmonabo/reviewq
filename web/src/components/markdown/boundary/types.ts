// Types for boundary detection only.

export interface BlockContext {
  readonly inFencedCode: boolean;
  readonly fenceChar?: string | undefined;
  readonly fenceLength?: number | undefined;
  readonly listDepth: number;
  readonly blockquoteDepth: number;
  readonly inContainer: boolean;
  readonly containerMarkerLength?: number | undefined;
  readonly containerName?: string | undefined;
  readonly containerDepth: number;
  readonly inList: boolean;
  readonly listOrdered?: boolean | undefined;
  readonly listIndent?: number | undefined;
  readonly listMayEnd?: boolean | undefined;
  readonly inFootnote?: boolean | undefined;
  readonly footnoteIdentifier?: string | undefined;
}

export interface ContainerConfig {
  marker?: string;
  minMarkerLength?: number;
  allowedNames?: string[];
}

export interface ContainerMatch {
  name: string;
  markerLength: number;
  isEnd: boolean;
}
