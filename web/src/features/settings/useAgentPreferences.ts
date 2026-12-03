import { useState } from "react";
import {
  readFollowupPreference,
  readRecoveryPreference,
  saveFollowupPreference,
  saveRecoveryPreference,
} from "../../api/settings";
import type { FollowupPreferences } from "../../api/generated/followups";
import type { RecoveryPreferences } from "../../api/generated/sessions";
import { useResource } from "../../hooks/useResource";

type AutomationDraft = {
  readonly recovery?: boolean;
  readonly automatic?: boolean;
  readonly autoReviewConcurrency?: number;
};

export function useAgentPreferences() {
  const recovery = useResource("recovery-preference", readRecoveryPreference, [
    { kind: "settings" },
  ]);
  const followups = useResource("followup-preference", readFollowupPreference, [
    { kind: "followup" },
  ]);
  const [savedRecovery, setSavedRecovery] = useState<RecoveryPreferences>();
  const [savedFollowups, setSavedFollowups] = useState<FollowupPreferences>();
  const [draft, setDraft] = useState<AutomationDraft>({});
  const resume = latest(recovery.data, savedRecovery);
  // The service keeps one choice for every agent that can recover a lost session.
  const resumes = resume ? Object.values(resume.autoResume)[0] : undefined;
  const followup = latest(followups.data, savedFollowups);
  const recoveryChanged = draft.recovery !== undefined && draft.recovery !== resumes;
  const followupChanged =
    (draft.automatic !== undefined && draft.automatic !== followup?.automatic) ||
    (draft.autoReviewConcurrency !== undefined &&
      draft.autoReviewConcurrency !== followup?.autoReviewConcurrency);

  async function save() {
    try {
      const chosen = draft.recovery;
      if (resume && chosen !== undefined && recoveryChanged) {
        const { data } = await saveRecoveryPreference({
          expectedRevision: resume.revision,
          autoResume: Object.fromEntries(
            Object.keys(resume.autoResume).map((agent) => [agent, chosen]),
          ),
        });
        setSavedRecovery(data);
        setDraft((current) => {
          const remaining = { ...current };
          delete remaining.recovery;
          return remaining;
        });
      }
      if (followup && followupChanged) {
        const { data } = await saveFollowupPreference({
          expectedRevision: followup.revision,
          submissionId: crypto.randomUUID(),
          ...(draft.automatic !== undefined ? { automatic: draft.automatic } : {}),
          ...(draft.autoReviewConcurrency !== undefined
            ? { autoReviewConcurrency: draft.autoReviewConcurrency }
            : {}),
        });
        setSavedFollowups(data);
      }
      setDraft({});
    } finally {
      recovery.retry();
      followups.retry();
    }
  }

  return {
    recovery,
    followups,
    automatic: draft.automatic ?? followup?.automatic,
    autoReviewConcurrency: draft.autoReviewConcurrency ?? followup?.autoReviewConcurrency,
    resume: draft.recovery ?? resumes,
    dirty: recoveryChanged || followupChanged,
    update: (change: AutomationDraft) => setDraft((current) => ({ ...current, ...change })),
    save,
  };
}

function latest<T extends { readonly revision: string }>(
  snapshot: T | undefined,
  saved: T | undefined,
) {
  return saved && (!snapshot || BigInt(saved.revision) > BigInt(snapshot.revision))
    ? saved
    : snapshot;
}
