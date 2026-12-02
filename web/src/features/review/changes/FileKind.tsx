import type { PatchFile } from "../../../api/generated";
import { fileKind } from "./file-kind";

export function FileKind({ file }: { readonly file: PatchFile }) {
  return fileKind(file);
}
