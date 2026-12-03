import type { ReviewOverview } from "../../../api/generated/queue";
import type { RunDetail } from "../../../api/generated/sessions";
import { providerLabel } from "../../../api/providers";
import { FilterSelect } from "../../../components/FilterSelect";
import { formatActivityTime } from "../../../lib/presentation";

/** The run select inside the drawer's tab bar, shown when there is another run to choose. */
export function RunPicker({
  runs,
  run,
  selected,
  trailLength,
  onChange,
}: {
  readonly runs: ReviewOverview["runs"] | null | undefined;
  readonly run: RunDetail | undefined;
  readonly selected: boolean;
  readonly trailLength: number;
  readonly onChange: (runId: string) => void;
}) {
  if (!(
    (runs?.items.length ?? 0) > 1 ||
    (!selected && Boolean(runs?.items.length)) ||
    trailLength > 0 ||
    Boolean(runs?.nextCursor)
  ))
    return null;
  return (
    <FilterSelect
      label="Runs"
      value={run?.runId ?? ""}
      options={[
        ...(!run ? [{ value: "", label: "Choose run", disabled: true }] : []),
        ...(run && !runs?.items.some((item) => item.runId === run.runId)
          ? [{ value: run.runId, label: "Selected run" }]
          : []),
        ...(runs?.items ?? []).map((item) => ({
          value: item.runId,
          label: [
            providerLabel(item.provider),
            item.startedAt ? formatActivityTime(item.startedAt) : item.runId,
          ]
            .filter(Boolean)
            .join(" · "),
        })),
      ]}
      onChange={onChange}
    />
  );
}
