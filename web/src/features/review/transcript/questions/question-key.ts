import type { QuestionAddress } from "../../../../api/transcripts";

export function questionKey(address: QuestionAddress) {
  return JSON.stringify([address.requestId, address.turnId, address.itemId]);
}
