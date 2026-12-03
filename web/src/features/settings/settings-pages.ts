import type { Providers } from "../../api/providers";

/** The settings pages in order; a description that names a provider is filled from the lists. */
export const pages = [
  {
    id: "connections",
    title: "Connections",
    icon: "plug",
    group: "Workspace",
    description: "Manage the accounts ReviewQ uses for merge requests, tickets and discussions.",
  },
  {
    id: "scope",
    title: "Review scope",
    icon: "board",
    group: null,
    description: ({ gitHosting }: Providers) =>
      `Choose which tickets enter the queue and whose ${gitHosting.name} activity counts as your team’s.`,
  },
  {
    id: "repositories",
    title: "Repositories",
    icon: "folder",
    group: null,
    description: ({ gitHosting, issueTracker }: Providers) =>
      `Choose a checkout, review skills and ${issueTracker.shortName} boards for each ${gitHosting.name} project.`,
  },
  {
    id: "agents",
    title: "Agents",
    icon: "automation",
    group: "Review workflow",
    description: "Control how registered reviews resume and how follow-ups start.",
  },
  {
    id: "appearance",
    title: "Appearance",
    icon: "palette",
    group: "App",
    description: "Choose how your review queue and reports look in this browser.",
  },
  {
    id: "system",
    title: "System",
    icon: "system",
    group: null,
    description: "See what is running, install ReviewQ as an app, quit or uninstall.",
  },
] as const;

export type Page = (typeof pages)[number]["id"];
