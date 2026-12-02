import { lostReply, stillAnswers } from "../../../api/system";
import { describeError } from "../../../lib/presentation";

// Sends a request that stops ReviewQ and calls `onStopped` once it has. With no reply and no
// answer afterwards, ReviewQ most likely stopped. Otherwise returns the sentence to show.
export async function afterLostReply(
  request: () => Promise<void>,
  onStopped: () => void,
): Promise<string | undefined> {
  try {
    await request();
    onStopped();
    return undefined;
  } catch (failure) {
    if (!lostReply(failure)) return describeError(failure);
    if (await stillAnswers()) return "Couldn’t reach ReviewQ. Try again.";
    onStopped();
    return undefined;
  }
}
