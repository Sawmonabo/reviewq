import type { PatchFile } from "../../../api/generated/changes";

/** What happened to a changed file. `navigation.css` colours the picker's kind by these values. */
type FileKindLabel = "Deleted" | "Added" | "Renamed" | "Modified";

export function fileKind(file: PatchFile): FileKindLabel {
  return file.deleted ? "Deleted" : file.created ? "Added" : file.renamed ? "Renamed" : "Modified";
}
