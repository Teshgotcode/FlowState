import type { AppSettings, MeetingNoteProvider } from "@/bindings";

/** Whether this provider sends the meeting transcript off this machine.
 * Mirrors the backend's `is_cloud`. */
export const isCloudProvider = (provider: MeetingNoteProvider): boolean =>
  provider === "claude_code" || provider === "codex" || provider === "idun";

/** The i18n key of the provider's user-facing name. */
export const providerLabelKey = (provider: MeetingNoteProvider): string =>
  `settings.meetingNoteAi.provider.${provider}`;

/** The i18n key of "Made with <provider>" for a saved note. */
export const noteMadeWithKeys = (
  provider: MeetingNoteProvider | null | undefined,
  model: string,
): { key: string; provider: MeetingNoteProvider } | null => {
  if (!provider) return null;
  return {
    key: model.trim()
      ? "settings.history.meetingNote.madeWithModel"
      : "settings.history.meetingNote.madeWith",
    provider,
  };
};

/** Whether using this provider still needs the user's agreement to send
 * transcripts there. Local and "none" never do. */
export const needsConsent = (
  settings: AppSettings | null,
  provider: MeetingNoteProvider,
): boolean =>
  isCloudProvider(provider) &&
  !(settings?.meeting_note_consents ?? []).includes(provider);
