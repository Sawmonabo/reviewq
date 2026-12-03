import { useReducer, useState } from "react";
import type { Descriptor, ReportSummary, SourceRange } from "../../../api/generated/reports";
import type { RunDetail } from "../../../api/generated/sessions";
import { reportContext, saveDisposition } from "../../../api/reports";
import { Pagination } from "../../../components/Pagination";
import { Empty } from "../../../components/Empty";
import { Loading } from "../../../components/Loading";
import { Notice } from "../../../components/Notice";
import { useCursorTrail } from "../../../hooks/useCursorTrail";
import { useResource } from "../../../hooks/useResource";
import { dispositionDraftKey } from "../../../lib/draft-keys";
import type { DraftStore } from "../../../lib/drafts";
import { describeError, readable } from "../../../lib/presentation";
import { useBusyAction } from "../useBusyAction";
import { useDraft } from "../useDraft";

type Collection = "findings" | "changes" | "sections";
type Finding = Extract<Descriptor, { kind: "finding" }>;
type Saved = Extract<Descriptor, { kind: "disposition" }>;
type DispositionDraft = {
  readonly blocking: string;
  readonly publication: "" | "authorized" | "published" | "withheld";
  readonly reason: string;
};
/** A finding card's disposition editor, and the revision its next save is checked against. */
type DispositionEdit = {
  readonly mode: "viewing" | "editing";
  /** A save failed, so the card waits for the reader to take the refreshed revision. */
  readonly stale: boolean;
  readonly editedAt: string | undefined;
};
type DispositionMove =
  | { readonly kind: "startEdit"; readonly version: string | undefined }
  | { readonly kind: "cancelEdit" }
  | { readonly kind: "markStale" }
  | { readonly kind: "saved" }
  | { readonly kind: "refreshRevision"; readonly version: string | undefined };

const EMPTY_DRAFT: DispositionDraft = { blocking: "", publication: "", reason: "" };
const VIEWING: DispositionEdit = { mode: "viewing", stale: false, editedAt: undefined };

export function ReportDetails({
  run,
  report,
  collection,
  current,
  drafts,
  reviewTitle,
  onSource,
}: {
  readonly run: RunDetail;
  readonly report: ReportSummary;
  readonly collection: Collection;
  readonly current: boolean;
  readonly drafts: DraftStore;
  readonly reviewTitle: string;
  readonly onSource: (source: SourceRange) => void;
}) {
  const { trail, cursor, set } = useCursorTrail();
  const [edits, setEdits] = useState<Readonly<Record<string, { value: Saved; version: string }>>>(
    {},
  );
  const context = useResource(
    `report-details:${run.runId}:${report.receiptId}:${collection}:${cursor ?? ""}`,
    (signal) => reportContext(run.runId, report.receiptId, collection, cursor, signal),
    [{ kind: "report", id: run.runId }],
  );
  const currentVersion = context.data?.userDispositionVersion;

  return (
    <div className="stack">
      {context.pending && <Loading label={`Reading report ${collection}…`} />}
      {context.error && <Notice retry={context.retry}>{context.error}</Notice>}
      {!context.data?.items.length && !context.pending && !context.error && (
        <Empty title={`No recorded ${collection}`} />
      )}
      {context.data?.items.map((item) => {
        if (item.kind === "change")
          return (
            <article key={item.findingId} className="surface-card stack">
              <div className="spread">
                <strong>{item.findingId}</strong>
                <span className="badge">{readable(item.conclusion)}</span>
              </div>
              <p>{item.reason}</p>
              {item.checkedSha && (
                <p className="meta">
                  Checked at <code>{item.checkedSha}</code>
                </p>
              )}
              {item.discussionIds.length > 0 && (
                <p className="meta">{item.discussionIds.length} linked discussions</p>
              )}
            </article>
          );
        if (item.kind === "section")
          return (
            <button
              className="report-version"
              key={item.source.offset}
              type="button"
              onClick={() => onSource(item.source)}
            >
              <strong>{item.title}</strong>
              <span className="meta">Open original source</span>
            </button>
          );
        if (item.kind !== "finding") return null;
        const edit = edits[item.findingId];
        const saved =
          edit && (currentVersion === undefined || BigInt(edit.version) >= BigInt(currentVersion))
            ? edit.value
            : item.disposition;
        return (
          <FindingCard
            key={item.findingId}
            item={item}
            report={report}
            run={run}
            saved={saved}
            drafts={drafts}
            version={
              edit && currentVersion !== undefined && BigInt(edit.version) > BigInt(currentVersion)
                ? edit.version
                : currentVersion
            }
            current={current}
            reviewTitle={reviewTitle}
            onSource={onSource}
            onSave={(value, version) => {
              setEdits((known) => ({ ...known, [item.findingId]: { value, version } }));
              context.retry();
            }}
            onRefresh={context.retry}
          />
        );
      })}
      <Pagination trail={trail} next={context.data?.nextCursor} onPage={set} />
    </div>
  );
}

