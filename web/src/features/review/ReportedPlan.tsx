import { readPlan } from "../../api/review";
import { MarkdownContent } from "../../components/markdown/MarkdownContent";
import { Notice } from "../../components/Notice";
import { useResource } from "../../hooks/useResource";
import "./reported-plan.css";

type Props = {
  readonly runId: string;
  readonly sessionKey: string;
};

export function ReportedPlan({ runId, sessionKey }: Props) {
  const plan = useResource(
    `plan:${runId}:${sessionKey}`,
    (signal) => readPlan(runId, sessionKey, signal),
    [{ kind: "history", id: sessionKey }],
  );
  const part = plan.data?.plan?.part;
  const text = typeof part?.text === "string" ? part.text : undefined;
  const tasks = plan.data?.tasks;
  const prose = tasks?.length ? plan.data?.explanation : text;
  if (!plan.error && !prose && !tasks?.length) return null;
  return (
    <div className="stack">
      {prose || tasks?.length ? <h3>Agent plan</h3> : null}
      {plan.error && <Notice retry={plan.retry}>{plan.error}</Notice>}
      {prose && <MarkdownContent source={prose} />}
      {tasks?.length ? (
        <ol className="reported-plan" role="list">
          {tasks.map((task, index) => (
            <li
              key={task.id}
              data-plan-status={task.status}
              aria-current={task.status === "in_progress" ? "step" : undefined}
            >
              {task.status === "completed" ? (
                <span className="reported-plan-step" role="img" aria-label="Completed">
                  ✓
                </span>
              ) : (
                <span className="reported-plan-step" aria-hidden="true">
                  {index + 1}
                </span>
              )}
              <span>{task.title}</span>
              {task.status === "in_progress" && <small>Current</small>}
            </li>
          ))}
        </ol>
      ) : null}
    </div>
  );
}
