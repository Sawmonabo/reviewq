import { read, write } from "./client";
import type {
  FollowupPreferencesRequest,
  FollowupPreferencesResponse,
} from "./generated/followups";
import type {
  RecoveryPreferencesResponse,
  SaveRecoveryPreferencesRequest,
} from "./generated/sessions";
import type {
  CatalogRequest,
  CatalogResponse,
  CheckoutSkillsRequest,
  CheckoutSkillsResponse,
  DisconnectSettings,
  SaveSettings,
  SettingsResponse,
  TestConnection,
  VerifiedConnectionResponse,
} from "./generated/settings";

export function readSettings(signal: AbortSignal) {
  return read<SettingsResponse>("/settings", signal);
}

export function testConnection(body: TestConnection, signal: AbortSignal) {
  return write<VerifiedConnectionResponse>("/settings/test", "POST", body, signal);
}

export function browseCatalog(body: CatalogRequest, signal: AbortSignal) {
  return write<CatalogResponse>("/settings/catalog", "POST", body, signal);
}

export function saveSettings(body: SaveSettings) {
  return write<SettingsResponse>("/settings", "PUT", body);
}

export function disconnectSettings(body: DisconnectSettings) {
  return write<SettingsResponse>("/settings/disconnect", "POST", body);
}

export function readRecoveryPreference(signal: AbortSignal) {
  return read<RecoveryPreferencesResponse>("/settings/agents/recovery", signal);
}

export function saveRecoveryPreference(body: SaveRecoveryPreferencesRequest) {
  return write<RecoveryPreferencesResponse>("/settings/agents/recovery", "PUT", body);
}

export function readFollowupPreference(signal: AbortSignal) {
  return read<FollowupPreferencesResponse>("/followups/preferences", signal);
}

export function saveFollowupPreference(body: FollowupPreferencesRequest) {
  return write<FollowupPreferencesResponse>("/followups/preferences", "PUT", body);
}

export async function checkoutSkills(body: CheckoutSkillsRequest, signal: AbortSignal) {
  const result = await write<CheckoutSkillsResponse>(
    "/settings/checkout/skills",
    "POST",
    body,
    signal,
  );
  if (
    result.data.projectId !== body.projectId ||
    result.data.provider !== body.provider ||
    result.data.settingsRevision !== body.expectedRevision
  ) {
    throw new Error("The checkout skill catalog changed.");
  }
  return result;
}
