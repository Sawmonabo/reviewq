import { readable } from "../../lib/presentation";

/** The words for a session's last reported host status, wherever the page shows one. */
export function sessionStatus(status: string) {
  const labels: Readonly<Record<string, string>> = {
    needs_input: "Awaiting input",
    not_loaded: "Not available",
    unknown: "Not available",
    report_ready: "Response ready",
    system_error: "Failed",
    running: "Working",
  };
  return labels[status] ?? readable(status);
}
