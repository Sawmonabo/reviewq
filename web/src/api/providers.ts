import { readable } from "../lib/presentation";
import type {
  AgentProviderInfo,
  GitHostingProviderInfo,
  IssueTrackerProviderInfo,
  Preselect,
  ProviderLists,
} from "./generated/providers";
import type { HostProviderDto } from "./generated/sessions";
import type { Provider } from "./generated/settings";

/** What every screen draws provider text from: the lists the page was served with. */
export type Providers = {
  /** In list order: the launch form's option order. */
  readonly agents: readonly AgentProviderInfo[];
  readonly gitHosting: GitHostingProviderInfo;
  readonly issueTracker: IssueTrackerProviderInfo;
  readonly agentFor: (id: string) => AgentProviderInfo | undefined;
  /** The `name` of a provider of any kind. */
  readonly nameOf: (id: string) => string | undefined;
};

const MISSING_LISTS = "This page was served without ReviewQ's provider lists.";

let kept: Providers | undefined;

/** The name of the agent that leads a review; an agent this build does not list reads as its ID. */
export function providerLabel(id: string): string {
  return providers().agentFor(id)?.name ?? readable(id);
}

/** An agent's short name; an agent this build does not list reads as its ID. */
export function agentShortLabel(id: string): string {
  return providers().agentFor(id)?.shortName ?? readable(id);
}

/**
 * The lists in this page, read from the document on the first call and kept. Throws when the
 * page was served without them, which only the development server without a backend and a
 * broken build do; the nearest panel boundary then shows its notice.
 */
export function providers(): Providers {
  kept ??= read();
  return kept;
}

/** The agents in the order a sentence that names every agent takes them. */
export function sentenceAgents(lists: Providers): readonly AgentProviderInfo[] {
  return [...lists.agents].sort((left, right) => left.sentenceOrder - right.sentenceOrder);
}

/** `text` of each agent in the agents' sentence order, joined with " and ". */
export function agentSentence(
  lists: Providers,
  text: (agent: AgentProviderInfo) => string,
): string {
  return sentenceAgents(lists).map(text).join(" and ");
}

/** The agent a new form selects: the one that names `mode`, else the first listed. */
export function preselectedAgent(lists: Providers, mode: Preselect): AgentProviderInfo {
  const first = lists.agents[0];
  if (!first) throw new Error(MISSING_LISTS);
  return lists.agents.find((agent) => agent.preselectedFor.includes(mode)) ?? first;
}

/**
 * A listed agent's ID as today's launch, session and settings requests type it: their closed list
 * holds exactly the agents the service lists.
 */
export function agentKey(agent: AgentProviderInfo): HostProviderDto {
  return agent.id as HostProviderDto;
}

/**
 * A listed Git hosting service's or issue tracker's ID as today's settings requests type it: their
 * closed list holds exactly the connections the service lists.
 */
export function connectionKey(info: GitHostingProviderInfo | IssueTrackerProviderInfo): Provider {
  return info.id as Provider;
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
