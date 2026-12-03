import { useState } from "react";
import type { ReactNode } from "react";
import type { KeyboardEvent } from "react";
import { readOverview } from "../../api/review";
import type { RunStartRequest } from "../../api/generated/launch";
import type { ReviewOverview } from "../../api/generated/queue";
import type { HostProviderDto } from "../../api/generated/sessions";
import { runCatalog } from "../../api/launch";
import { agentKey, preselectedAgent, providers } from "../../api/providers";
import { readQueue } from "../../api/workspace";
import { Modal } from "../../components/Modal";
import { Loading } from "../../components/Loading";
import { Notice } from "../../components/Notice";
import { useResource } from "../../hooks/useResource";
import { submits } from "../../lib/submit-key";
import type { Edit } from "./launch-actions";
import { LaunchInstructions } from "./LaunchInstructions";
import { LaunchPreview } from "./LaunchPreview";
import { LaunchReceiptCard } from "./LaunchReceiptCard";
import { LaunchReceipts } from "./LaunchReceipts";
import { targetLabel } from "./launch-row-state";
import { LaunchRows } from "./LaunchRows";
import { LaunchTargetPicker } from "./LaunchTargetPicker";
import { defaultLaunchSkill, launchSkills } from "./launch-skills";
import type { LaunchMode, LaunchTarget } from "./launch-target";
import { RegistrationGuide } from "./RegistrationGuide";
import { StartedLaunches } from "./StartedLaunches";
import { useLaunchForm } from "./useLaunchForm";
import { useLaunchSubmit } from "./useLaunchSubmit";
import "./launch.css";

type Props = {
  readonly mode: LaunchMode;
  readonly targets: readonly LaunchTarget[];
  readonly openOverview: ReviewOverview | null | undefined;
  readonly settingsRevision: number;
  readonly onSettings: () => void;
  readonly onClose: () => void;
  readonly headerActions?: ReactNode;
  readonly onOpen: (review: string, run: string) => void;
  /** A refused start whose options the form opens with. */
  readonly draft?: RunStartRequest | undefined;
  /** Opens the form for a refused start's MR alone, filled in with its options. */
  readonly onEdit?: Edit;
};

export default function BulkLaunch(props: Props) {
  if (props.mode === "receipts")
    return (
      <LaunchReceipts
        onOpen={props.onOpen}
        onEdit={props.onEdit ?? (() => {})}
        onClose={props.onClose}
      />
    );
  const scope = JSON.stringify([
    props.mode,
    props.targets.map((target) => target.reviewId),
    props.draft?.submissionId,
  ]);
  return <LaunchEditor key={scope} {...props} />;
}

