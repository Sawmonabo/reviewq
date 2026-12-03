import { readable } from "../lib/presentation";
import type {
  AgentProviderInfo,
  GitHostingProviderInfo,
  IssueTrackerProviderInfo,
  ProviderLists,
} from "./generated/providers";

/** What every screen draws provider text from: the lists the page was served with. */
type Providers = {
  /** In list order: the launch form's option order. */
  readonly agents: readonly AgentProviderInfo[];
  readonly gitHosting: GitHostingProviderInfo;
  readonly issueTracker: IssueTrackerProviderInfo;
  readonly agentFor: (id: string) => AgentProviderInfo | undefined;
  /** The `name` of a provider of any kind. */
  readonly nameOf: (id: string) => string | undefined;
};

const MISSING_LISTS = "This page was served without ReviewQ's provider lists.";

/**
 * The report column name of each Git hosting service, lowercased as the report reader compares
 * table headings: a thread status column, and the place a thread is resolved in.
 */
export const gitHostingColumns: readonly string[] = ["gitlab"];

let kept: Providers | undefined;

/** The name of the agent that leads a review; an agent this build does not list reads as its ID. */
export function providerLabel(id: string): string {
  return providers().agentFor(id)?.name ?? readable(id);
}

/**
 * The lists in this page, read from the document on the first call and kept. Throws when the
 * page was served without them, which only the development server without a backend and a
 * broken build do; the nearest panel boundary then shows its notice.
 */
function providers(): Providers {
  kept ??= read();
  return kept;
}

function read(): Providers {
  const lists = parsed(document.getElementById("provider-lists")?.textContent);
  const agents = lists?.agents ?? [];
  const gitHosting = lists?.gitHosting?.[0];
  const issueTracker = lists?.issueTrackers?.[0];
  if (!agents.length || !gitHosting || !issueTracker) throw new Error(MISSING_LISTS);
  const named = [...agents, gitHosting, issueTracker];
  return {
    agents,
    gitHosting,
    issueTracker,
    agentFor: (id) => agents.find((agent) => agent.id === id),
    nameOf: (id) => named.find((provider) => provider.id === id)?.name,
  };
}

function parsed(text: string | null | undefined): Partial<ProviderLists> | null | undefined {
  if (!text) return undefined;
  try {
    return JSON.parse(text) as Partial<ProviderLists> | null;
  } catch {
    return undefined;
  }
}
