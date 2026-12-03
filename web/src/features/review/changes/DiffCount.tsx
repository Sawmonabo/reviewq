import type { PatchFile } from "../../../api/generated/changes";

export function DiffCount({ file }: { readonly file: PatchFile }) {
  const { additions, deletions } = file;
  if (additions == null || deletions == null) return null;
  return (
    <small className="diff-count" aria-label={`${additions} additions, ${deletions} deletions`}>
      <span className="plus">+{additions}</span> <span className="minus">−{deletions}</span>
    </small>
  );
}