function LaunchEditor({
  mode,
  targets: initialTargets,
  openOverview,
  settingsRevision,
  onSettings,
  onClose,
  headerActions,
  onOpen,
  draft,
  onEdit,
}: Props) {
  const lists = providers();
  const [targets, setTargets] = useState(initialTargets);
  // A refused start's agent is kept only while the lists still name it.
  const [provider, setProvider] = useState<HostProviderDto>(() =>
    mode === "register"
      ? agentKey(preselectedAgent(lists, "register"))
      : draft && lists.agentFor(draft.provider)
        ? draft.provider
        : agentKey(preselectedAgent(lists, "launch")),
  );
  const agent = lists.agentFor(provider);
  const form = useLaunchForm(draft);
  const { skill, setSkill, preferredInvocation, editedArgs, prompt, context } = form;
  const { model, setModel, effort, setEffort } = form;
  const [search, setSearch] = useState("");
  const [url, setUrl] = useState("");
  const [advanced, setAdvanced] = useState(false);
  const [agentSessionId, setAgentSessionId] = useState("");
  const submit = useLaunchSubmit({ mode, targets, settingsRevision, onOpen });
  const { step, attempts, preview, currentPreview, busy, notice, earlier, blocked } = submit;
  const choosing = step.kind === "choosing";
  const register = mode === "register";
  const pickMode = choosing || register;
  const pick = useResource(
    `launch-picker:${settingsRevision}:${search}`,
    (signal) =>
      readQueue(
        { state: "all_open", ownership: "all", sprint: "any", q: search, limit: 30 },
        signal,
      ),
    [{ kind: "queue" }, { kind: "settings" }],
  );
  const choices = (pick.data?.items ?? []).flatMap((item) =>
    item.kind === "mr" && item.mrState === "open" ? [item] : [],
  );
  const active = targets[0] ?? (pickMode && !search ? choices[0] : undefined);
  const args =
    editedArgs ??
    (targets.length > 1
      ? "{ticket}"
      : (active?.tickets.map((ticket) => ticket.key).join(" ") ?? ""));
  const ticket = active?.tickets[0]?.key;
  const uniqueTicket =
    register &&
    ticket &&
    !search &&
    pick.data?.nextCursor === null &&
    pick.data.sync.mode === "connected" &&
    !pick.data.sync.stale &&
    !pick.data.sync.error &&
    choices.filter((choice) => choice.tickets.some(({ key }) => key === ticket)).length === 1 &&
    choices.some((choice) => choice.reviewId === active?.reviewId)
      ? ticket
      : undefined;
  const knownUrl =
    targets[0]?.webUrl ??
    (openOverview && openOverview.review.reviewId === active?.reviewId
      ? openOverview.webUrl
      : undefined);
  const missingUrlId = register && !uniqueTicket && !knownUrl ? active?.reviewId : undefined;
  const registrationUrl = useResource(`registration-url:${missingUrlId ?? ""}`, async (signal) => {
    if (!missingUrlId) return { data: undefined, cursor: "" };
    const { data, cursor } = await readOverview(missingUrlId, signal);
    return { data: data.webUrl, cursor };
  });
  const catalogs = useResource(
    `catalog:${settingsRevision}:${provider}:${JSON.stringify(targets.map((target) => target.reviewId))}:${pickMode}`,
    async (signal) => {
      if (!targets.length || pickMode) return { data: [], cursor: "" };
      const results = await Promise.all(
        targets.map((target) => runCatalog({ reviewId: target.reviewId, provider }, signal)),
      );
      return { data: results.map((result) => result.data), cursor: results[0]?.cursor ?? "" };
    },
    [{ kind: "settings" }],
  );
  const skills = launchSkills(catalogs.data ?? []);
  const defaultSkill = defaultLaunchSkill(skills, catalogs.data ?? []);
  const invocation = preferredInvocation ?? (defaultSkill ? "skill" : "custom");
  const selectedSkill =
    skill === undefined ? defaultSkill : skills.find((choice) => choice.id === skill);
  const models = (catalogs.data?.[0]?.models ?? []).filter((candidate) =>
    catalogs.data?.every((entry) => entry.models.some((item) => item.id === candidate.id)),
  );
  const modelDef = models.find((item) => item.id === model);
  const efforts = (modelDef?.efforts ?? []).filter((value) =>
    catalogs.data?.every((catalog) =>
      catalog.models.find((entry) => entry.id === model)?.efforts.includes(value),
    ),
  );
  const options = {
    provider,
    catalogs: catalogs.data,
    invocation,
    selectedSkill,
    prompt,
    context,
    args,
    model,
    effort,
  };

  function submitFromField(event: KeyboardEvent<HTMLInputElement | HTMLTextAreaElement>) {
    if (event.defaultPrevented || !submits(event.nativeEvent)) return;
    event.preventDefault();
    if (currentPreview) void submit.start(args);
    else void submit.prepare(options);
  }

  /** The chosen skill, model and effort and the preview go, as when the MR or agent changes. */
  function resetOptions() {
    setSkill(undefined);
    setModel("");
    setEffort("");
    submit.clearPreview();
  }

  function selectTarget(target: LaunchTarget) {
    setTargets([target]);
    if (target.reviewId !== active?.reviewId) setAgentSessionId("");
    resetOptions();
  }

  /** Edit from a refused row: back to the form for that MR, filled in with the start's options. */
  const edit: Edit = (request) => {
    const target = targets.find((value) => value.reviewId === request.reviewId);
    if (target && onEdit) return onEdit(request, target);
    if (target) setTargets([target]);
    setProvider(request.provider);
    form.fill(request);
    submit.setStep({ kind: "editing" });
    submit.clearPreview();
  };

  function registerSelected() {
    void submit.registerSelected(advanced, active, agentSessionId, provider);
  }

  return (
    <Modal
      className="work-pane launch-pane"
      nonmodal
      title={
        register
          ? "Register review work"
          : choosing
            ? "New review run"
            : targets.length > 1
              ? `Launch ${targets.length} reviews`
              : "Launch MR session"
      }
      onClose={onClose}
      headerActions={headerActions}
      busy={busy}
      footer={
        !choosing && (
          <>
            <button type="button" disabled={busy} onClick={onClose}>
              {attempts.length ? "Done" : "Back"}
            </button>
            {register
              ? advanced &&
                agentSessionId.trim() && (
                  <button
                    type="button"
                    className="primary"
                    disabled={busy || !active || !agentSessionId.trim() || !advanced}
                    onClick={registerSelected}
                  >
                    {busy ? "Registering…" : "Register session"}
                  </button>
                )
              : !attempts.length &&
                (currentPreview ? (
                  <button
                    type="button"
                    className="primary"
                    disabled={busy || blocked}
                    onClick={() => void submit.start(args)}
                  >
                    {earlier.length > 0
                      ? "Retry the prepared submission"
                      : `Start ${targets.length === 1 ? "review" : `${targets.length} reviews`}`}
                  </button>
                ) : (
                  <button
                    type="button"
                    className="primary"
                    disabled={
                      busy ||
                      blocked ||
                      !active ||
                      !catalogs.data?.length ||
                      (invocation === "skill" ? !selectedSkill : !prompt.trim())
                    }
                    onClick={() => void submit.prepare(options)}
                  >
                    Preview {targets.length === 1 ? "review" : "reviews"}
                  </button>
                ))}
          </>
        )
      }
    >
      <div className="launch-body stack">
        <div className="launch-heading">
          <h3>
            {register
              ? "Connect your review session."
              : choosing
                ? "Choose a merge request"
                : targets.length > 1
                  ? "Review selected MRs"
                  : "Use your existing workflow."}
          </h3>
          <p className="meta">
            {register
              ? "Run the command in the conversation working on this MR."
              : choosing
                ? "Then choose your agent, skill and review context."
                : targets.map(targetLabel).join(" · ")}
          </p>
        </div>
        {notice && <Notice>{notice}</Notice>}
        {/* Once started, the launches come first and the previews follow, closed. */}
        {attempts.length > 0 && (
          <StartedLaunches
            attempts={attempts}
            targets={targets}
            onOpen={onOpen}
            onRetry={(item) => submit.retry(item, true)}
            onEdit={edit}
            onGone={submit.gone}
          />
        )}
        {!register && submit.earlierRows.length > 0 && (
          <LaunchRows>
            {submit.earlierRows.map((item) => (
              <LaunchReceiptCard
                key={item.submissionId}
                item={item}
                onOpen={onOpen}
                onNoReceipt={() => submit.heardNoReceipt(item.submissionId)}
                onReceipt={(receipt) => submit.heardReceipt(item, receipt)}
                onGone={() => submit.dropEarlier(item.submissionId)}
                onRetry={(value) => submit.retry(value, false)}
                onEdit={edit}
              />
            ))}
          </LaunchRows>
        )}
        {pickMode && (
          <LaunchTargetPicker
            choices={choices}
            active={active}
            search={search}
            pending={pick.pending}
            error={pick.error}
            retry={pick.retry}
            disabled={busy}
            url={url}
            onSearch={(value) => {
              setSearch(value);
              if (value) {
                setTargets([]);
                setAgentSessionId("");
              }
              submit.clearPreview();
            }}
            onSelect={selectTarget}
            {...(choosing
              ? {
                  onPrepare: () => {
                    if (!active) return;
                    setTargets([active]);
                    submit.setStep({ kind: "editing" });
                  },
                }
              : {})}
            onUrl={setUrl}
            onTrack={() =>
              void submit.track(url, pick.data?.settingsRevision, (target) => {
                selectTarget(target);
                setUrl("");
                pick.retry();
              })
            }
          />
        )}
        {!choosing && (register || active) && (
          <label className="field">
            Agent provider
            <select
              value={provider}
              disabled={busy || attempts.length > 0}
              onChange={(event) => {
                const chosen = lists.agentFor(event.currentTarget.value);
                if (chosen) setProvider(agentKey(chosen));
                setAgentSessionId("");
                resetOptions();
              }}
            >
              {lists.agents.map((option) => (
                <option key={option.id} value={option.id}>
                  {option.name}
                </option>
              ))}
            </select>
          </label>
        )}
        {registrationUrl.error && (
          <Notice retry={registrationUrl.retry}>{registrationUrl.error}</Notice>
        )}
        {register && agent && (
          <RegistrationGuide
            key={JSON.stringify([provider, active?.reviewId])}
            agent={agent}
            target={uniqueTicket ?? knownUrl ?? registrationUrl.data}
            selected={Boolean(active)}
            advanced={advanced}
            agentSessionId={agentSessionId}
            onAdvanced={setAdvanced}
            onAgentSessionId={(value) => {
              if (!targets.length && active) setTargets([active]);
              setAgentSessionId(value);
            }}
            onRegister={registerSelected}
            disabled={busy}
          />
        )}
        {!pickMode && targets.length > 0 && !attempts.length && (
          <div className="launch-target stack">
            {targets.map((target) => (
              <div key={target.reviewId}>
                <span className="ticket-key">{target.tickets[0]?.key}</span>
                <strong>{target.tickets[0]?.title ?? target.title}</strong>
                <small>
                  {catalogs.data?.find((catalog) => catalog.reviewId === target.reviewId)
                    ?.checkout ?? target.projectPath}{" "}
                  · <code>{target.sourceSha}</code>
                </small>
              </div>
            ))}
            {mode === "pick" && (
              <div className="actions">
                <button
                  type="button"
                  className="quiet-button"
                  disabled={busy}
                  onClick={() => {
                    submit.setStep({ kind: "choosing" });
                    submit.clearPreview();
                  }}
                >
                  Choose another MR
                </button>
              </div>
            )}
          </div>
        )}
        {!pickMode && active && !attempts.length && (
          <>
            {catalogs.pending && (
              <Loading label="Reading the configured checkout and provider catalog…" />
            )}
            {catalogs.error && (
              <Notice retry={catalogs.retry}>
                {catalogs.error}{" "}
                <button type="button" onClick={onSettings}>
                  Repositories & agents
                </button>
              </Notice>
            )}
            {Boolean(catalogs.data?.length) && (
              <LaunchInstructions
                busy={busy}
                form={form}
                targets={targets}
                skills={skills}
                selectedSkill={selectedSkill}
                invocation={invocation}
                args={args}
                models={models}
                efforts={efforts}
                onChange={submit.clearPreview}
                onSubmitKey={submitFromField}
              />
            )}
          </>
        )}
        {preview && !currentPreview && (
          <Notice>Settings changed. Prepare a new preview before starting.</Notice>
        )}
        {currentPreview?.map((item) => (
          <LaunchPreview
            key={item.reviewId}
            item={item}
            title={targets.find((target) => target.reviewId === item.reviewId)?.title}
            open={!attempts.length}
          />
        ))}
      </div>
    </Modal>
  );
}