function FindingCard({
  item,
  report,
  run,
  saved,
  drafts,
  version,
  current,
  reviewTitle,
  onSource,
  onSave,
  onRefresh,
}: {
  readonly item: Finding;
  readonly report: ReportSummary;
  readonly run: RunDetail;
  readonly saved: Finding["disposition"];
  readonly drafts: DraftStore;
  readonly version: string | undefined;
  readonly current: boolean;
  readonly reviewTitle: string;
  readonly onSource: (source: SourceRange) => void;
  readonly onSave: (value: Saved, version: string) => void;
  readonly onRefresh: () => void;
}) {
  const [{ mode, stale, editedAt }, move] = useReducer(dispositionEdit, VIEWING);
  const editing = mode === "editing";
  const { busy, notice, setNotice, run: runAction } = useBusyAction();
  const draftKey = dispositionDraftKey(run, report, item.findingId);
  const label = `Disposition · ${item.findingId} · ${reviewTitle}`;
  const draft = useDraft(drafts, draftKey);
  const edit = decode(draft);
  const blocking = saved?.blocking ?? item.blocking;

  function change(next: DispositionDraft) {
    setNotice(
      drafts.set(draftKey, label, JSON.stringify(next)) ? undefined : "Draft storage full.",
    );
  }

  async function commit() {
    if (
      !current ||
      !version ||
      busy ||
      stale ||
      !edit.reason.trim() ||
      (!edit.blocking && !edit.publication)
    )
      return;
    const frozen = drafts.freeze(draftKey);
    if (!frozen) return;
    const captured = decode(frozen.text);
    await runAction(
      () =>
        saveDisposition(run.runId, {
          receiptId: report.receiptId,
          findingId: item.findingId,
          expectedVersion: editedAt ?? version,
          submissionId: crypto.randomUUID(),
          disposition: {
            reason: captured.reason.trim(),
            blocking: captured.blocking ? captured.blocking === "blocking" : null,
            publication: captured.publication || null,
          },
        }),
      {
        onDone: (result) => {
          if (result.finding.kind === "disposition")
            onSave(result.finding, result.userDispositionVersion);
          drafts.finish(draftKey, true);
          move({ kind: "saved" });
          setNotice("Disposition saved.");
        },
        onFailed: (error) => {
          drafts.finish(draftKey, false);
          move({ kind: "markStale" });
          onRefresh();
          return describeError(error);
        },
      },
    );
  }

  return (
    <article className="surface-card finding-card stack" aria-label={item.title}>
      <div className="spread">
        <div className="actions">
          <span className="ticket-key">{item.findingId}</span>
          <span className="badge amber">{item.severity}</span>
          <span className={`badge ${blocking ? "rose" : ""}`}>
            {blocking ? "Blocking" : "Nonblocking"}
          </span>
          {saved?.publication && <span className="badge">{readable(saved.publication)}</span>}
        </div>
        {current && version && (
          <button
            type="button"
            onClick={() => move(editing ? { kind: "cancelEdit" } : { kind: "startEdit", version })}
          >
            Edit disposition
          </button>
        )}
      </div>
      <h3>{item.title}</h3>
      {item.details && (
        <dl className="finding-details">
          {item.details.locations.length > 0 && (
            <div>
              <dt>Location</dt>
              <dd>
                {item.details.locations.map((location, index) => (
                  <span key={index}>
                    {index > 0 && ", "}
                    <code>
                      {location.path}
                      {location.line ? `:${location.line}` : ""}
                    </code>
                  </span>
                ))}
              </dd>
            </div>
          )}
          <div>
            <dt>Why it matters</dt>
            <dd>{item.details.consequence}</dd>
          </div>
          <div>
            <dt>{item.details.evidence.kind === "gap" ? "Evidence gap" : "Evidence"}</dt>
            <dd>{item.details.evidence.text}</dd>
          </div>
        </dl>
      )}
      {saved?.reason && <p className="meta">Local disposition · {saved.reason}</p>}
      <button className="quiet-button" type="button" onClick={() => onSource(item.source)}>
        Open finding in original report
      </button>
      {notice && <Notice>{notice}</Notice>}
      {editing && current && (
        <form
          className="stack disposition-form"
          onSubmit={(event) => {
            event.preventDefault();
            void commit();
          }}
        >
          <div className="fields">
            <label className="field">
              Blocking
              <select
                value={edit.blocking}
                onChange={(event) => change({ ...edit, blocking: event.currentTarget.value })}
              >
                <option value="">Keep existing</option>
                <option value="blocking">Blocking</option>
                <option value="nonblocking">Nonblocking</option>
              </select>
            </label>
            <label className="field">
              Publication status
              <select
                value={edit.publication}
                onChange={(event) => {
                  const value = event.currentTarget.value;
                  change({
                    ...edit,
                    publication:
                      value === "authorized" || value === "published" || value === "withheld"
                        ? value
                        : "",
                  });
                }}
              >
                <option value="">Keep existing</option>
                <option value="withheld">Withheld</option>
                <option value="authorized">Authorized</option>
                <option value="published">Published</option>
              </select>
            </label>
          </div>
          <label className="field">
            Reason
            <textarea
              rows={2}
              required
              value={edit.reason}
              onChange={(event) => change({ ...edit, reason: event.currentTarget.value })}
            />
          </label>
          {stale && (
            <button type="button" onClick={() => move({ kind: "refreshRevision", version })}>
              Use refreshed disposition revision
            </button>
          )}
          <div className="actions">
            <button
              type="submit"
              className="primary"
              disabled={
                busy || stale || !edit.reason.trim() || (!edit.blocking && !edit.publication)
              }
            >
              Save disposition
            </button>
            <button type="button" disabled={busy} onClick={() => move({ kind: "cancelEdit" })}>
              Close editor
            </button>
          </div>
        </form>
      )}
    </article>
  );
}

