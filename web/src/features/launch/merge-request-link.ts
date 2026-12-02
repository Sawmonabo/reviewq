/** Whether `value` is a merge request's web address, which the launch form can track. */
export function isMergeRequestUrl(value: string) {
  try {
    const url = new URL(value.trim());
    return (
      (url.protocol === "https:" || url.protocol === "http:") &&
      !url.username &&
      !url.password &&
      /^\/[^/]+(?:\/[^/]+)+\/-\/merge_requests\/[1-9]\d*$/.test(url.pathname)
    );
  } catch {
    return false;
  }
}
