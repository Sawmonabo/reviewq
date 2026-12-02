import type { RefObject } from "react";

type ConversationStatus = (typeof CONVERSATION_STATUSES)[number];

export type ConversationFilterValues = {
  readonly involving: boolean;
  readonly status: ConversationStatus;
};

/** The statuses a conversation filter can ask for, in the order the panel lists them. */
export const CONVERSATION_STATUSES = ["any", "open", "resolved"] as const;

export const DEFAULT_FILTERS: ConversationFilterValues = { involving: false, status: "any" };

/** How many of the conversation filters narrow the list. */
export function filtersActive(value: ConversationFilterValues) {
  return Number(value.involving) + Number(value.status !== "any");
}

/** Clears every filter and returns focus to the button that opens them. */
export function resetFilters(
  onChange: (value: ConversationFilterValues) => void,
  trigger: RefObject<HTMLButtonElement | null>,
) {
  onChange(DEFAULT_FILTERS);
  trigger.current?.focus({ preventScroll: true });
}