/** The editor after `action`; each move is one of today's setter calls. */
function dispositionEdit(edit: DispositionEdit, action: DispositionMove): DispositionEdit {
  switch (action.kind) {
    case "startEdit":
      return { ...edit, mode: "editing", editedAt: action.version };
    case "cancelEdit":
    case "saved":
      return { ...edit, mode: "viewing" };
    case "markStale":
      return { ...edit, stale: true };
    case "refreshRevision":
      return { ...edit, stale: false, editedAt: action.version };
  }
}

/** The stored draft, or the empty draft when the stored text is not one. */
function decode(value: string): DispositionDraft {
  if (!value) return EMPTY_DRAFT;
  try {
    const candidate: unknown = JSON.parse(value);
    if (
      candidate &&
      typeof candidate === "object" &&
      "blocking" in candidate &&
      "publication" in candidate &&
      "reason" in candidate &&
      typeof candidate.blocking === "string" &&
      typeof candidate.reason === "string" &&
      (candidate.publication === "" ||
        candidate.publication === "authorized" ||
        candidate.publication === "published" ||
        candidate.publication === "withheld")
    )
      return {
        blocking: candidate.blocking,
        publication: candidate.publication,
        reason: candidate.reason,
      };
  } catch {
    return EMPTY_DRAFT;
  }
  return EMPTY_DRAFT;
}
