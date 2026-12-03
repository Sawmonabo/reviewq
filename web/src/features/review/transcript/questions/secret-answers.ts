import type { Question } from "../../../../api/generated/sessions";

export function secretAnswer(form: HTMLFormElement, question: Question) {
  const choice = form.elements.namedItem(secretName(question.id, "choice"));
  if (choice instanceof HTMLSelectElement && choice.value !== "other")
    return choice.value ? (question.options[Number(choice.value)]?.label ?? "") : "";
  const input = form.elements.namedItem(secretName(question.id, "text"));
  return input instanceof HTMLInputElement ? input.value : "";
}

export function clearSecrets(form: HTMLFormElement | null) {
  for (const input of form?.querySelectorAll<HTMLInputElement | HTMLSelectElement>(
    "[data-private-answer]",
  ) ?? [])
    input.value = "";
}

export function secretName(id: string, kind: "choice" | "text") {
  return `private-${kind}-${id}`;
}
