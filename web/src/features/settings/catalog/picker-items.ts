import type { CatalogItem } from "../../../api/generated/settings";
import type { Providers } from "../../../api/providers";
import { readable } from "../../../lib/presentation";

// `known` is false for a reviewer the provider has not described, drawn as "source #ID".
export type PickerChoice = {
  readonly id: string;
  readonly label: string;
  readonly detail?: string | undefined;
  readonly known: boolean;
};

/** Each picker's words, naming the Git hosting service and the issue tracker from the lists. */
export const pickerText = ({ gitHosting, issueTracker }: Providers) =>
  ({
    projects: {
      title: "Add repository",
      search: `Search ${gitHosting.name} repositories`,
      placeholder: "Name, path, project URL or ID",
      singular: "repository",
      plural: "repositories",
      source: `${gitHosting.name} project`,
      tracked: "Tracked repositories",
      limit: 256,
    },
    boards: {
      title: `Add ${issueTracker.shortName} board`,
      search: `Search ${issueTracker.shortName} boards`,
      placeholder: "Board name, project key or board ID",
      singular: "board",
      plural: "boards",
      source: `${issueTracker.shortName} board`,
      tracked: "Tracked boards",
      limit: 128,
    },
    reviewers: {
      title: "Add team reviewers",
      search: `Search ${gitHosting.name} users`,
      placeholder: "Name, @username, user ID or public email",
      singular: "reviewer",
      plural: "reviewers",
      source: `${gitHosting.name} user`,
      tracked: "Team reviewers",
      limit: 256,
    },
  }) as const;

export type PickerKind = keyof ReturnType<typeof pickerText>;

export function catalogChoice(kind: PickerKind, item: CatalogItem): PickerChoice | undefined {
  switch (kind) {
    case "projects": {
      if (!item.path) return;
      const label = item.label === item.path ? repositoryName(item.path) : item.label;
      return { id: item.id, label, detail: item.path, known: true };
    }
    case "boards":
      return {
        id: item.id,
        label: item.label,
        detail: [item.path && `Project ${item.path}`, item.boardType && readable(item.boardType)]
          .filter(Boolean)
          .join(" · "),
        known: true,
      };
    case "reviewers":
      if (!item.reviewer) return;
      return item.label === item.reviewer.username
        ? {
            id: item.id,
            label: `@${item.label}`,
            detail: item.reviewer.publicEmail ?? undefined,
            known: true,
          }
        : { id: item.id, label: item.label, detail: reviewerDetail(item), known: true };
  }
}

// The last part of a repository's path.
export function repositoryName(path: string) {
  return path.split("/").at(-1) ?? path;
}

// Whether a typed search is long enough to send; a catalog also accepts a single digit.
export function canSearch(text: string, oneDigit = false) {
  const term = text.trim();
  return Array.from(term).length >= 2 || (oneDigit && /^[0-9]$/u.test(term));
}

function reviewerDetail(item: CatalogItem) {
  return [item.reviewer && `@${item.reviewer.username}`, item.reviewer?.publicEmail]
    .filter(Boolean)
    .join(" · ");
}
