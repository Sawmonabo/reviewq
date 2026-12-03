import type { LinkRule } from "../../api/generated/providers";

/**
 * Whether `value` is a merge request's web address by the Git hosting service's `rule`, which the
 * launch form can track: one of its schemes, no user name or password, and a matching path.
 */
export function isMergeRequestUrl(value: string, rule: LinkRule) {
  try {
    const url = new URL(value.trim());
    return (
      rule.schemes.includes(url.protocol.slice(0, -1)) &&
      !url.username &&
      !url.password &&
      new RegExp(rule.pathPattern).test(url.pathname)
    );
  } catch {
    return false;
  }
}
