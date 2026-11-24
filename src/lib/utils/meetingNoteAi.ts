import type {
  AppSettings,
  MeetingNoteFailure,
  MeetingNoteProvider,
} from "@/bindings";

/** Whether this provider sends the meeting transcript off this machine.
 * Mirrors the backend's `is_cloud`. */
export const isCloudProvider = (provider: MeetingNoteProvider): boolean =>
  provider === "claude_code" || provider === "codex" || provider === "idun";

/** The i18n key of the provider's user-facing name. */
export const providerLabelKey = (provider: MeetingNoteProvider): string =>
  `settings.meetingNoteAi.provider.${provider}`;

/** The message key each note failure reason shows. The banner on a meeting
 * without a note reuses the same copy everywhere it renders. */
export const NOTE_FAILURE_MESSAGE_KEYS: Record<MeetingNoteFailure, string> = {
  not_a_meeting: "settings.history.meetingNote.failedNotMeeting",
  no_transcript: "settings.history.meetingNote.failedNoTranscript",
  no_provider: "settings.history.meetingNote.failedNoProvider",
  no_model: "settings.history.meetingNote.failedNoModel",
  no_local_llm: "settings.history.meetingNote.failedNoLocalLlm",
  already_generating: "settings.history.meetingNote.failed",
  llm_unreachable: "settings.history.meetingNote.failedUnreachable",
  invalid_response: "settings.history.meetingNote.failedInvalidResponse",
  cancelled: "settings.history.meetingNote.cancelled",
  consent_required: "settings.history.meetingNote.failedConsent",
  not_installed: "settings.history.meetingNote.failedNotInstalled",
  not_logged_in: "settings.history.meetingNote.failedNotLoggedIn",
  rate_limited: "settings.history.meetingNote.failedRateLimited",
  timed_out: "settings.history.meetingNote.failedTimedOut",
  no_api_key: "settings.history.meetingNote.failedNoApiKey",
};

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
